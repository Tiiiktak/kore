//! Transport-agnostic WebSocket v2 client session handler.
//!
//! Shared identically by direct `/ws` connections and outbound `kore-relay` tunnels:
//! viewport-first instant attach (<10ms), lazy scrollback pagination, `since_seq`
//! zero-wipe delta resume, `pause`/`resume` flow control, and `own_block` resize leases.

use std::collections::HashMap;
use std::sync::Arc;

use bytes::Bytes;
use kore_proto::wire::{
    frame_flags, BinaryFrame, ClientControl, FrameType, ScrollbackChunk, ScrollbackRequest,
    ServerControl,
};
use kore_proto::{APP_VERSION, PROTOCOL_VERSION};
use kore_pty::{BlockEvent, CreateBlockOpts};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tracing::debug;
use uuid::Uuid;

use crate::server::DaemonState;

/// Transport-neutral message envelope between `ws_mux` and either Axum WS or Relay tunnel.
#[derive(Debug, Clone)]
pub enum WsEnvelope {
    Text(String),
    Binary(Bytes),
}

struct SubEntry {
    block_id: String,
    paused: Arc<std::sync::atomic::AtomicBool>,
    task: JoinHandle<()>,
}

/// Drive one multiplexed client connection until `inbound_rx` closes.
pub async fn run_client_session(
    state: DaemonState,
    mut inbound_rx: mpsc::UnboundedReceiver<WsEnvelope>,
    outbound_tx: mpsc::UnboundedSender<WsEnvelope>,
) {
    let client_id = format!("cli_{}", &Uuid::new_v4().simple().to_string()[..12]);
    let mut subs: HashMap<u16, SubEntry> = HashMap::new();

    // Send Welcome immediately (1-RTT bootstrap with host + block roster!)
    let welcome = ServerControl::Welcome {
        protocol_version: PROTOCOL_VERSION,
        version: APP_VERSION.to_string(),
        client_id: client_id.clone(),
        host: state.host_info(),
        blocks: state.pty.list_blocks(),
        sessions: Vec::new(),
    };
    send_ctrl(&outbound_tx, &welcome);

    while let Some(msg) = inbound_rx.recv().await {
        match msg {
            WsEnvelope::Text(txt) => {
                let Ok(ctrl) = serde_json::from_str::<ClientControl>(&txt) else {
                    send_ctrl(&outbound_tx, &ServerControl::Error { error: "invalid control JSON".into() });
                    continue;
                };
                handle_control(&state, &client_id, ctrl, &mut subs, &outbound_tx).await;
            }
            WsEnvelope::Binary(raw) => {
                let Ok(frame) = BinaryFrame::decode(&raw) else {
                    continue;
                };
                handle_binary(&state, frame, &subs, &outbound_tx);
            }
        }
    }

    // Cleanly tear down all subscriptions and disown any resize leases held by this client
    for (_, entry) in subs.drain() {
        entry.task.abort();
        let _ = state.pty.own_block(
            &entry.block_id,
            &client_id,
            kore_proto::wire::ResizeLeaseAction::Disown,
            None,
        );
    }
    debug!(%client_id, "client session closed");
}

fn send_ctrl(tx: &mpsc::UnboundedSender<WsEnvelope>, msg: &ServerControl) {
    if let Ok(json) = serde_json::to_string(msg) {
        let _ = tx.send(WsEnvelope::Text(json));
    }
}

fn send_bin(tx: &mpsc::UnboundedSender<WsEnvelope>, frame: BinaryFrame) {
    let _ = tx.send(WsEnvelope::Binary(frame.encode()));
}

