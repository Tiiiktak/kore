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

pub struct RemoteBridge {
    peer_tx: Option<mpsc::Sender<TungMsg>>,
    task: JoinHandle<()>,
    shutdown_tx: Option<oneshot::Sender<()>>,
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
        let (peer_tx, peer_rx) = mpsc::channel::<TungMsg>(256);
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
            peer_tx: Some(peer_tx),
            task,
            shutdown_tx: Some(shutdown_tx),
        }
    }

    /// Forward a binary client frame (`TERM_INPUT`, `TERM_RESIZE`, `TERM_SCROLLBACK_REQ`)
    /// to the remote peer, remapping `sub_id` to `REMOTE_SUB_ID` (`1`).
    pub fn forward_binary(&self, raw: &[u8]) {
        if raw.len() < HEADER_LEN {
            return;
        }
        let mut buf = raw.to_vec();
        let be = REMOTE_SUB_ID.to_be_bytes();
        buf[2] = be[0];
        buf[3] = be[1];
        if let Some(tx) = &self.peer_tx {
            let _ = tx.try_send(TungMsg::Binary(buf));
        }
    }

    /// Forward a text control frame (`term_pause`, `term_resume`, `term_input`, `own_block`, `resize`).
    pub fn forward_text(&self, txt: String) {
        if let Some(tx) = &self.peer_tx {
            let _ = tx.try_send(TungMsg::Text(txt));
        }
    }

    pub fn abort(&self) {
        self.task.abort();
    }

    /// Request a clean bridge teardown and wait until the peer writer task has
    /// flushed queued control/input frames and closed the peer WebSocket.
    pub async fn shutdown(&mut self) {
        // Dropping the sender lets the writer drain already queued frames and
        // close the peer WebSocket cleanly before this bridge is torn down.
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
    // Forward peer-originated frames without holding the bridge's reader task
    // hostage. The writer finishes when every sender clone (the bridge itself
    // and any in-flight forward calls) is dropped, or when the socket errors.
    let mut writer = tokio::spawn(async move {
        while let Some(msg) = peer_rx.recv().await {
            if sink.send(msg).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });

    loop {
        tokio::select! {
            _ = &mut shutdown_rx => break,
            res = &mut writer => {
                let _ = res;
                break;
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
                            break;
                        }
                    }
                    Some(Ok(TungMsg::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
    // The writer exits once every sender clone is dropped, after draining any
    // queued frames, and sends a clean WebSocket close frame. Only abort if a
    // peer or writer task is stuck.
    if tokio::time::timeout(std::time::Duration::from_millis(500), &mut writer)
        .await
        .is_err()
    {
        writer.abort();
        let _ = writer.await;
    }
}
