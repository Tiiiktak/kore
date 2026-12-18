//! Axum HTTP + WebSocket v2 / Workbench WS v3 daemon server & REST endpoints.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use kore_proto::auth::{ct_eq, parse_bearer};
use kore_proto::model::{HostInfo, PaneSize};
use kore_proto::wire::ResizeLeaseAction;
use kore_proto::APP_VERSION;
use kore_pty::{CreateBlockOpts, PtyManager};
use serde::Deserialize;
use tokio::sync::{broadcast, mpsc};
use tracing::info;

use crate::cluster::{spawn_hub_join_task, ClusterRegistry};
use crate::relay_client::spawn_relay_connector;
use crate::state_store::{unix_now, WorkbenchStore};
use crate::sysinfo::detect_self_ip;
use crate::web_api::workbench_routes;
use crate::web_ws::handle_workbench_ws;
use crate::ws_mux::{run_client_session, WsEnvelope};

pub const EMBEDDED_WORKBENCH_HTML: &str =
    include_str!(concat!(env!("OUT_DIR"), "/embedded_workbench.html"));
const WEB_DEV_HTML: &str = include_str!("../../../web-dev/index.html");
const VENDOR_XTERM_JS: &str = include_str!("../../../web-dev/vendor/xterm.js");
const VENDOR_XTERM_CSS: &str = include_str!("../../../web-dev/vendor/xterm.css");
const VENDOR_FIT_JS: &str = include_str!("../../../web-dev/vendor/addon-fit.js");
const MAX_WS_MSG_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub bind: SocketAddr,
    pub host_id: String,
    pub label: String,
    pub token: String,
    pub runtime_dir: PathBuf,
    pub relay_url: Option<String>,
    pub relay_token: Option<String>,
    pub peers: Vec<String>,
    pub join_url: Option<String>,
}

#[derive(Clone)]
pub struct DaemonState {
    pub host_id: String,
    pub label: String,
    pub hostname: String,
    pub self_ip: String,
    pub bind_port: u16,
    pub token: String,
    pub relay_url: Option<String>,
    pub started_at: Instant,
    pub started_epoch: u64,
    pub pty: Arc<PtyManager>,
    pub store: WorkbenchStore,
    pub cluster: ClusterRegistry,
    pub roster_tx: broadcast::Sender<()>,
    /// Short-lived idempotency cache (`client_request_id` -> `(created_at, response_json)`)
    /// preventing duplicate block spawns on double-click or network retry.
    pub recent_starts: Arc<Mutex<HashMap<String, (Instant, serde_json::Value)>>>,
}

