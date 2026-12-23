//! Zero-copy multi-host WS v2 remote bridge.
//!
//! Remaps `sub_id` across peer `/ws` connections in-place and forwards binary
//! `TERM_INPUT`, `TERM_RESIZE`, `TERM_SCROLLBACK_REQ` plus text control frames
//! (`term_pause`, `term_resume`, `term_input`, `own_block`, `resize`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message as TungMsg;

use crate::ws::outbox::{OutboxTier, PriorityOutbox, WsFrame};
use crate::ws::{
    pack_frame, FTYPE_PING_PONG, FTYPE_TERM_EVENT, FTYPE_TERM_SCROLLBACK, HEADER_LEN, WIRE_VERSION,
};

const REMOTE_SUB_ID: u16 = 1;
const BRIDGE_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const BRIDGE_DRAIN_TIMEOUT: Duration = Duration::from_millis(200);
const BRIDGE_QUEUE_CAP: usize = 1024;

enum BridgeOutbound {
    Wire(TungMsg),
    ResyncNow,
}

pub struct RemoteBridge {
    local_id: String,
    local_sub_id: u16,
    outbox: PriorityOutbox,
    paused: Arc<AtomicBool>,
    peer_tx: Option<mpsc::Sender<BridgeOutbound>>,
    task: JoinHandle<()>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl Drop for RemoteBridge {
    fn drop(&mut self) {
        self.peer_tx.take();
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        self.task.abort();
    }
}

impl RemoteBridge {
    /// Spawn a background remote bridge without blocking the caller's multiplexed
    /// WebSocket receive loop. Connection and initial handshake are bounded by
    /// `BRIDGE_CONNECT_TIMEOUT` and cancellable immediately via `shutdown()`.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        ws_url: String,
        peer_token: String,
        self_node_id: String,
        client_id: String,
        local_id: String,
        local_sub_id: u16,
        node_ip: String,
        name: String,
        since_seq: u64,
        want_scrollback: bool,
        outbox: PriorityOutbox,
    ) -> Self {
        let (peer_tx, peer_rx) = mpsc::channel::<BridgeOutbound>(BRIDGE_QUEUE_CAP);
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let paused = Arc::new(AtomicBool::new(false));
        let profile = BridgeProfile {
            local_id: local_id.clone(),
            local_sub_id,
            block_name: name.clone(),
            outbox: outbox.clone(),
            paused: Arc::clone(&paused),
        };
        let task = tokio::spawn(run_remote_bridge(
            ws_url,
            peer_token,
            self_node_id,
            client_id,
            node_ip,
            name,
            since_seq,
            want_scrollback,
            peer_rx,
            shutdown_rx,
            profile,
        ));
        Self {
            local_id,
            local_sub_id,
            outbox,
            paused,
            peer_tx: Some(peer_tx),
            task,
            shutdown_tx: Some(shutdown_tx),
        }
    }

