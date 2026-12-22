//! Production Zero-Knowledge Public Edge Relay Server for Kore v2.1.
//!
//! Private intranet hosts dial OUT via persistent WebSocket (`/ws/host`), requiring
//! zero inbound firewall ports. Native iOS/macOS, CLI, and Web clients connect to:
//! - `/ws/client/{host_id}` for multiplexed WebSocket v2 control/data frames
//! - `/api/relay/{host_id}/*path` for multiplexed HTTP RPC tunneling
//!
//! Per-host authentication is enforced by the target daemon: the relay forwards the
//! client's `Authorization` / `?token=` credentials inside `OP_CLIENT_OPEN` and
//! `OP_HTTP_REQ` so a shared relay token never bypasses per-host daemon authentication.

pub mod router;

use std::borrow::Cow;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{
    atomic::{AtomicU32, AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use axum::body::Body;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use axum::{Json, Router};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use kore_proto::auth::{ct_eq, is_valid_id, parse_bearer};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};
use tracing::{info, warn};

use crate::router::{
    decode_tunnel_msg, encode_tunnel_msg, ClientCloseMeta, ClientOpenMeta, TunnelHttpRequest,
    TunnelHttpResponse, OP_CLIENT_BIN, OP_CLIENT_CLOSE, OP_CLIENT_OPEN, OP_CLIENT_TEXT,
    OP_DAEMON_BIN, OP_DAEMON_TEXT, OP_HTTP_REQ, OP_HTTP_RESP,
};

const MAX_WS_MSG_BYTES: usize = 4 * 1024 * 1024;
/// Keep raw HTTP body <= 2.5 MiB so base64 (~3.33 MiB) + JSON envelope fits under 4 MiB WS frame.
const MAX_HTTP_BODY_BYTES: usize = 2_500_000;
const BOUNDED_CH_CAP: usize = 512;
const MAX_CLIENTS_PER_HOST: usize = 128;
const MAX_PENDING_HTTP_PER_HOST: usize = 256;
const WS_PING_INTERVAL: Duration = Duration::from_secs(25);
const WS_IDLE_TIMEOUT: Duration = Duration::from_secs(90);
const CLIENT_SEND_TIMEOUT: Duration = Duration::from_secs(5);
const HTTP_TUNNEL_TIMEOUT: Duration = Duration::from_secs(30);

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
    node_id: Option<String>,
    connected_at: u64,
    tx_to_daemon: mpsc::Sender<Bytes>,
    clients: HashMap<u32, mpsc::Sender<Message>>,
    http_pending: HashMap<u32, oneshot::Sender<TunnelHttpResponse>>,
}

#[derive(Clone)]
pub struct RelayState {
    token: String,
    tls_fingerprint: Option<String>,
    next_conn_id: Arc<AtomicU32>,
    next_http_id: Arc<AtomicU32>,
    next_tunnel_id: Arc<AtomicU64>,
    hosts: Arc<Mutex<HashMap<String, HostTunnel>>>,
}