impl DaemonState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        host_id: String,
        label: String,
        hostname: String,
        self_ip: String,
        bind_port: u16,
        token: String,
        relay_url: Option<String>,
        pty: Arc<PtyManager>,
        runtime_dir: &std::path::Path,
    ) -> Self {
        let store = WorkbenchStore::open(runtime_dir);
        let initial_peers = store.list_peers();
        let cluster = ClusterRegistry::new(initial_peers, &token);
        let (roster_tx, _) = broadcast::channel(64);
        Self {
            host_id,
            label,
            hostname,
            self_ip,
            bind_port,
            token,
            relay_url,
            started_at: Instant::now(),
            started_epoch: unix_now(),
            pty,
            store,
            cluster,
            roster_tx,
            recent_starts: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn notify_roster(&self) {
        let _ = self.roster_tx.send(());
    }

    pub fn host_info(&self) -> HostInfo {
        HostInfo {
            host_id: self.host_id.clone(),
            label: self.label.clone(),
            hostname: self.hostname.clone(),
            version: APP_VERSION.to_string(),
            online: true,
            blocks: self.pty.list_blocks().len(),
            uptime_s: self.started_at.elapsed().as_secs(),
        }
    }

    pub fn authorized(&self, headers: &HeaderMap, q_token: Option<&str>) -> bool {
        if let Some(v) = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
        {
            if let Some(b) = parse_bearer(v) {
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
}

pub fn build_router(state: DaemonState) -> Router {
    Router::new()
        .route("/", get(index_handler))
        .route("/dev", get(dev_index_handler))
        .route("/vendor/xterm.js", get(vendor_xterm_js))
        .route("/vendor/xterm.css", get(vendor_xterm_css))
        .route("/vendor/addon-fit.js", get(vendor_fit_js))
        .route("/health", get(health_handler))
        .route("/healthz", get(health_handler))
        .route("/ws", get(ws_handler))
        .route("/api/host", get(host_handler))
        .route("/api/blocks", get(list_blocks_handler).post(create_block_handler))
        .route("/api/blocks/:id", delete(kill_block_handler))
        .route("/api/blocks/:id/capture", get(capture_block_handler))
        .route("/api/blocks/:id/input", post(input_block_handler))
        .route("/api/blocks/:id/resize", post(resize_block_handler))
        .route("/api/blocks/:id/wake", post(wake_block_handler))
        .merge(workbench_routes())
        .with_state(state)
}

pub async fn serve(cfg: DaemonConfig) -> Result<()> {
    let pty = PtyManager::boot(cfg.host_id.clone(), cfg.runtime_dir.clone()).await?;
    let hostname = std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| cfg.label.clone());
    let self_ip = detect_self_ip();

    let state = DaemonState::new(
        cfg.host_id.clone(),
        cfg.label.clone(),
        hostname.clone(),
        self_ip.clone(),
        cfg.bind.port(),
        cfg.token.clone(),
        cfg.relay_url.clone(),
        Arc::clone(&pty),
        &cfg.runtime_dir,
    );

    // Register any static CLI `--peer` nodes into ClusterRegistry
    for raw_peer in &cfg.peers {
        if let Some(p) = ClusterRegistry::parse_peer_spec(raw_peer, &cfg.token) {
            state.cluster.upsert_peer(crate::cluster::PeerEntry {
                node_ip: p.node_ip.clone(),
                hostname: p.label.clone(),
                label: p.label.clone(),
                base_url: p.base_url.clone(),
                token: p.token.clone(),
                version: String::new(),
                sessions: 0,
                last_seen: unix_now(),
                static_peer: true,
            });
        }
    }

    // Optional auto-join heartbeat to a cluster hub (`--join http://hub:8298`)
    if let Some(join_url) = cfg.join_url.filter(|s| !s.trim().is_empty()) {
        spawn_hub_join_task(
            join_url,
            cfg.token.clone(),
            self_ip,
            hostname,
            cfg.label.clone(),
            cfg.bind.port(),
            Arc::clone(&pty),
        );
    }

    // Periodic CRC32 VtStore checkpoint persistence
    let cp_pty = Arc::clone(&pty);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(30));
        loop {
            tick.tick().await;
            cp_pty.flush_checkpoints();
        }
    });

    // Optional outbound Relay tunnel (zero inbound ports needed!)
    if let Some(relay_url) = cfg.relay_url.filter(|s| !s.trim().is_empty()) {
        let rtok = cfg.relay_token.unwrap_or_else(|| cfg.token.clone());
        spawn_relay_connector(state.clone(), relay_url, rtok);
    }

    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind(cfg.bind).await?;
    info!(bind = %cfg.bind, host_id = %cfg.host_id, "kore-daemon v2 listening");

    let shutdown_pty = Arc::clone(&pty);
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            info!("kore-daemon shutting down; flushing VtStore checkpoints (live shims remain running)");
            shutdown_pty.flush_checkpoints();
        })
        .await?;
    Ok(())
}

#[derive(Deserialize)]
struct TokenQuery {
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    proto: Option<u32>,
}

async fn index_handler() -> impl IntoResponse {
    Html(EMBEDDED_WORKBENCH_HTML)
}

async fn dev_index_handler() -> impl IntoResponse {
    Html(WEB_DEV_HTML)
}

