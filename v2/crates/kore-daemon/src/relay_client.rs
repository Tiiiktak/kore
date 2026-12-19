//! Dynamically controllable outbound persistent WebSocket connector to `kore-relay`.
//!
//! Managed via `RelayController` inside `DaemonState` so `POST /api/v2/remote/start`
//! and `POST /api/v2/remote/stop` start/stop the live tunnel at runtime while every
//! tunneled client runs through the exact same unified WS v2 `run_ws_session` + 4-tier outbox.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use kore_relay::router::{
    decode_tunnel_msg, encode_tunnel_msg, OP_CLIENT_BIN, OP_CLIENT_CLOSE, OP_CLIENT_OPEN,
    OP_CLIENT_TEXT, OP_DAEMON_BIN, OP_DAEMON_TEXT,
};
use serde::Serialize;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tracing::{info, warn};

use crate::auth::AuthContext;
use crate::server::DaemonState;
use crate::ws::outbox::{PriorityOutbox, WsFrame};
use crate::ws::session::run_ws_session;

#[derive(Debug, Clone, Serialize)]
pub struct RelayStatus {
    pub running: bool,
    pub connected: bool,
    pub relay_url: String,
}

pub struct RelayController {
    relay_url: Option<String>,
    relay_token: Option<String>,
    connected: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl RelayController {
    pub fn new(relay_url: Option<String>, relay_token: Option<String>) -> Self {
        Self {
            relay_url: relay_url.filter(|s| !s.trim().is_empty()),
            relay_token: relay_token.filter(|s| !s.trim().is_empty()),
            connected: Arc::new(AtomicBool::new(false)),
            handle: None,
        }
    }

    pub fn set_config(&mut self, relay_url: Option<String>, relay_token: Option<String>) {
        if let Some(u) = relay_url {
            let t = u.trim().to_string();
            self.relay_url = if t.is_empty() { None } else { Some(t) };
        }
        if let Some(tok) = relay_token {
            let t = tok.trim().to_string();
            self.relay_token = if t.is_empty() { None } else { Some(t) };
        }
    }

    pub fn start(
        &mut self,
        state: DaemonState,
        url_override: Option<String>,
        token_override: Option<String>,
    ) -> Result<(), String> {
        self.set_config(url_override, token_override);
        let Some(url) = self.relay_url.clone() else {
            return Err("relay_url is not configured".into());
        };
        let tok = self
            .relay_token
            .clone()
            .unwrap_or_else(|| state.token.clone());

        self.stop();
        let connected = Arc::clone(&self.connected);
        let handle = spawn_relay_task(state, url, tok, connected);
        self.handle = Some(handle);
        Ok(())
    }

    pub fn stop(&mut self) {
        if let Some(h) = self.handle.take() {
            h.abort();
        }
        self.connected.store(false, Ordering::Relaxed);
    }

    pub fn status(&self) -> RelayStatus {
        let running = self
            .handle
            .as_ref()
            .is_some_and(|h| !h.is_finished());
        RelayStatus {
            running,
            connected: running && self.connected.load(Ordering::Relaxed),
            relay_url: self.relay_url.clone().unwrap_or_default(),
        }
    }
}

struct ConnectedGuard(Arc<AtomicBool>);
impl Drop for ConnectedGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Spawn a resilient background task maintaining an outbound WSS tunnel to `relay_url`.
pub fn spawn_relay_task(
    state: DaemonState,
    relay_url: String,
    relay_token: String,
    connected: Arc<AtomicBool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let _guard = ConnectedGuard(Arc::clone(&connected));
        let mut backoff = Duration::from_secs(1);
        loop {
            let base = relay_url.trim_end_matches('/');
            let ws_base = if let Some(rest) = base.strip_prefix("https://") {
                format!("wss://{rest}")
            } else if let Some(rest) = base.strip_prefix("http://") {
                format!("ws://{rest}")
            } else {
                base.to_string()
            };
            let url = format!(
                "{ws_base}/ws/host?host_id={}&label={}&token={}",
                pct_encode(&state.host_id),
                pct_encode(&state.label),
                pct_encode(&relay_token)
            );
            match tokio_tungstenite::connect_async(&url).await {
                Ok((ws_stream, _)) => {
                    info!(relay = %ws_base, host_id = %state.host_id, "connected outbound tunnel to kore-relay");
                    connected.store(true, Ordering::Relaxed);
                    backoff = Duration::from_secs(1);
                    pump_relay_tunnel(state.clone(), ws_stream).await;
                    connected.store(false, Ordering::Relaxed);
                    warn!(relay = %ws_base, "relay tunnel disconnected; reconnecting");
                }
                Err(e) => {
                    connected.store(false, Ordering::Relaxed);
                    warn!(relay = %ws_base, error = %e, "relay connect failed; retrying in {:?}", backoff);
                }
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(15));
        }
    })
}

async fn pump_relay_tunnel<S>(state: DaemonState, ws_stream: tokio_tungstenite::WebSocketStream<S>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut sink, mut stream) = ws_stream.split();
    let (tunnel_out_tx, mut tunnel_out_rx) = mpsc::unbounded_channel::<Bytes>();

    let writer = tokio::spawn(async move {
        while let Some(frame) = tunnel_out_rx.recv().await {
            if sink.send(Message::Binary(frame.to_vec())).await.is_err() {
                break;
            }
        }
    });

    let mut clients: HashMap<u32, mpsc::UnboundedSender<WsFrame>> = HashMap::new();

    while let Some(Ok(msg)) = stream.next().await {
        match msg {
            Message::Binary(raw) => {
                let Some((op, conn_id, payload)) = decode_tunnel_msg(&raw) else {
                    continue;
                };
                match op {
                    OP_CLIENT_OPEN => {
                        let (in_tx, in_rx) = mpsc::unbounded_channel::<WsFrame>();
                        let (outbox, mut out_rx) = PriorityOutbox::new();
                        clients.insert(conn_id, in_tx);

                        let st_clone = state.clone();
                        let auth = AuthContext::relay_token(&st_clone.token);
                        let t_tx = tunnel_out_tx.clone();
                        tokio::spawn(async move {
                            while let Some(frame) = out_rx.recv().await {
                                let encoded = match frame {
                                    WsFrame::Text(s) => encode_tunnel_msg(OP_DAEMON_TEXT, conn_id, s.as_bytes()),
                                    WsFrame::Binary(b) => encode_tunnel_msg(OP_DAEMON_BIN, conn_id, &b),
                                    WsFrame::Close { .. } => {
                                        let _ = t_tx.send(encode_tunnel_msg(OP_CLIENT_CLOSE, conn_id, &[]));
                                        break;
                                    }
                                };
                                if t_tx.send(encoded).is_err() {
                                    break;
                                }
                            }
                        });

                        tokio::spawn(async move {
                            run_ws_session(st_clone, auth, in_rx, outbox).await;
                        });
                    }
                    OP_CLIENT_CLOSE => {
                        clients.remove(&conn_id);
                    }
                    OP_CLIENT_TEXT => {
                        if let Some(tx) = clients.get(&conn_id) {
                            let _ = tx.send(WsFrame::Text(String::from_utf8_lossy(payload).to_string()));
                        }
                    }
                    OP_CLIENT_BIN => {
                        if let Some(tx) = clients.get(&conn_id) {
                            let _ = tx.send(WsFrame::Binary(Bytes::copy_from_slice(payload)));
                        }
                    }
                    _ => {}
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    clients.clear();
    writer.abort();
}
