//! Zero-copy multi-host WS v2 remote bridge.
//!
//! Remaps `sub_id` across peer `/ws` connections in-place and forwards binary
//! `TERM_INPUT`, `TERM_RESIZE`, `TERM_SCROLLBACK_REQ` plus text control frames
//! (`term_pause`, `term_resume`, `term_input`, `own_block`, `resize`).

use std::sync::atomic::AtomicU16;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message as TungMsg;

use crate::ws::outbox::{OutboxTier, PriorityOutbox};
use crate::ws::{tier_for_ftype, HEADER_LEN, WIRE_VERSION};

const REMOTE_SUB_ID: u16 = 1;
const BRIDGE_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const BRIDGE_DRAIN_TIMEOUT: Duration = Duration::from_millis(200);
const BRIDGE_QUEUE_CAP: usize = 1024;

pub struct RemoteBridge {
    local_id: String,
    peer_tx: Option<mpsc::Sender<TungMsg>>,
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
        client_id: String,
        local_id: String,
        local_sub_id: u16,
        node_ip: String,
        name: String,
        since_seq: u64,
        want_scrollback: bool,
        focused: Arc<AtomicU16>,
        outbox: PriorityOutbox,
    ) -> Self {
        let (peer_tx, peer_rx) = mpsc::channel::<TungMsg>(BRIDGE_QUEUE_CAP);
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let profile = BridgeProfile {
            local_id: local_id.clone(),
            local_sub_id,
            focused,
            outbox,
        };
        let task = tokio::spawn(run_remote_bridge(
            ws_url,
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
        tx.try_send(TungMsg::Binary(buf)).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => "remote bridge send queue full",
            mpsc::error::TrySendError::Closed(_) => "remote bridge disconnected",
        })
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
        tx.try_send(TungMsg::Text(remapped)).map_err(|e| match e {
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
    focused: Arc<AtomicU16>,
    outbox: PriorityOutbox,
}

#[allow(clippy::too_many_arguments)]
async fn run_remote_bridge(
    ws_url: String,
    client_id: String,
    node_ip: String,
    name: String,
    since_seq: u64,
    want_scrollback: bool,
    peer_rx: mpsc::Receiver<TungMsg>,
    mut shutdown_rx: oneshot::Receiver<()>,
    profile: BridgeProfile,
) {
    let connect_fut = tokio::time::timeout(BRIDGE_CONNECT_TIMEOUT, async {
        let (ws, _) = tokio_tungstenite::connect_async(&ws_url)
            .await
            .map_err(|e| format!("remote host {node_ip} unreachable: {e}"))?;
        let (mut sink, stream) = ws.split();

        if !client_id.is_empty() {
            let hello_cmd = json!({
                "t": "hello",
                "client_id": client_id,
                "client_kind": "bridge",
            });
            sink.send(TungMsg::Text(hello_cmd.to_string()))
                .await
                .map_err(|e| format!("remote host {node_ip} hello failed: {e}"))?;
        }

        let sub_cmd = json!({
            "t": "sub",
            "id": profile.local_id,
            "sub_id": REMOTE_SUB_ID,
            "node_ip": node_ip,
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
    mut peer_rx: mpsc::Receiver<TungMsg>,
    mut shutdown_rx: oneshot::Receiver<()>,
    profile: BridgeProfile,
) {
    let BridgeProfile {
        local_id,
        local_sub_id,
        focused,
        outbox,
    } = profile;

    let mut clean_shutdown = false;
    loop {
        tokio::select! {
            _ = &mut shutdown_rx => {
                clean_shutdown = true;
                break;
            }
            outbound = peer_rx.recv() => {
                match outbound {
                    Some(msg) => {
                        if sink.send(msg).await.is_err() {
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
                            let be = local_sub_id.to_be_bytes();
                            raw[2] = be[0];
                            raw[3] = be[1];
                            let tier = tier_for_ftype(&focused, local_sub_id, ftype);
                            if !outbox.send_binary(tier, Bytes::from(raw)) && outbox.is_closed() {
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
                        let tier = match t {
                            "term_input_ack" => {
                                if let Some(obj) = v.as_object_mut() {
                                    obj.insert("sub_id".into(), json!(local_sub_id));
                                }
                                OutboxTier::Critical
                            }
                            "err" => OutboxTier::Critical,
                            _ => OutboxTier::Active,
                        };
                        if !outbox.send_json(tier, &v) && outbox.is_closed() {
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
            while let Ok(msg) = peer_rx.try_recv() {
                if sink.send(msg).await.is_err() {
                    return;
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