    /// Forward a binary client frame (`TERM_INPUT`, `TERM_RESIZE`, `TERM_SCROLLBACK_REQ`)
    /// to the remote peer, remapping `sub_id` to `REMOTE_SUB_ID` (`1`).
    pub fn forward_binary(&self, raw: &[u8]) -> Result<(), &'static str> {
        if raw.len() < HEADER_LEN {
            return Err("truncated binary frame");
        }
        let mut buf = raw.to_vec();
        let be = REMOTE_SUB_ID.to_be_bytes();
        buf[2] = be[0];
        buf[3] = be[1];
        let Some(tx) = &self.peer_tx else {
            return Err("remote bridge closed");
        };
        tx.try_send(BridgeOutbound::Wire(TungMsg::Binary(buf))).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => "remote bridge send queue full",
            mpsc::error::TrySendError::Closed(_) => "remote bridge disconnected",
        })
    }

    /// Record local pause state so an overflow while paused does NOT send a bare
    /// `sub` upstream (which would silently unpause the remote subscription).
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    /// Resume a remote subscription. If the local outbox overflowed while paused,
    /// triggers an explicit `seq_gap(outbox_overflow)` + fresh `sub(since_seq: 0)`;
    /// otherwise forwards `term_resume` upstream normally.
    pub fn resume(&self, id: &str, explicit_since: u64) -> Result<(), &'static str> {
        self.paused.store(false, Ordering::Relaxed);
        if self.outbox.needs_resync(self.local_sub_id) {
            let Some(tx) = &self.peer_tx else {
                return Err("remote bridge closed");
            };
            tx.try_send(BridgeOutbound::ResyncNow).map_err(|e| match e {
                mpsc::error::TrySendError::Full(_) => "remote bridge send queue full",
                mpsc::error::TrySendError::Closed(_) => "remote bridge disconnected",
            })
        } else {
            self.forward_text(
                json!({ "t": "term_resume", "id": id, "since_seq": explicit_since }).to_string(),
            )
        }
    }

    /// Forward a text control frame (`term_pause`, `term_resume`, `term_input`, `own_block`, `resize`),
    /// remapping `id`/`sub_id`/`sub_num` so `sub_id`-addressed frames match `REMOTE_SUB_ID` on the peer.
    pub fn forward_text(&self, txt: String) -> Result<(), &'static str> {
        let remapped = match serde_json::from_str::<Value>(&txt) {
            Ok(mut v) => {
                if let Some(obj) = v.as_object_mut() {
                    let t = obj.get("t").and_then(Value::as_str).unwrap_or("");
                    if matches!(
                        t,
                        "term_pause" | "pause" | "term_resume" | "resume" | "term_input" | "in" | "resize"
                    ) {
                        obj.insert("id".into(), json!(self.local_id));
                        if obj.contains_key("sub_id") {
                            obj.insert("sub_id".into(), json!(REMOTE_SUB_ID));
                        }
                        if obj.contains_key("sub_num") {
                            obj.insert("sub_num".into(), json!(REMOTE_SUB_ID));
                        }
                    }
                }
                v.to_string()
            }
            Err(_) => txt,
        };
        let Some(tx) = &self.peer_tx else {
            return Err("remote bridge closed");
        };
        tx.try_send(BridgeOutbound::Wire(TungMsg::Text(remapped))).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => "remote bridge send queue full",
            mpsc::error::TrySendError::Closed(_) => "remote bridge disconnected",
        })
    }

    #[allow(dead_code)]
    pub fn abort(&self) {
        self.task.abort();
    }

    /// Request a clean bridge teardown and wait until the bridge task has
    /// flushed queued control/input frames and closed the peer WebSocket.
    pub async fn shutdown(&mut self) {
        self.peer_tx.take();
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if tokio::time::timeout(Duration::from_millis(500), &mut self.task)
            .await
            .is_err()
        {
            self.task.abort();
            let _ = (&mut self.task).await;
        }
    }
}

struct BridgeProfile {
    local_id: String,
    local_sub_id: u16,
    block_name: String,
    outbox: PriorityOutbox,
    paused: Arc<AtomicBool>,
}

#[allow(clippy::too_many_arguments)]
async fn run_remote_bridge(
    ws_url: String,
    peer_token: String,
    self_node_id: String,
    client_id: String,
    node_ip: String,
    name: String,
    since_seq: u64,
    want_scrollback: bool,
    peer_rx: mpsc::Receiver<BridgeOutbound>,
    mut shutdown_rx: oneshot::Receiver<()>,
    profile: BridgeProfile,
) {
    let connect_fut = tokio::time::timeout(BRIDGE_CONNECT_TIMEOUT, async {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let mut req = ws_url
            .as_str()
            .into_client_request()
            .map_err(|e| format!("invalid remote ws url {ws_url}: {e}"))?;
        if !peer_token.is_empty() {
            if let Ok(hv) = format!("Bearer {peer_token}").parse() {
                req.headers_mut().insert("authorization", hv);
            }
        }
        if !self_node_id.is_empty() {
            if let Ok(hv) = self_node_id.parse() {
                req.headers_mut().insert("x-kore-node-id", hv);
            }
        }
        let (ws, _) = tokio_tungstenite::connect_async(req)
            .await
            .map_err(|e| format!("remote host {node_ip} unreachable: {e}"))?;
        let (mut sink, mut stream) = ws.split();

        // v2.1 bridge hello carrying `forwarded_instance_id` (`PROTOCOL_V2.md` §Bridged input).
        let mut client_obj = json!({
            "kind": "other",
            "name": "kore-bridge",
        });
        if !client_id.is_empty() {
            client_obj["instance_id"] = json!(client_id);
        }
        let hello_cmd = json!({
            "t": "hello",
            "api_revision": kore_proto::object_model::KORE_API_REVISION,
            "api_min_revision": kore_proto::object_model::KORE_API_MIN_REVISION,
            "client": client_obj,
        });
        sink.send(TungMsg::Text(hello_cmd.to_string()))
            .await
            .map_err(|e| format!("remote host {node_ip} hello failed: {e}"))?;

        // Wait for `welcome` before subscribing so handshake failures surface cleanly.
        match stream.next().await {
            Some(Ok(TungMsg::Text(txt))) => {
                let ok_welcome = serde_json::from_str::<Value>(&txt)
                    .ok()
                    .and_then(|v| v["t"].as_str().map(|t| t == "welcome"))
                    .unwrap_or(false);
                if !ok_welcome {
                    return Err(format!("remote host {node_ip} rejected bridge hello"));
                }
            }
            Some(Ok(TungMsg::Close(_))) | None => {
                return Err(format!("remote host {node_ip} closed during bridge hello"));
            }
            Some(Err(e)) => {
                return Err(format!("remote host {node_ip} hello recv failed: {e}"));
            }
            _ => {
                return Err(format!("remote host {node_ip} unexpected frame during bridge hello"));
            }
        }

        let sub_cmd = json!({
            "t": "sub",
            "id": profile.local_id,
            "sub_id": REMOTE_SUB_ID,
            "name": name,
            "since_seq": since_seq,
            "want_scrollback": want_scrollback,
        });
        sink.send(TungMsg::Text(sub_cmd.to_string()))
            .await
            .map_err(|e| format!("remote host {node_ip} subscribe failed: {e}"))?;
        Ok::<_, String>((sink, stream))
    });

    let (sink, stream) = tokio::select! {
        _ = &mut shutdown_rx => return,
        res = connect_fut => match res {
            Ok(Ok(pair)) => pair,
            Ok(Err(err)) => {
                profile.outbox.send_json(
                    OutboxTier::Critical,
                    &json!({ "t": "err", "id": profile.local_id, "error": err }),
                );
                return;
            }
            Err(_) => {
                profile.outbox.send_json(
                    OutboxTier::Critical,
                    &json!({
                        "t": "err",
                        "id": profile.local_id,
                        "error": format!("remote host {node_ip} connect timed out"),
                    }),
                );
                return;
            }
        }
    };

    remote_bridge_loop(sink, stream, peer_rx, shutdown_rx, profile).await;
}

