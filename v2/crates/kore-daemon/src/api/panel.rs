//! Polymorphic panel telemetry & closed-loop verification endpoints
//! (`/api/v2/blocks/:id/telemetry`, `/api/v2/blocks/:id/verify`).
//!
//! Client panels (browser/file) push their live health state to
//! `POST /api/v2/blocks/:id/telemetry`; the daemon keeps a bounded in-memory
//! ring and merges it into `POST /api/v2/blocks/:id/verify`, which performs
//! the authoritative server-side probe so Agents get a real pass/fail
//! verdict even when no browser client is connected.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Bytes as AxumBytes;
use axum::extract::{Extension, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use kore_proto::model::BlockStatus;
use kore_proto::object_model::{
    BlockEntity, BlockId, HostId, LastExit, SessionId, TERMINAL_CREATOR, TERMINAL_SHELL_FLAVOR,
};
use serde_json::{json, Map, Value};

use crate::api::panel_driver;
use crate::api::{check_auth, resolve_remote_peer_owner, TokenQ};
use crate::server::{DaemonState, IsLocalUds};

pub const MAX_TELEMETRY_BYTES: usize = 64 * 1024;
const TELEMETRY_TTL: Duration = Duration::from_secs(3600);
const MAX_TELEMETRY_ENTRIES: usize = 512;

/// Bounded in-memory store of the latest client-reported panel telemetry,
/// keyed by canonical block id.
#[derive(Default, Clone)]
pub struct PanelTelemetryStore {
    entries: Arc<Mutex<HashMap<String, (Instant, Value)>>>,
}

impl PanelTelemetryStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn put(&self, block_id: &str, value: Value) {
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        g.retain(|_, (ts, _)| now.duration_since(*ts) <= TELEMETRY_TTL);
        if g.len() >= MAX_TELEMETRY_ENTRIES && !g.contains_key(block_id) {
            if let Some(oldest) = g
                .iter()
                .min_by_key(|(_, (ts, _))| *ts)
                .map(|(k, _)| k.clone())
            {
                g.remove(&oldest);
            }
        }
        g.insert(block_id.to_string(), (now, value));
    }

    pub fn get(&self, block_id: &str) -> Option<Value> {
        let g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        g.get(block_id).map(|(_, v)| v.clone())
    }

    pub fn remove(&self, block_id: &str) {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(block_id);
    }
}

pub fn routes() -> Router<DaemonState> {
    Router::new()
        .route(
            "/api/v2/blocks/:id/telemetry",
            get(api_get_telemetry).post(api_post_telemetry),
        )
        .route("/api/v2/blocks/:id/verify", post(api_verify_block))
}

/// Sanitize a client telemetry payload: allowlist scalar/array fields with
/// bounded sizes so a hostile client cannot bloat daemon memory.
fn sanitize_telemetry(raw: &Value) -> Result<Value, &'static str> {
    let Some(obj) = raw.as_object() else {
        return Err("telemetry body must be a JSON object");
    };
    let mut out = Map::new();
    let str_fields = ["load_state", "title", "final_url", "url", "path", "kind"];
    for f in str_fields {
        if let Some(v) = obj.get(f).and_then(Value::as_str) {
            out.insert(f.to_string(), json!(v.chars().take(2048).collect::<String>()));
        }
    }
    if let Some(v) = obj.get("http_status").and_then(Value::as_i64) {
        out.insert("http_status".to_string(), json!(v));
    }
    if let Some(v) = obj.get("loading_ms").and_then(Value::as_i64) {
        out.insert("loading_ms".to_string(), json!(v));
    }
    for f in ["console_errors", "page_errors", "failed_requests"] {
        if let Some(arr) = obj.get(f).and_then(Value::as_array) {
            let items: Vec<String> = arr
                .iter()
                .take(32)
                .filter_map(|x| x.as_str())
                .map(|s| s.chars().take(512).collect::<String>())
                .collect();
            out.insert(f.to_string(), json!(items));
        }
    }
    if let Some(v) = obj.get("dom_text_preview").and_then(Value::as_str) {
        out.insert(
            "dom_text_preview".to_string(),
            json!(v.chars().take(4096).collect::<String>()),
        );
    }
    if let Some(sel) = obj.get("selection") {
        if let Some(o) = sel.as_object() {
            let mut s = Map::new();
            for k in ["path", "start_line", "end_line", "text"] {
                if let Some(v) = o.get(k) {
                    if let Some(n) = v.as_i64() {
                        s.insert(k.to_string(), json!(n));
                    } else if let Some(t) = v.as_str() {
                        s.insert(k.to_string(), json!(t.chars().take(512).collect::<String>()));
                    }
                }
            }
            out.insert("selection".to_string(), Value::Object(s));
        }
    }
    Ok(Value::Object(out))
}

