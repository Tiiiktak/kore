//! Outbound persistent WebSocket connector to a public `kore-relay` server.
//!
//! Enables private intranet hosts (zero inbound firewall ports) to serve native iOS,
//! macOS, CLI, and Web clients through `kore-relay` using the exact same `ws_mux` handler.

use std::collections::HashMap;
use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use kore_relay::router::{
    decode_tunnel_msg, encode_tunnel_msg, OP_CLIENT_BIN, OP_CLIENT_CLOSE, OP_CLIENT_OPEN,
    OP_CLIENT_TEXT, OP_DAEMON_BIN, OP_DAEMON_TEXT,
};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tracing::{info, warn};

use crate::server::DaemonState;
use crate::ws_mux::{run_client_session, WsEnvelope};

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
pub fn spawn_relay_connector(state: DaemonState, relay_url: String, relay_token: String) {
    tokio::spawn(async move {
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
                    backoff = Duration::from_secs(1);
                    pump_relay_tunnel(state.clone(), ws_stream).await;
                    warn!(relay = %ws_base, "relay tunnel disconnected; reconnecting");
                }
                Err(e) => {
                    warn!(relay = %ws_base, error = %e, "relay connect failed; retrying in {:?}", backoff);
                }
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(15));
        }
    });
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

    let mut clients: HashMap<u32, mpsc::UnboundedSender<WsEnvelope>> = HashMap::new();

    while let Some(Ok(msg)) = stream.next().await {
        match msg {
            Message::Binary(raw) => {
                let Some((op, conn_id, payload)) = decode_tunnel_msg(&raw) else {
                    continue;
                };
                match op {
                    OP_CLIENT_OPEN => {
                        let (in_tx, in_rx) = mpsc::unbounded_channel::<WsEnvelope>();
                        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<WsEnvelope>();
                        clients.insert(conn_id, in_tx);

                        let t_tx = tunnel_out_tx.clone();
                        tokio::spawn(async move {
                            while let Some(env) = out_rx.recv().await {
                                let encoded = match env {
                                    WsEnvelope::Text(s) => encode_tunnel_msg(OP_DAEMON_TEXT, conn_id, s.as_bytes()),
                                    WsEnvelope::Binary(b) => encode_tunnel_msg(OP_DAEMON_BIN, conn_id, &b),
                                };
                                if t_tx.send(encoded).is_err() {
                                    break;
                                }
                            }
                        });

                        let st_clone = state.clone();
                        tokio::spawn(async move {
                            run_client_session(st_clone, in_rx, out_tx).await;
                        });
                    }
                    OP_CLIENT_CLOSE => {
                        clients.remove(&conn_id);
                    }
                    OP_CLIENT_TEXT => {
                        if let Some(tx) = clients.get(&conn_id) {
                            let _ = tx.send(WsEnvelope::Text(String::from_utf8_lossy(payload).to_string()));
                        }
                    }
                    OP_CLIENT_BIN => {
                        if let Some(tx) = clients.get(&conn_id) {
                            let _ = tx.send(WsEnvelope::Binary(Bytes::copy_from_slice(payload)));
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
