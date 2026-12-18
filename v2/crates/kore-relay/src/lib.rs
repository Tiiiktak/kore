//! Zero-knowledge public edge Relay Server for Kore v2.
//!
//! Private intranet hosts dial OUT via persistent WebSocket (`/ws/host`), requiring
//! zero inbound firewall ports. Native iOS/macOS, CLI, and Web clients connect to
//! `/ws/client/{host_id}` and exchange opaque WS v2 frames with the target daemon.

pub mod router;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{
    atomic::{AtomicU32, AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use kore_proto::auth::{ct_eq, is_valid_id, parse_bearer};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tracing::{info, warn};

use crate::router::{
    decode_tunnel_msg, encode_tunnel_msg, OP_CLIENT_BIN, OP_CLIENT_CLOSE, OP_CLIENT_OPEN,
    OP_CLIENT_TEXT, OP_DAEMON_BIN, OP_DAEMON_TEXT,
};

const MAX_WS_MSG_BYTES: usize = 4 * 1024 * 1024;
const BOUNDED_CH_CAP: usize = 512;

#[derive(Debug, Clone, Serialize)]
pub struct RelayHostSummary {
    pub host_id: String,
    pub label: String,
    pub connected_at: u64,
    pub clients: usize,
}

struct HostTunnel {
    tunnel_id: u64,
    label: String,
    connected_at: u64,
    tx_to_daemon: mpsc::Sender<Bytes>,
    clients: HashMap<u32, mpsc::Sender<Message>>,
}

#[derive(Clone)]
pub struct RelayState {
    token: String,
    next_conn_id: Arc<AtomicU32>,
    next_tunnel_id: Arc<AtomicU64>,
    hosts: Arc<Mutex<HashMap<String, HostTunnel>>>,
}

impl RelayState {
    pub fn new(token: String) -> Self {
        Self {
            token,
            next_conn_id: Arc::new(AtomicU32::new(1)),
            next_tunnel_id: Arc::new(AtomicU64::new(1)),
            hosts: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn authorized(&self, headers: &HeaderMap, q_token: Option<&str>) -> bool {
        if let Some(val) = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
        {
            if let Some(b) = parse_bearer(val) {
                if ct_eq(b, &self.token) {
                    return true;
                }
            }
        }
        if let Some(qt) = q_token {
            return ct_eq(qt, &self.token);
        }
        false
    }

    pub fn list_hosts(&self) -> Vec<RelayHostSummary> {
        let map = self.hosts.lock().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<_> = map
            .iter()
            .map(|(id, t)| RelayHostSummary {
                host_id: id.clone(),
                label: t.label.clone(),
                connected_at: t.connected_at,
                clients: t.clients.len(),
            })
            .collect();
        out.sort_by(|a, b| a.host_id.cmp(&b.host_id));
        out
    }
}

#[derive(Deserialize)]
struct HostQuery {
    host_id: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    token: Option<String>,
}

#[derive(Deserialize)]
struct ClientQuery {
    #[serde(default)]
    token: Option<String>,
}

pub fn build_router(state: RelayState) -> Router {
    Router::new()
        .route("/health", get(health_handler))
        .route("/api/hosts", get(hosts_handler))
        .route("/ws/host", get(ws_host_handler))
        .route("/ws/client/:host_id", get(ws_client_handler))
        .with_state(state)
}

pub async fn serve(bind: SocketAddr, token: String) -> Result<()> {
    let state = RelayState::new(token);
    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind(bind).await?;
    info!(%bind, "kore-relay listening");
    axum::serve(listener, app).await?;
    Ok(())
}

async fn health_handler(State(st): State<RelayState>) -> impl IntoResponse {
    let online = st.hosts.lock().unwrap_or_else(|e| e.into_inner()).len();
    Json(serde_json::json!({
        "ok": true,
        "role": "relay",
        "hosts_online": online,
    }))
}

async fn hosts_handler(
    State(st): State<RelayState>,
    headers: HeaderMap,
    Query(q): Query<ClientQuery>,
) -> impl IntoResponse {
    if !st.authorized(&headers, q.token.as_deref()) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"ok": false, "error": "unauthorized"})),
        );
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "hosts": st.list_hosts(),
        })),
    )
}