async fn api_get_telemetry(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> Response {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e.into_response();
    }
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), q.node_ip.as_deref()) {
        Ok(Some(peer)) => {
            let path = format!("/api/v2/blocks/{}/telemetry", crate::api::pct_q(&id));
            return st.cluster.proxy_get(&peer, &path).await.into_response();
        }
        Err(e) => return e.into_response(),
        Ok(None) => {}
    }
    let bid = match resolve_panel_block(&st, &id) {
        Some(b) => b,
        None => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "ok": false, "code": "not_found", "error": format!("block target {id:?} not found") })),
            )
                .into_response();
        }
    };
    let telemetry = st.panel_telemetry.get(&bid).unwrap_or(Value::Null);
    (StatusCode::OK, Json(json!({ "ok": true, "block_id": bid, "telemetry": telemetry }))).into_response()
}

async fn api_post_telemetry(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    body: AxumBytes,
) -> Response {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e.into_response();
    }
    if body.len() > MAX_TELEMETRY_BYTES {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "ok": false, "code": "too_large", "error": "telemetry body too large" })),
        )
            .into_response();
    }
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), q.node_ip.as_deref()) {
        Ok(Some(peer)) => {
            let path = format!(
                "/api/v2/blocks/{}/telemetry",
                crate::api::pct_q(&id)
            );
            let val: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            return st.cluster.proxy_post(&peer, &path, &val).await.into_response();
        }
        Err(e) => return e.into_response(),
        Ok(None) => {}
    }
    let bid = match resolve_panel_block(&st, &id) {
        Some(b) => b,
        None => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "ok": false, "code": "not_found", "error": format!("block target {id:?} not found") })),
            )
                .into_response();
        }
    };
    let raw: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "code": "bad_request", "error": "invalid JSON body" })),
            )
                .into_response();
        }
    };
    let clean = match sanitize_telemetry(&raw) {
        Ok(v) => v,
        Err(msg) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "code": "bad_request", "error": msg })),
            )
                .into_response();
        }
    };
    st.panel_telemetry.put(&bid, clean);
    (StatusCode::OK, Json(json!({ "ok": true, "block_id": bid }))).into_response()
}

/// Resolve a block id for panels: PTY blocks first, then virtual blocks in the
/// sealed object model (browser/file/custom panels spawn zero PTYs).
fn resolve_panel_block(st: &DaemonState, id: &str) -> Option<String> {
    if let Ok(bid) = st.pty.resolve_block_id_checked(id) {
        return Some(bid);
    }
    let q = id.trim();
    let q_lower = q.to_ascii_lowercase();
    let q_short = q_lower
        .strip_prefix("block:")
        .map(str::to_string)
        .unwrap_or_else(|| q_lower.clone());
    st.model_store.read_locked(|store| {
        store
            .blocks
            .iter()
            .find(|b| {
                let full = b.block_id.0.to_ascii_lowercase();
                full == q_lower || full.ends_with(&format!(":{q_short}")) || full == format!("block:{q_short}")
            })
            .map(|b| b.block_id.0.clone())
    })
}

/// Resolve the sealed object-model entity for `block_id` (the authoritative
/// flavor/`panel_config` source for panel verification). Legacy blocks that only
/// exist in the PTY manager are adapted as terminal blocks so verification still
/// probes daemon state.
fn resolve_block_entity(st: &DaemonState, block_id: &str) -> Option<BlockEntity> {
    let found = st.model_store.read_locked(|store| {
        store
            .blocks
            .iter()
            .find(|b| b.block_id.0 == block_id)
            .cloned()
    });
    if found.is_some() {
        return found;
    }
    st.pty.get_block(block_id).map(|info| {
        let exited = !matches!(info.status, BlockStatus::Running);
        BlockEntity {
            block_id: BlockId::new(info.id),
            session_id: SessionId::new(info.session_id),
            label: info.name,
            creator_name: TERMINAL_CREATOR.to_string(),
            flavor: TERMINAL_SHELL_FLAVOR.to_string(),
            host_id: HostId(info.host_id),
            node_id: None,
            legacy_node_ip: None,
            options: None,
            panel_config: None,
            created_at_ms: 0,
            last_exit: exited.then_some(LastExit {
                exit_code: -1,
                error: None,
            }),
        }
    })
}

async fn api_verify_block(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> Response {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e.into_response();
    }
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), q.node_ip.as_deref()) {
        Ok(Some(peer)) => {
            let path = format!("/api/v2/blocks/{}/verify", crate::api::pct_q(&id));
            return st.cluster.proxy_post(&peer, &path, &json!({})).await.into_response();
        }
        Err(e) => return e.into_response(),
        Ok(None) => {}
    }
    let bid = match resolve_panel_block(&st, &id) {
        Some(b) => b,
        None => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "ok": false, "code": "not_found", "error": format!("block target {id:?} not found") })),
            )
                .into_response();
        }
    };
    let report = match resolve_block_entity(&st, &bid) {
        Some(block) => {
            let live_status = st.pty.get_block(&bid).map(|info| info.status);
            let telemetry = st.panel_telemetry.get(&bid);
            panel_driver::verify_with_status(&block, live_status, telemetry.as_ref()).await
        }
        None => panel_driver::unknown_block_report(),
    };
    let verified = report.verified;
    let hint = report.hint_value();
    let report_json = report.to_json_value();
    let mut body = json!({ "ok": true, "block_id": bid, "verified": verified, "verify": report_json });
    if !verified {
        body["hint"] = hint;
    }
    (StatusCode::OK, Json(body)).into_response()
}