async fn vendor_xterm_js() -> impl IntoResponse {
    (
        [
            (axum::http::header::CONTENT_TYPE, "application/javascript; charset=utf-8"),
            (axum::http::header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        VENDOR_XTERM_JS,
    )
}

async fn vendor_xterm_css() -> impl IntoResponse {
    (
        [
            (axum::http::header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (axum::http::header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        VENDOR_XTERM_CSS,
    )
}

async fn vendor_fit_js() -> impl IntoResponse {
    (
        [
            (axum::http::header::CONTENT_TYPE, "application/javascript; charset=utf-8"),
            (axum::http::header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        VENDOR_FIT_JS,
    )
}

async fn health_handler(State(st): State<DaemonState>) -> impl IntoResponse {
    Json(serde_json::json!({
        "ok": true,
        "version": APP_VERSION,
        "host": st.host_info(),
    }))
}

async fn host_handler(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> impl IntoResponse {
    if !st.authorized(&headers, q.token.as_deref()) {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({"ok": false, "error": "unauthorized"})));
    }
    (StatusCode::OK, Json(serde_json::json!({"ok": true, "host": st.host_info()})))
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> impl IntoResponse {
    if !st.authorized(&headers, q.token.as_deref()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let ws = ws.max_message_size(MAX_WS_MSG_BYTES);
    if q.proto == Some(3) {
        return ws.on_upgrade(move |socket| handle_workbench_ws(st, socket));
    }
    ws.on_upgrade(move |socket| handle_direct_ws(st, socket))
}

async fn handle_direct_ws(st: DaemonState, socket: WebSocket) {
    let (mut sink, mut stream) = socket.split();
    let (in_tx, in_rx) = mpsc::unbounded_channel::<WsEnvelope>();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<WsEnvelope>();

    let mut writer = tokio::spawn(async move {
        while let Some(env) = out_rx.recv().await {
            let msg = match env {
                WsEnvelope::Text(s) => Message::Text(s),
                WsEnvelope::Binary(b) => Message::Binary(b.to_vec()),
            };
            if sink.send(msg).await.is_err() {
                break;
            }
        }
    });

    let session_task = tokio::spawn(async move {
        run_client_session(st, in_rx, out_tx).await;
    });

    loop {
        tokio::select! {
            _ = &mut writer => break,
            next = stream.next() => {
                match next {
                    Some(Ok(Message::Text(txt))) => {
                        if in_tx.send(WsEnvelope::Text(txt)).is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Binary(bin))) => {
                        if in_tx.send(WsEnvelope::Binary(Bytes::from(bin))).is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }

    drop(in_tx);
    let _ = session_task.await;
    writer.abort();
}

async fn list_blocks_handler(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> impl IntoResponse {
    if !st.authorized(&headers, q.token.as_deref()) {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({"ok": false, "error": "unauthorized"})));
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "host": st.host_info(),
            "blocks": st.pty.list_blocks(),
        })),
    )
}

#[derive(Deserialize)]
struct CreateBlockBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    command: Option<Vec<String>>,
    #[serde(default)]
    size: Option<PaneSize>,
}

async fn create_block_handler(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<CreateBlockBody>,
) -> impl IntoResponse {
    if !st.authorized(&headers, q.token.as_deref()) {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({"ok": false, "error": "unauthorized"})));
    }
    match st
        .pty
        .create_block(CreateBlockOpts {
            name: body.name,
            session_id: None,
            cwd: body.cwd,
            command: body.command,
            size: body.size,
            env: Vec::new(),
            ephemeral: false,
        })
        .await
    {
        Ok(block) => {
            st.notify_roster();
            (StatusCode::CREATED, Json(serde_json::json!({"ok": true, "block": block})))
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"ok": false, "error": e.to_string()}))),
    }
}

#[derive(Deserialize)]
struct CaptureQuery {
    #[serde(default = "default_capture_lines")]
    lines: usize,
    #[serde(default)]
    ansi: bool,
    #[serde(default)]
    screen: bool,
    #[serde(default)]
    token: Option<String>,
}

fn default_capture_lines() -> usize {
    200
}

async fn capture_block_handler(
    State(st): State<DaemonState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(q): Query<CaptureQuery>,
) -> impl IntoResponse {
    if !st.authorized(&headers, q.token.as_deref()) {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({"ok": false, "error": "unauthorized"})));
    }
    let resolved = st.pty.resolve_block_id(&id).unwrap_or(id);
    let lines = q.lines.clamp(1, 10_000);
    match st.pty.capture(&resolved, lines, q.ansi, q.screen) {
        Ok(text) => (StatusCode::OK, Json(serde_json::json!({"ok": true, "block_id": resolved, "text": text}))),
        Err(e) => (StatusCode::NOT_FOUND, Json(serde_json::json!({"ok": false, "error": e.to_string()}))),
    }
}