async fn ws_host_handler(
    ws: WebSocketUpgrade,
    State(st): State<RelayState>,
    headers: HeaderMap,
    Query(q): Query<HostQuery>,
) -> impl IntoResponse {
    if !st.authorized(&headers, q.token.as_deref()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if !is_valid_id(&q.host_id) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let host_id = q.host_id;
    let label = if q.label.trim().is_empty() {
        host_id.clone()
    } else {
        q.label.trim().to_string()
    };
    ws.max_message_size(MAX_WS_MSG_BYTES)
        .on_upgrade(move |socket| handle_host_socket(st, host_id, label, socket))
}

async fn handle_host_socket(st: RelayState, host_id: String, label: String, socket: WebSocket) {
    let tunnel_id = st.next_tunnel_id.fetch_add(1, Ordering::Relaxed);
    let (mut sink, mut stream) = socket.split();
    let (tx_to_daemon, mut rx_to_daemon) = mpsc::channel::<Bytes>(BOUNDED_CH_CAP);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    {
        let mut map = st.hosts.lock().unwrap_or_else(|e| e.into_inner());
        map.insert(
            host_id.clone(),
            HostTunnel {
                tunnel_id,
                label: label.clone(),
                connected_at: now,
                tx_to_daemon,
                clients: HashMap::new(),
            },
        );
    }
    info!(%host_id, %label, tunnel_id, "host tunnel registered on relay");

    let mut writer = tokio::spawn(async move {
        while let Some(frame) = rx_to_daemon.recv().await {
            if sink.send(Message::Binary(frame.to_vec())).await.is_err() {
                break;
            }
        }
    });

    loop {
        tokio::select! {
            _ = &mut writer => break,
            next = stream.next() => {
                match next {
                    Some(Ok(Message::Binary(raw))) => {
                        if let Some((op, conn_id, payload)) = decode_tunnel_msg(&raw) {
                            let client_tx = {
                                let map = st.hosts.lock().unwrap_or_else(|e| e.into_inner());
                                map.get(&host_id)
                                    .filter(|t| t.tunnel_id == tunnel_id)
                                    .and_then(|t| t.clients.get(&conn_id).cloned())
                            };
                            if let Some(tx) = client_tx {
                                let out = match op {
                                    OP_DAEMON_TEXT => Some(Message::Text(String::from_utf8_lossy(payload).to_string())),
                                    OP_DAEMON_BIN => Some(Message::Binary(payload.to_vec())),
                                    _ => None,
                                };
                                if let Some(m) = out {
                                    let _ = tx.try_send(m);
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }

    writer.abort();
    {
        let mut map = st.hosts.lock().unwrap_or_else(|e| e.into_inner());
        // Only remove if this socket is STILL the active tunnel (prevents reconnect race!)
        if map.get(&host_id).is_some_and(|t| t.tunnel_id == tunnel_id) {
            map.remove(&host_id);
        }
    }
    warn!(%host_id, tunnel_id, "host tunnel disconnected from relay");
}

async fn ws_client_handler(
    ws: WebSocketUpgrade,
    State(st): State<RelayState>,
    Path(host_id): Path<String>,
    headers: HeaderMap,
    Query(q): Query<ClientQuery>,
) -> impl IntoResponse {
    if !st.authorized(&headers, q.token.as_deref()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if !st.hosts.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&host_id) {
        return StatusCode::NOT_FOUND.into_response();
    }
    ws.max_message_size(MAX_WS_MSG_BYTES)
        .on_upgrade(move |socket| handle_client_socket(st, host_id, socket))
}

async fn handle_client_socket(st: RelayState, host_id: String, socket: WebSocket) {
    let conn_id = st.next_conn_id.fetch_add(1, Ordering::Relaxed);
    let (mut sink, mut stream) = socket.split();
    let (tx_to_client, mut rx_to_client) = mpsc::channel::<Message>(BOUNDED_CH_CAP);

    let (tunnel_id, tx_to_daemon) = {
        let mut map = st.hosts.lock().unwrap_or_else(|e| e.into_inner());
        let Some(tunnel) = map.get_mut(&host_id) else {
            return;
        };
        tunnel.clients.insert(conn_id, tx_to_client);
        (tunnel.tunnel_id, tunnel.tx_to_daemon.clone())
    };

    let _ = tx_to_daemon.send(encode_tunnel_msg(OP_CLIENT_OPEN, conn_id, &[])).await;

    let mut writer = tokio::spawn(async move {
        while let Some(msg) = rx_to_client.recv().await {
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
                    Some(Ok(Message::Text(txt))) => {
                        if tx_to_daemon.try_send(encode_tunnel_msg(OP_CLIENT_TEXT, conn_id, txt.as_bytes())).is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Binary(bin))) => {
                        if tx_to_daemon.try_send(encode_tunnel_msg(OP_CLIENT_BIN, conn_id, &bin)).is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }

    writer.abort();
    let _ = tx_to_daemon.try_send(encode_tunnel_msg(OP_CLIENT_CLOSE, conn_id, &[]));
    let mut map = st.hosts.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(tunnel) = map.get_mut(&host_id).filter(|t| t.tunnel_id == tunnel_id) {
        tunnel.clients.remove(&conn_id);
    }
}