impl RelayState {
    pub fn new(token: String) -> Self {
        Self {
            token,
            tls_fingerprint: None,
            next_conn_id: Arc::new(AtomicU32::new(1)),
            next_http_id: Arc::new(AtomicU32::new(1)),
            next_tunnel_id: Arc::new(AtomicU64::new(1)),
            hosts: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn with_tls_fingerprint(mut self, fp: String) -> Self {
        self.tls_fingerprint = Some(fp);
        self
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
    node_id: Option<String>,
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
        .route("/healthz", get(health_handler))
        .route("/api/hosts", get(hosts_handler))
        .route("/ws/host", get(ws_host_handler))
        .route("/ws/client/:host_id", get(ws_client_handler))
        .route("/api/relay/:host_id", any(relay_http_root_handler))
        .route("/api/relay/:host_id/*path", any(relay_http_path_handler))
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
        "tls": st.tls_fingerprint.is_some(),
        "tls_fingerprint": st.tls_fingerprint,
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
    let node_id = q
        .node_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    // Guard against silent `host_id` takeover by a different daemon sharing the relay token:
    // if an active tunnel has a `node_id`, reject any incoming tunnel whose `node_id` does not
    // match (including omitted `node_id == None`).
    {
        let map = st.hosts.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = map.get(&host_id) {
            if existing
                .node_id
                .as_deref()
                .is_some_and(|existing_nid| node_id.as_deref() != Some(existing_nid))
            {
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({
                        "ok": false,
                        "error": format!("host_id {host_id:?} is already owned by another active node")
                    })),
                )
                    .into_response();
            }
        }
    }
    let label = if q.label.trim().is_empty() {
        host_id.clone()
    } else {
        q.label.trim().to_string()
    };
    ws.max_message_size(MAX_WS_MSG_BYTES)
        .on_upgrade(move |socket| handle_host_socket(st, host_id, label, node_id, socket))
}

async fn handle_host_socket(
    st: RelayState,
    host_id: String,
    label: String,
    node_id: Option<String>,
    socket: WebSocket,
) {
    let tunnel_id = st.next_tunnel_id.fetch_add(1, Ordering::Relaxed);
    let (mut sink, mut stream) = socket.split();
    let (tx_to_daemon, mut rx_to_daemon) = mpsc::channel::<Bytes>(BOUNDED_CH_CAP);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    // Re-check ownership atomically under the hosts lock before inserting to prevent TOCTOU takeover.
    let conflicted = {
        let mut map = st.hosts.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = map.get(&host_id) {
            if existing
                .node_id
                .as_deref()
                .is_some_and(|existing_nid| node_id.as_deref() != Some(existing_nid))
            {
                true
            } else {
                map.insert(
                    host_id.clone(),
                    HostTunnel {
                        tunnel_id,
                        label: label.clone(),
                        node_id,
                        connected_at: now,
                        tx_to_daemon: tx_to_daemon.clone(),
                        clients: HashMap::new(),
                        http_pending: HashMap::new(),
                    },
                );
                false
            }
        } else {
            map.insert(
                host_id.clone(),
                HostTunnel {
                    tunnel_id,
                    label: label.clone(),
                    node_id,
                    connected_at: now,
                    tx_to_daemon: tx_to_daemon.clone(),
                    clients: HashMap::new(),
                    http_pending: HashMap::new(),
                },
            );
            false
        }
    };
    if conflicted {
        let _ = sink
            .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                code: 1008,
                reason: std::borrow::Cow::Borrowed("host_id owned by another active node"),
            })))
            .await;
        return;
    }
    info!(%host_id, %label, tunnel_id, "host tunnel registered on relay");

    let (ctrl_tx, mut ctrl_rx) = mpsc::channel::<Message>(32);
    let mut writer = tokio::spawn(async move {
        let mut ping_tick = tokio::time::interval(WS_PING_INTERVAL);
        ping_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ping_tick.tick().await;
        loop {
            tokio::select! {
                _ = ping_tick.tick() => {
                    if sink.send(Message::Ping(Vec::new())).await.is_err() {
                        break;
                    }
                }
                ctrl = ctrl_rx.recv() => {
                    let Some(m) = ctrl else { break };
                    if sink.send(m).await.is_err() {
                        break;
                    }
                }
                frame = rx_to_daemon.recv() => {
                    let Some(frame) = frame else { break };
                    if sink.send(Message::Binary(frame.to_vec())).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    let mut last_rx = Instant::now();
    let mut idle_tick = tokio::time::interval(WS_PING_INTERVAL);
    idle_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    idle_tick.tick().await;

    loop {
        tokio::select! {
            _ = &mut writer => break,
            _ = idle_tick.tick() => {
                if last_rx.elapsed() > WS_IDLE_TIMEOUT {
                    warn!(%host_id, tunnel_id, "host tunnel keepalive timeout; closing");
                    break;
                }
            }
            next = stream.next() => {
                match next {
                    Some(Ok(Message::Binary(raw))) => {
                        last_rx = Instant::now();
                        let Some((op, conn_id, payload)) = decode_tunnel_msg(&raw) else {
                            continue;
                        };
                        match op {
                            OP_DAEMON_TEXT | OP_DAEMON_BIN => {
                                let client_tx = {
                                    let map = st.hosts.lock().unwrap_or_else(|e| e.into_inner());
                                    map.get(&host_id)
                                        .filter(|t| t.tunnel_id == tunnel_id)
                                        .and_then(|t| t.clients.get(&conn_id).cloned())
                                };
                                if let Some(tx) = client_tx {
                                    let msg = if op == OP_DAEMON_TEXT {
                                        Message::Text(String::from_utf8_lossy(payload).to_string())
                                    } else {
                                        Message::Binary(payload.to_vec())
                                    };
                                    // Never silently drop a frame (which would corrupt gapless seq):
                                    // if a client's bounded queue is completely full or closed,
                                    // evict that slow/dead client cleanly so it reconnects & resyncs.
                                    if let Err(err) = tx.try_send(msg) {
                                        match err {
                                            mpsc::error::TrySendError::Full(_) => {
                                                warn!(%host_id, conn_id, "evicting slow relay client to preserve gapless sequence");
                                            }
                                            mpsc::error::TrySendError::Closed(_) => {}
                                        }
                                        let removed = {
                                            let mut map = st.hosts.lock().unwrap_or_else(|e| e.into_inner());
                                            map.get_mut(&host_id)
                                                .filter(|t| t.tunnel_id == tunnel_id)
                                                .and_then(|t| t.clients.remove(&conn_id))
                                        };
                                        drop(removed);
                                        let _ = tx_to_daemon.try_send(encode_tunnel_msg(OP_CLIENT_CLOSE, conn_id, &[]));
                                    }
                                }
                            }
                            OP_CLIENT_CLOSE => {
                                // Daemon explicitly closed this client (e.g. failed per-host auth
                                // or kicked): remove from map and send WS Close frame so zero
                                // zombie sockets remain.
                                let removed = {
                                    let mut map = st.hosts.lock().unwrap_or_else(|e| e.into_inner());
                                    map.get_mut(&host_id)
                                        .filter(|t| t.tunnel_id == tunnel_id)
                                        .and_then(|t| t.clients.remove(&conn_id))
                                };
                                if let Some(tx) = removed {
                                    let close_meta = serde_json::from_slice::<ClientCloseMeta>(payload)
                                        .unwrap_or(ClientCloseMeta {
                                            code: 1000,
                                            reason: String::new(),
                                        });
                                    let close_frame = CloseFrame {
                                        code: close_meta.code,
                                        reason: Cow::Owned(close_meta.reason),
                                    };
                                    let _ = tx.try_send(Message::Close(Some(close_frame)));
                                    // Dropping `tx` terminates the client writer & reader cleanly.
                                }
                            }
                            OP_HTTP_RESP => {
                                let waiter = {
                                    let mut map = st.hosts.lock().unwrap_or_else(|e| e.into_inner());
                                    map.get_mut(&host_id)
                                        .filter(|t| t.tunnel_id == tunnel_id)
                                        .and_then(|t| t.http_pending.remove(&conn_id))
                                };
                                if let Some(tx) = waiter {
                                    if let Ok(resp) = serde_json::from_slice::<TunnelHttpResponse>(payload) {
                                        let _ = tx.send(resp);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    Some(Ok(Message::Ping(p))) => {
                        last_rx = Instant::now();
                        let _ = ctrl_tx.try_send(Message::Pong(p));
                    }
                    Some(Ok(Message::Pong(_))) | Some(Ok(Message::Text(_))) => {
                        last_rx = Instant::now();
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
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
    let auth_header = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let query_token = q
        .token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    // Require client credentials to be present before upgrading; the target daemon
    // verifies those credentials against its own per-host auth store (master token,
    // paired client tokens, or share links).
    if auth_header.is_none() && query_token.is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    {
        let map = st.hosts.lock().unwrap_or_else(|e| e.into_inner());
        let Some(tunnel) = map.get(&host_id) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if tunnel.clients.len() >= MAX_CLIENTS_PER_HOST {
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        }
    }
    let open_meta = ClientOpenMeta {
        authorization: auth_header,
        query_token,
    };
    ws.max_message_size(MAX_WS_MSG_BYTES)
        .on_upgrade(move |socket| handle_client_socket(st, host_id, open_meta, socket))
}

async fn handle_client_socket(
    st: RelayState,
    host_id: String,
    open_meta: ClientOpenMeta,
    socket: WebSocket,
) {
    let conn_id = st.next_conn_id.fetch_add(1, Ordering::Relaxed);
    let (mut sink, mut stream) = socket.split();
    let (tx_to_client, mut rx_to_client) = mpsc::channel::<Message>(BOUNDED_CH_CAP);

    let inserted = {
        let mut map = st.hosts.lock().unwrap_or_else(|e| e.into_inner());
        let Some(tunnel) = map.get_mut(&host_id) else {
            return;
        };
        if tunnel.clients.len() >= MAX_CLIENTS_PER_HOST {
            None
        } else {
            tunnel.clients.insert(conn_id, tx_to_client.clone());
            Some((tunnel.tunnel_id, tunnel.tx_to_daemon.clone()))
        }
    };
    let Some((tunnel_id, tx_to_daemon)) = inserted else {
        let _ = sink
            .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                code: 1013,
                reason: std::borrow::Cow::Borrowed("relay host client limit exceeded"),
            })))
            .await;
        return;
    };

    let open_payload = serde_json::to_vec(&open_meta).unwrap_or_default();
    if tokio::time::timeout(
        CLIENT_SEND_TIMEOUT,
        tx_to_daemon.send(encode_tunnel_msg(OP_CLIENT_OPEN, conn_id, &open_payload)),
    )
    .await
    .is_err()
    {
        let mut map = st.hosts.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tunnel) = map.get_mut(&host_id).filter(|t| t.tunnel_id == tunnel_id) {
            tunnel.clients.remove(&conn_id);
        }
        return;
    }

    let mut writer = tokio::spawn(async move {
        let mut ping_tick = tokio::time::interval(WS_PING_INTERVAL);
        ping_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ping_tick.tick().await;
        loop {
            tokio::select! {
                _ = ping_tick.tick() => {
                    if sink.send(Message::Ping(Vec::new())).await.is_err() {
                        break;
                    }
                }
                msg = rx_to_client.recv() => {
                    let Some(msg) = msg else { break };
                    let is_close = matches!(msg, Message::Close(_));
                    if sink.send(msg).await.is_err() {
                        break;
                    }
                    if is_close {
                        let _ = sink.flush().await;
                        break;
                    }
                }
            }
        }
    });

    let mut last_rx = Instant::now();
    let mut idle_tick = tokio::time::interval(WS_PING_INTERVAL);
    idle_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    idle_tick.tick().await;

    loop {
        tokio::select! {
            _ = &mut writer => break,
            _ = idle_tick.tick() => {
                if last_rx.elapsed() > WS_IDLE_TIMEOUT {
                    break;
                }
            }
            next = stream.next() => {
                match next {
                    Some(Ok(Message::Text(txt))) => {
                        last_rx = Instant::now();
                        let frame = encode_tunnel_msg(OP_CLIENT_TEXT, conn_id, txt.as_bytes());
                        if tokio::time::timeout(CLIENT_SEND_TIMEOUT, tx_to_daemon.send(frame))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    Some(Ok(Message::Binary(bin))) => {
                        last_rx = Instant::now();
                        let frame = encode_tunnel_msg(OP_CLIENT_BIN, conn_id, &bin);
                        if tokio::time::timeout(CLIENT_SEND_TIMEOUT, tx_to_daemon.send(frame))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    Some(Ok(Message::Ping(p))) => {
                        last_rx = Instant::now();
                        let _ = tx_to_client.try_send(Message::Pong(p));
                    }
                    Some(Ok(Message::Pong(_))) => {
                        last_rx = Instant::now();
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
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

async fn relay_http_root_handler(
    State(st): State<RelayState>,
    Path(host_id): Path<String>,
    req: Request<Body>,
) -> Response {
    tunnel_http_request(st, host_id, "/".to_string(), req).await
}

async fn relay_http_path_handler(
    State(st): State<RelayState>,
    Path((host_id, rest_path)): Path<(String, String)>,
    req: Request<Body>,
) -> Response {
    let target_path = if rest_path.starts_with('/') {
        rest_path
    } else {
        format!("/{rest_path}")
    };
    tunnel_http_request(st, host_id, target_path, req).await
}

fn is_hop_by_hop_header(name: &str) -> bool {
    matches!(
        name,
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "host"
            | "content-length"
    )
}

async fn tunnel_http_request(
    st: RelayState,
    host_id: String,
    target_path: String,
    req: Request<Body>,
) -> Response {
    let (parts, body) = req.into_parts();
    let path_and_query = match parts.uri.query() {
        Some(q) if !q.is_empty() => format!("{target_path}?{q}"),
        _ => target_path,
    };

    let body_bytes = match tokio::time::timeout(
        Duration::from_secs(15),
        axum::body::to_bytes(body, MAX_HTTP_BODY_BYTES),
    )
    .await
    {
        Ok(Ok(b)) => b,
        Ok(Err(_)) => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(serde_json::json!({"ok": false, "error": "request body too large"})),
            )
                .into_response();
        }
        Err(_) => {
            return (
                StatusCode::REQUEST_TIMEOUT,
                Json(serde_json::json!({"ok": false, "error": "request body read timed out"})),
            )
                .into_response();
        }
    };

    let mut fwd_headers = Vec::new();
    for (k, v) in &parts.headers {
        let key_lower = k.as_str().to_ascii_lowercase();
        if is_hop_by_hop_header(&key_lower) {
            continue;
        }
        if let Ok(val) = v.to_str() {
            fwd_headers.push((key_lower, val.to_string()));
        }
    }

    let req_id = st.next_http_id.fetch_add(1, Ordering::Relaxed);
    let (resp_tx, resp_rx) = oneshot::channel::<TunnelHttpResponse>();

    let (tunnel_id, tx_to_daemon) = {
        let mut map = st.hosts.lock().unwrap_or_else(|e| e.into_inner());
        let Some(tunnel) = map.get_mut(&host_id) else {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({
                    "ok": false,
                    "error": { "code": "not_found", "message": format!("relay host '{host_id}' is offline"), "status": 404 }
                })),
            )
                .into_response();
        };
        if tunnel.http_pending.len() >= MAX_PENDING_HTTP_PER_HOST {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(serde_json::json!({
                    "ok": false,
                    "error": "relay host pending HTTP request limit exceeded"
                })),
            )
                .into_response();
        }
        tunnel.http_pending.insert(req_id, resp_tx);
        (tunnel.tunnel_id, tunnel.tx_to_daemon.clone())
    };

    let tunnel_req = TunnelHttpRequest {
        method: parts.method.as_str().to_string(),
        path_and_query,
        headers: fwd_headers,
        body_b64: if body_bytes.is_empty() {
            String::new()
        } else {
            B64.encode(&body_bytes)
        },
    };
    let encoded = match serde_json::to_vec(&tunnel_req) {
        Ok(pl) => encode_tunnel_msg(OP_HTTP_REQ, req_id, &pl),
        Err(e) => {
            cleanup_pending_http(&st, &host_id, tunnel_id, req_id);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"ok": false, "error": e.to_string()})),
            )
                .into_response();
        }
    };

    if tokio::time::timeout(CLIENT_SEND_TIMEOUT, tx_to_daemon.send(encoded))
        .await
        .is_err()
    {
        cleanup_pending_http(&st, &host_id, tunnel_id, req_id);
        return (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({"ok": false, "error": "relay host tunnel congested or closed"})),
        )
            .into_response();
    }

    match tokio::time::timeout(HTTP_TUNNEL_TIMEOUT, resp_rx).await {
        Ok(Ok(resp)) => {
            let status = StatusCode::from_u16(resp.status).unwrap_or(StatusCode::BAD_GATEWAY);
            let body_vec = if resp.body_b64.is_empty() {
                Vec::new()
            } else {
                B64.decode(resp.body_b64.as_bytes()).unwrap_or_default()
            };
            let mut builder = Response::builder().status(status);
            for (k, v) in resp.headers {
                let key_lower = k.to_ascii_lowercase();
                if is_hop_by_hop_header(&key_lower) {
                    continue;
                }
                if let (Ok(hn), Ok(hv)) = (
                    HeaderName::from_bytes(key_lower.as_bytes()),
                    HeaderValue::from_str(&v),
                ) {
                    builder = builder.header(hn, hv);
                }
            }
            builder
                .body(Body::from(body_vec))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        Ok(Err(_)) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({"ok": false, "error": "relay host disconnected"})),
        )
            .into_response(),
        Err(_) => {
            cleanup_pending_http(&st, &host_id, tunnel_id, req_id);
            (
                StatusCode::GATEWAY_TIMEOUT,
                Json(serde_json::json!({"ok": false, "error": "relay HTTP tunnel timed out"})),
            )
                .into_response()
        }
    }
}

fn cleanup_pending_http(st: &RelayState, host_id: &str, tunnel_id: u64, req_id: u32) {
    let mut map = st.hosts.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(tunnel) = map.get_mut(host_id).filter(|t| t.tunnel_id == tunnel_id) {
        tunnel.http_pending.remove(&req_id);
    }
}