#[derive(Deserialize)]
struct InputBody {
    text: String,
    #[serde(default)]
    enter: bool,
}

async fn input_block_handler(
    State(st): State<DaemonState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<InputBody>,
) -> impl IntoResponse {
    if !st.authorized(&headers, q.token.as_deref()) {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({"ok": false, "error": "unauthorized"})));
    }
    let resolved = st.pty.resolve_block_id(&id).unwrap_or(id);
    let mut bytes = body.text.into_bytes();
    if body.enter {
        bytes.push(b'\r');
    }
    match st.pty.write_input(&resolved, Bytes::from(bytes)) {
        Ok(()) => (StatusCode::OK, Json(serde_json::json!({"ok": true}))),
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({"ok": false, "error": e.to_string()}))),
    }
}

#[derive(Deserialize)]
struct ResizeBody {
    cols: u16,
    rows: u16,
    #[serde(default)]
    pixel_w: u16,
    #[serde(default)]
    pixel_h: u16,
}

async fn resize_block_handler(
    State(st): State<DaemonState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<ResizeBody>,
) -> impl IntoResponse {
    if !st.authorized(&headers, q.token.as_deref()) {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({"ok": false, "error": "unauthorized"})));
    }
    let resolved = st.pty.resolve_block_id(&id).unwrap_or(id);
    let sz = PaneSize::clamped(body.cols, body.rows, body.pixel_w, body.pixel_h);
    match st.pty.own_block(&resolved, "http", ResizeLeaseAction::Take, Some(sz)) {
        Ok(applied) => (StatusCode::OK, Json(serde_json::json!({"ok": true, "size": applied}))),
        Err(e) => (StatusCode::NOT_FOUND, Json(serde_json::json!({"ok": false, "error": e.to_string()}))),
    }
}

async fn wake_block_handler(
    State(st): State<DaemonState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> impl IntoResponse {
    if !st.authorized(&headers, q.token.as_deref()) {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({"ok": false, "error": "unauthorized"})));
    }
    let resolved = st.pty.resolve_block_id(&id).unwrap_or(id);
    match st.pty.wake_block(&resolved).await {
        Ok(block) => {
            st.notify_roster();
            (StatusCode::OK, Json(serde_json::json!({"ok": true, "block": block})))
        }
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({"ok": false, "error": e.to_string()}))),
    }
}

async fn kill_block_handler(
    State(st): State<DaemonState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> impl IntoResponse {
    if !st.authorized(&headers, q.token.as_deref()) {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({"ok": false, "error": "unauthorized"})));
    }
    let resolved = st.pty.resolve_block_id(&id).unwrap_or(id);
    match st.pty.kill_block(&resolved) {
        Ok(()) => {
            st.notify_roster();
            (StatusCode::OK, Json(serde_json::json!({"ok": true})))
        }
        Err(e) => (StatusCode::NOT_FOUND, Json(serde_json::json!({"ok": false, "error": e.to_string()}))),
    }
}
