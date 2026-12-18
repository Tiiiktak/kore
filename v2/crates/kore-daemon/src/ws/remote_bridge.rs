//! Zero-copy multi-host WS v2 remote bridge.
//!
//! Remaps `sub_id` across peer `/ws` connections in-place and forwards binary
//! `TERM_INPUT`, `TERM_RESIZE`, `TERM_SCROLLBACK_REQ` plus text control frames
//! (`term_pause`, `term_resume`, `term_input`, `own_block`, `resize`).

use std::sync::atomic::AtomicU16;
use std::sync::Arc;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message as TungMsg;

use crate::ws::outbox::{OutboxTier, PriorityOutbox};
use crate::ws::{tier_for_ftype, HEADER_LEN, WIRE_VERSION};

const REMOTE_SUB_ID: u16 = 1;

pub struct RemoteBridge {
    peer_tx: mpsc::Sender<TungMsg>,
    task: JoinHandle<()>,
}

impl RemoteBridge {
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
        let (peer_tx, mut peer_rx) = mpsc::channel::<TungMsg>(256);
        let task = tokio::spawn(async move {
            let Ok((ws, _)) = tokio_tungstenite::connect_async(&ws_url).await else {
                outbox.send_json(
                    OutboxTier::Critical,
                    &json!({
                        "t": "err",
                        "id": local_id,
                        "error": format!("remote host {node_ip} unreachable"),
                    }),
                );
                return;
            };
            let (mut sink, mut stream) = ws.split();
            if !client_id.is_empty() {
                let hello_cmd = json!({
                    "t": "hello",
                    "client_id": client_id,
                    "client_kind": "bridge",
                });
                if sink.send(TungMsg::Text(hello_cmd.to_string())).await.is_err() {
                    return;
                }
            }
            let sub_cmd = json!({
                "t": "sub",
                "id": local_id,
                "sub_id": REMOTE_SUB_ID,
                "node_ip": node_ip,
                "name": name,
                "since_seq": since_seq,
                "want_scrollback": want_scrollback,
            });
            if sink.send(TungMsg::Text(sub_cmd.to_string())).await.is_err() {
                return;
            }

            let mut writer = tokio::spawn(async move {
                while let Some(msg) = peer_rx.recv().await {
                    if sink.send(msg).await.is_err() {
                        break;
                    }
                }
            });

            loop {
                tokio::select! {
                    _ = &mut writer => break,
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
            writer.abort();
        });

        Self { peer_tx, task }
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
        let _ = self.peer_tx.try_send(TungMsg::Binary(buf));
    }

    /// Forward a text control frame (`term_pause`, `term_resume`, `term_input`, `own_block`, `resize`).
    pub fn forward_text(&self, txt: String) {
        let _ = self.peer_tx.try_send(TungMsg::Text(txt));
    }

    pub fn abort(&self) {
        self.task.abort();
    }
}