async fn remote_bridge_loop(
    mut sink: futures_util::stream::SplitSink<tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>, TungMsg>,
    mut stream: futures_util::stream::SplitStream<tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>>,
    mut peer_rx: mpsc::Receiver<BridgeOutbound>,
    mut shutdown_rx: oneshot::Receiver<()>,
    profile: BridgeProfile,
) {
    let BridgeProfile {
        local_id,
        local_sub_id,
        block_name,
        outbox,
        paused,
    } = profile;

    let mut clean_shutdown = false;
    let mut last_upstream_seq: u64 = 0;
    let mut active_remote_sub_id: u16 = REMOTE_SUB_ID;
    let mut awaiting_resync_viewport = false;
    let next_remote_sub_id = |cur: u16| -> u16 {
        if cur == u16::MAX { 1 } else { cur + 1 }
    };
    loop {
        let is_paused = paused.load(Ordering::Relaxed);
        tokio::select! {
            _ = &mut shutdown_rx => {
                clean_shutdown = true;
                break;
            }
            needs_resync = outbox.wait_resync(local_sub_id), if !is_paused => {
                if !needs_resync {
                    clean_shutdown = true;
                    break;
                }
                if paused.load(Ordering::Relaxed) {
                    continue;
                }
                // Rotate upstream sub_id on each resubscribe so any stale in-flight
                // frames from earlier subscriptions are unambiguously dropped by sub_id.
                let gap_seq = last_upstream_seq.max(1);
                active_remote_sub_id = next_remote_sub_id(active_remote_sub_id);
                awaiting_resync_viewport = true;
                let ev = serde_json::to_vec(&json!({
                    "type": "seq_gap",
                    "seq": gap_seq,
                    "reason": "outbox_overflow",
                }))
                .unwrap_or_default();
                outbox.send_resync_frames(
                    local_sub_id,
                    vec![WsFrame::Binary(pack_frame(FTYPE_TERM_EVENT, local_sub_id, gap_seq, &ev))],
                );
                let resub = json!({
                    "t": "sub",
                    "id": local_id,
                    "sub_id": active_remote_sub_id,
                    "name": block_name,
                    "since_seq": 0,
                    "want_scrollback": false,
                });
                if sink.send(TungMsg::Text(resub.to_string())).await.is_err() {
                    break;
                }
            }
            outbound = peer_rx.recv() => {
                match outbound {
                    Some(BridgeOutbound::Wire(msg)) => {
                        let rewritten = match msg {
                            TungMsg::Binary(mut bin) if bin.len() >= HEADER_LEN && bin[0] == WIRE_VERSION => {
                                let be = active_remote_sub_id.to_be_bytes();
                                bin[2] = be[0];
                                bin[3] = be[1];
                                TungMsg::Binary(bin)
                            }
                            other => other,
                        };
                        if sink.send(rewritten).await.is_err() {
                            break;
                        }
                    }
                    Some(BridgeOutbound::ResyncNow) => {
                        let gap_seq = last_upstream_seq.max(1);
                        active_remote_sub_id = next_remote_sub_id(active_remote_sub_id);
                        awaiting_resync_viewport = true;
                        let ev = serde_json::to_vec(&json!({
                            "type": "seq_gap",
                            "seq": gap_seq,
                            "reason": "outbox_overflow",
                        }))
                        .unwrap_or_default();
                        outbox.send_resync_frames(
                            local_sub_id,
                            vec![WsFrame::Binary(pack_frame(FTYPE_TERM_EVENT, local_sub_id, gap_seq, &ev))],
                        );
                        let resub = json!({
                            "t": "sub",
                            "id": local_id,
                            "sub_id": active_remote_sub_id,
                            "name": block_name,
                            "since_seq": 0,
                            "want_scrollback": false,
                        });
                        if sink.send(TungMsg::Text(resub.to_string())).await.is_err() {
                            break;
                        }
                    }
                    None => {
                        clean_shutdown = true;
                        break;
                    }
                }
            }
            next = stream.next() => {
                match next {
                    Some(Ok(TungMsg::Binary(mut raw))) => {
                        if raw.len() >= HEADER_LEN && raw[0] == WIRE_VERSION {
                            let ftype = raw[1];
                            let upstream_sub_id = u16::from_be_bytes([raw[2], raw[3]]);
                            if ftype != FTYPE_PING_PONG && upstream_sub_id != active_remote_sub_id {
                                // Drop frames belonging to superseded upstream sub_ids.
                                continue;
                            }
                            let hdr_seq = u64::from_be_bytes([
                                raw[4], raw[5], raw[6], raw[7], raw[8], raw[9], raw[10], raw[11],
                            ]);
                            let be = local_sub_id.to_be_bytes();
                            raw[2] = be[0];
                            raw[3] = be[1];
                            if ftype == super::FTYPE_TERM_VIEWPORT {
                                last_upstream_seq = last_upstream_seq.max(hdr_seq);
                                let was_resync = awaiting_resync_viewport;
                                awaiting_resync_viewport = false;
                                let ok = if was_resync {
                                    outbox.send_resync_frames(
                                        local_sub_id,
                                        vec![WsFrame::Binary(Bytes::from(raw))],
                                    )
                                } else {
                                    outbox.send_binary_sub(local_sub_id, Bytes::from(raw))
                                };
                                if !ok && outbox.is_closed() {
                                    clean_shutdown = true;
                                    break;
                                }
                                continue;
                            } else if ftype == super::FTYPE_TERM_DATA {
                                if awaiting_resync_viewport {
                                    continue;
                                }
                                last_upstream_seq = last_upstream_seq.max(hdr_seq);
                            }
                            let ok = match ftype {
                                FTYPE_PING_PONG => outbox.send_binary(OutboxTier::Critical, Bytes::from(raw)),
                                FTYPE_TERM_SCROLLBACK => outbox.send_binary(OutboxTier::Bulk, Bytes::from(raw)),
                                _ => outbox.send_binary_sub(local_sub_id, Bytes::from(raw)),
                            };
                            if !ok && outbox.is_closed() {
                                clean_shutdown = true;
                                break;
                            }
                        }
                    }
                    Some(Ok(TungMsg::Text(txt))) => {
                        let Ok(mut v) = serde_json::from_str::<Value>(&txt) else {
                            continue;
                        };
                        let t = v["t"].as_str().unwrap_or("");
                        if v["id"].as_str() != Some(local_id.as_str()) {
                            continue;
                        }
                        let ok = match t {
                            "term_input_ack" => {
                                if let Some(obj) = v.as_object_mut() {
                                    obj.insert("sub_id".into(), json!(local_sub_id));
                                }
                                outbox.send_json(OutboxTier::Critical, &v)
                            }
                            "err" => {
                                awaiting_resync_viewport = false;
                                outbox.send_json(OutboxTier::Critical, &v)
                            }
                            _ => outbox.send_json_sub(local_sub_id, &v),
                        };
                        if !ok && outbox.is_closed() {
                            clean_shutdown = true;
                            break;
                        }
                    }
                    Some(Ok(TungMsg::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }

    // Drain any already-queued outbound frames and close the peer WebSocket cleanly
    // within `BRIDGE_DRAIN_TIMEOUT` (< `shutdown()`'s 500ms budget) in this same task
    // so aborting the bridge task can never leak a detached writer task.
    if clean_shutdown {
        let _ = tokio::time::timeout(BRIDGE_DRAIN_TIMEOUT, async {
            while let Ok(cmd) = peer_rx.try_recv() {
                if let BridgeOutbound::Wire(msg) = cmd {
                    if sink.send(msg).await.is_err() {
                        return;
                    }
                }
            }
            let _ = sink.close().await;
        })
        .await;
    } else {
        outbox.send_json(
            OutboxTier::Critical,
            &json!({ "t": "err", "id": local_id, "error": "remote peer disconnected" }),
        );
        let _ = tokio::time::timeout(BRIDGE_DRAIN_TIMEOUT, sink.close()).await;
    }
}