async fn handle_control(
    state: &DaemonState,
    client_id: &str,
    ctrl: ClientControl,
    subs: &mut HashMap<u16, SubEntry>,
    out_tx: &mpsc::UnboundedSender<WsEnvelope>,
) {
    match ctrl {
        ClientControl::Hello { .. } => {
            // Welcome already sent on open; acknowledge cleanly with fresh roster.
            send_ctrl(
                out_tx,
                &ServerControl::BlocksSnapshot {
                    req_id: String::new(),
                    blocks: state.pty.list_blocks(),
                },
            );
        }
        ClientControl::Ping { ts } => {
            send_ctrl(out_tx, &ServerControl::Pong { ts });
        }
        ClientControl::ListBlocks { req_id } => {
            send_ctrl(
                out_tx,
                &ServerControl::BlocksSnapshot {
                    req_id,
                    blocks: state.pty.list_blocks(),
                },
            );
        }
        ClientControl::CreateBlock { req_id, name, cwd, command, size } => {
            match state
                .pty
                .create_block(CreateBlockOpts {
                    name,
                    session_id: None,
                    cwd,
                    command,
                    size,
                    env: Vec::new(),
                })
                .await
            {
                Ok(block) => {
                    send_ctrl(
                        out_tx,
                        &ServerControl::ActionResult {
                            req_id,
                            ok: true,
                            block: Some(block.clone()),
                            error: None,
                        },
                    );
                    send_ctrl(out_tx, &ServerControl::BlockUpdated { block });
                }
                Err(e) => {
                    send_ctrl(
                        out_tx,
                        &ServerControl::ActionResult {
                            req_id,
                            ok: false,
                            block: None,
                            error: Some(e.to_string()),
                        },
                    );
                }
            }
        }
        ClientControl::KillBlock { req_id, block_id } => {
            let resolved = state.pty.resolve_block_id(&block_id).unwrap_or(block_id);
            match state.pty.kill_block(&resolved) {
                Ok(()) => {
                    send_ctrl(
                        out_tx,
                        &ServerControl::ActionResult { req_id, ok: true, block: None, error: None },
                    );
                    send_ctrl(out_tx, &ServerControl::BlockRemoved { block_id: resolved });
                }
                Err(e) => {
                    send_ctrl(
                        out_tx,
                        &ServerControl::ActionResult {
                            req_id,
                            ok: false,
                            block: None,
                            error: Some(e.to_string()),
                        },
                    );
                }
            }
        }
        ClientControl::WakeBlock { req_id, block_id } => {
            let resolved = state.pty.resolve_block_id(&block_id).unwrap_or(block_id);
            match state.pty.wake_block(&resolved).await {
                Ok(block) => {
                    send_ctrl(
                        out_tx,
                        &ServerControl::ActionResult {
                            req_id,
                            ok: true,
                            block: Some(block.clone()),
                            error: None,
                        },
                    );
                    send_ctrl(out_tx, &ServerControl::BlockUpdated { block });
                }
                Err(e) => {
                    send_ctrl(
                        out_tx,
                        &ServerControl::ActionResult {
                            req_id,
                            ok: false,
                            block: None,
                            error: Some(e.to_string()),
                        },
                    );
                }
            }
        }
        ClientControl::OwnBlock { block_id, action, size } => {
            let resolved = state.pty.resolve_block_id(&block_id).unwrap_or(block_id);
            let _ = state.pty.own_block(&resolved, client_id, action, size);
        }
        ClientControl::Unsubscribe { sub_id } => {
            if let Some(old) = subs.remove(&sub_id) {
                old.task.abort();
            }
        }
        ClientControl::Pause { sub_id } => {
            if let Some(entry) = subs.get(&sub_id) {
                entry.paused.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        ClientControl::Resume { sub_id, since_seq } => {
            if let Some(entry) = subs.get(&sub_id) {
                entry.paused.store(false, std::sync::atomic::Ordering::Relaxed);
                if let Ok(att) = state.pty.attach(&entry.block_id, since_seq) {
                    if let Some((seq, delta)) = att.resume_delta {
                        send_bin(
                            out_tx,
                            BinaryFrame::new(
                                FrameType::TermResumeAck,
                                sub_id,
                                seq,
                                serde_json::to_vec(&att.block.size).unwrap_or_default(),
                            ),
                        );
                        if !delta.is_empty() {
                            send_bin(out_tx, BinaryFrame::new(FrameType::TermData, sub_id, seq, delta));
                        }
                    } else if let Some(vp) = att.viewport {
                        if let Ok(pl) = serde_json::to_vec(&vp) {
                            send_bin(out_tx, BinaryFrame::new(FrameType::TermViewport, sub_id, vp.seq, pl));
                        }
                    }
                }
            }
        }
        ClientControl::Subscribe {
            sub_id,
            block_id,
            since_seq,
            want_scrollback,
        } => {
            if let Some(old) = subs.remove(&sub_id) {
                old.task.abort();
            }
            let resolved = state.pty.resolve_block_id(&block_id).unwrap_or(block_id);
            let attach = match state.pty.attach(&resolved, since_seq) {
                Ok(a) => a,
                Err(e) => {
                    send_ctrl(out_tx, &ServerControl::Error { error: e.to_string() });
                    return;
                }
            };

            // 1. Instant first paint: either 0-wipe delta resume OR compact ~3-6 KiB viewport snapshot!
            if let Some((seq, delta)) = attach.resume_delta {
                send_bin(
                    out_tx,
                    BinaryFrame::new(
                        FrameType::TermResumeAck,
                        sub_id,
                        seq,
                        serde_json::to_vec(&attach.block.size).unwrap_or_default(),
                    ),
                );
                if !delta.is_empty() {
                    send_bin(out_tx, BinaryFrame::new(FrameType::TermData, sub_id, seq, delta));
                }
            } else if let Some(vp) = attach.viewport {
                if let Ok(pl) = serde_json::to_vec(&vp) {
                    send_bin(out_tx, BinaryFrame::new(FrameType::TermViewport, sub_id, vp.seq, pl));
                }
                // Optional lazy scrollback chunk sent AFTER viewport first paint
                if want_scrollback && vp.scrollback_lines > 0 {
                    if let Ok((start, total, lines)) = state.pty.scrollback_slice(&resolved, None, 200) {
                        let chunk = ScrollbackChunk { start_line: start, total_lines: total, lines };
                        if let Ok(pl) = serde_json::to_vec(&chunk) {
                            send_bin(out_tx, BinaryFrame::new(FrameType::TermScrollback, sub_id, vp.seq, pl));
                        }
                    }
                }
            }

            // 2. Spawn live broadcast forwarder for this subscription
            let paused = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let paused_clone = Arc::clone(&paused);
            let mut rx = attach.rx;
            let tx = out_tx.clone();
            let pty = Arc::clone(&state.pty);
            let bid_for_task = resolved.clone();
            let task = tokio::spawn(async move {
                loop {
                    match rx.recv().await {
                        Ok(BlockEvent::Data { seq, bytes }) => {
                            if paused_clone.load(std::sync::atomic::Ordering::Relaxed) {
                                continue;
                            }
                            send_bin(&tx, BinaryFrame::new(FrameType::TermData, sub_id, seq, bytes));
                        }
                        Ok(BlockEvent::Resized { size }) => {
                            if let Ok(pl) = serde_json::to_vec(&size) {
                                send_bin(&tx, BinaryFrame::new(FrameType::TermResize, sub_id, 0, pl));
                            }
                        }
                        Ok(BlockEvent::Exited { exit_code, seq }) => {
                            let pl = serde_json::json!({"event": "exited", "exit_code": exit_code});
                            if let Ok(b) = serde_json::to_vec(&pl) {
                                send_bin(&tx, BinaryFrame::new(FrameType::TermEvent, sub_id, seq, b));
                            }
                        }
                        Ok(BlockEvent::Woken { block }) => {
                            send_ctrl(&tx, &ServerControl::BlockUpdated { block: *block });
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            // Slow consumer recovery: send fresh compact viewport instead of killing WS!
                            if !paused_clone.load(std::sync::atomic::Ordering::Relaxed) {
                                if let Ok(att) = pty.attach(&bid_for_task, 0) {
                                    if let Some(vp) = att.viewport {
                                        if let Ok(pl) = serde_json::to_vec(&vp) {
                                            send_bin(&tx, BinaryFrame::new(FrameType::TermViewport, sub_id, vp.seq, pl));
                                        }
                                    }
                                }
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            });

            subs.insert(
                sub_id,
                SubEntry {
                    block_id: resolved,
                    paused,
                    task,
                },
            );
        }
    }
}

fn handle_binary(
    state: &DaemonState,
    frame: BinaryFrame,
    subs: &HashMap<u16, SubEntry>,
    out_tx: &mpsc::UnboundedSender<WsEnvelope>,
) {
    match frame.ftype {
        FrameType::TermInput => {
            if let Some(entry) = subs.get(&frame.sub_id) {
                let _ = state.pty.write_input(&entry.block_id, frame.payload);
            }
        }
        FrameType::TermScrollbackReq => {
            if let Some(entry) = subs.get(&frame.sub_id) {
                let req: ScrollbackRequest =
                    serde_json::from_slice(&frame.payload).unwrap_or(ScrollbackRequest {
                        before_line: None,
                        count: 200,
                    });
                if let Ok((start, total, lines)) =
                    state.pty.scrollback_slice(&entry.block_id, req.before_line, req.count)
                {
                    let chunk = ScrollbackChunk { start_line: start, total_lines: total, lines };
                    if let Ok(pl) = serde_json::to_vec(&chunk) {
                        send_bin(out_tx, BinaryFrame::new(FrameType::TermScrollback, frame.sub_id, 0, pl));
                    }
                }
            }
        }
        FrameType::PingPong => {
            if (frame.flags & frame_flags::PONG_REPLY) == 0 {
                send_bin(
                    out_tx,
                    BinaryFrame::with_flags(
                        FrameType::PingPong,
                        frame_flags::PONG_REPLY,
                        frame.sub_id,
                        frame.seq,
                        frame.payload,
                    ),
                );
            }
        }
        _ => {}
    }
}
