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
use serde_json::{json, Map, Value};

use crate::api::{check_auth, resolve_remote_peer_owner, TokenQ};
use crate::api::state::{is_blocked_wview_ip, validate_wview_target_url};
use crate::server::{DaemonState, IsLocalUds};

pub const MAX_TELEMETRY_BYTES: usize = 64 * 1024;
const TELEMETRY_TTL: Duration = Duration::from_secs(3600);
const MAX_TELEMETRY_ENTRIES: usize = 512;
const VERIFY_MAX_BODY_BYTES: usize = 512 * 1024;
const VERIFY_TIMEOUT: Duration = Duration::from_secs(10);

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

/// Read a block's persisted `panel_config` from the sealed object model.
fn block_panel_config(st: &DaemonState, block_id: &str) -> Option<Value> {
    st.model_store.read_locked(|store| {
        store
            .blocks
            .iter()
            .find(|b| b.block_id.0 == block_id)
            .and_then(|b| b.panel_config.clone())
    })
}

/// Authoritative server-side probe for one panel. Returns a diagnostics object
/// with `verified: true|false` plus machine-readable failure details.
async fn probe_panel(st: &DaemonState, block_id: &str) -> Value {
    let info = st.pty.get_block(block_id);
    let panel_config = block_panel_config(st, block_id);
    let telemetry = st.panel_telemetry.get(block_id);
    let flavor = panel_config
        .as_ref()
        .and_then(|c| c.get("flavor"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    // Determine panel kind from panel_config keys (browser has `url`, file has `path`).
    let url = panel_config
        .as_ref()
        .and_then(|c| c.get("url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let path = panel_config
        .as_ref()
        .and_then(|c| c.get("path"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(url) = url {
        return probe_browser(url, telemetry).await;
    }
    if let Some(path) = path {
        return probe_file(path);
    }
    // Terminal or custom panel: healthy if the block exists and is running.
    match info {
        Some(b) => {
            let running = matches!(b.status, kore_proto::model::BlockStatus::Running);
            json!({
                "verified": running,
                "source": "daemon-state",
                "flavor": flavor,
                "panel_kind": "terminal",
                "diagnostics": { "status": format!("{:?}", b.status).to_lowercase() },
                "hint": if running { Value::Null } else { json!("terminal block is not running; wake or reopen it") },
            })
        }
        None => json!({
            "verified": false,
            "source": "daemon-state",
            "panel_kind": "unknown",
            "diagnostics": { "error": "block not found" },
            "hint": "verify the block target id",
        }),
    }
}

fn probe_file(path: &str) -> Value {
    let expanded = if let Some(rest) = path.strip_prefix("~/") {
        match std::env::var("HOME") {
            Ok(h) => format!("{}/{}", h.trim_end_matches('/'), rest),
            Err(_) => path.to_string(),
        }
    } else {
        path.to_string()
    };
    match std::fs::metadata(&expanded) {
        Ok(meta) => {
            let is_dir = meta.is_dir();
            let non_empty = if is_dir {
                std::fs::read_dir(&expanded)
                    .map(|mut it| it.next().is_some())
                    .unwrap_or(false)
            } else {
                meta.len() > 0
            };
            let verified = is_dir || meta.len() > 0;
            json!({
                "verified": verified,
                "source": "server-probe",
                "panel_kind": "file",
                "diagnostics": {
                    "path": expanded,
                    "exists": true,
                    "is_dir": is_dir,
                    "size_bytes": meta.len(),
                    "non_empty": non_empty,
                },
                "hint": if verified { Value::Null } else { json!("file is empty; nothing to preview") },
            })
        }
        Err(e) => json!({
            "verified": false,
            "source": "server-probe",
            "panel_kind": "file",
            "diagnostics": { "path": expanded, "exists": false, "error": e.to_string() },
            "hint": "check that the path exists on this node",
        }),
    }
}

async fn probe_browser(url: &str, telemetry: Option<Value>) -> Value {
    let parsed = match validate_wview_target_url(url) {
        Ok(u) => u,
        Err(msg) => {
            return json!({
                "verified": false,
                "source": "server-probe",
                "panel_kind": "browser",
                "diagnostics": { "url": url, "error": msg },
                "hint": "use an http(s) URL without embedded credentials",
            });
        }
    };
    let host_str = parsed
        .host_str()
        .unwrap_or("")
        .trim_matches(|c| c == '[' || c == ']')
        .to_string();
    let port = parsed.port_or_known_default().unwrap_or(80);
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::limited(5))
        .timeout(VERIFY_TIMEOUT);
    if host_str.parse::<std::net::IpAddr>().is_err() {
        match tokio::net::lookup_host((host_str.as_str(), port)).await {
            Ok(iter) => {
                let addrs: Vec<std::net::SocketAddr> = iter.collect();
                if addrs.is_empty() {
                    return json!({
                        "verified": false,
                        "source": "server-probe",
                        "panel_kind": "browser",
                        "diagnostics": { "url": url, "error": "DNS resolved to no addresses" },
                        "hint": "verify the hostname resolves on this node",
                    });
                }
                if addrs.iter().any(|sa| is_blocked_wview_ip(sa.ip())) {
                    return json!({
                        "verified": false,
                        "source": "server-probe",
                        "panel_kind": "browser",
                        "diagnostics": { "url": url, "error": "resolved to a blocked IP" },
                        "hint": "metadata/link-local targets are not allowed",
                    });
                }
                builder = builder.resolve_to_addrs(&host_str, &addrs);
            }
            Err(e) => {
                return json!({
                    "verified": false,
                    "source": "server-probe",
                    "panel_kind": "browser",
                    "diagnostics": { "url": url, "error": format!("DNS resolution failed: {e}") },
                    "hint": "verify the hostname resolves on this node",
                });
            }
        }
    }
    let client = match builder.build() {
        Ok(c) => c,
        Err(e) => {
            return json!({
                "verified": false,
                "source": "server-probe",
                "panel_kind": "browser",
                "diagnostics": { "url": url, "error": e.to_string() },
                "hint": "internal probe client error",
            });
        }
    };
    let resp = match client.get(parsed).send().await {
        Ok(r) => r,
        Err(e) => {
            return json!({
                "verified": false,
                "source": "server-probe",
                "panel_kind": "browser",
                "diagnostics": { "url": url, "error": e.to_string() },
                "hint": "check that the upstream service is running and reachable",
            });
        }
    };
    let status = resp.status();
    let final_url = resp.url().to_string();
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let mut body = Vec::new();
    if let Ok(chunk) = resp.bytes().await {
        let take = chunk.len().min(VERIFY_MAX_BODY_BYTES);
        body.extend_from_slice(&chunk[..take]);
    }
    let body_non_empty = body.iter().any(|b| !b.is_ascii_whitespace());
    let looks_html = content_type.to_ascii_lowercase().contains("html");
    let http_ok = status.is_success();
    let body_ok = if looks_html {
        // An HTML document with an empty <body> is a blank page: fail verify.
        let s = String::from_utf8_lossy(&body);
        let lower = s.to_ascii_lowercase();
        if lower.contains("<body") {
            body_non_empty
                && !lower.contains("<body></body>")
                && !lower.contains("<body>\n</body>")
        } else {
            body_non_empty
        }
    } else {
        body_non_empty
    };
    // Merge client-reported fatal signals when a browser client is connected.
    let (client_console_errors, client_page_errors, client_failed) = telemetry
        .as_ref()
        .and_then(|t| t.as_object())
        .map(|o| {
            (
                o.get("console_errors").and_then(Value::as_array).cloned().unwrap_or_default(),
                o.get("page_errors").and_then(Value::as_array).cloned().unwrap_or_default(),
                o.get("failed_requests").and_then(Value::as_array).cloned().unwrap_or_default(),
            )
        })
        .unwrap_or_default();
    let client_has_errors =
        !client_page_errors.is_empty() || !client_console_errors.is_empty() || !client_failed.is_empty();
    let verified = http_ok && body_ok && !client_has_errors;
    let mut diag = Map::new();
    diag.insert("url".into(), json!(url));
    diag.insert("final_url".into(), json!(final_url));
    diag.insert("http_status".into(), json!(status.as_u16()));
    diag.insert("content_type".into(), json!(content_type));
    diag.insert("body_bytes".into(), json!(body.len()));
    diag.insert("body_non_empty".into(), json!(body_non_empty));
    if let Some(t) = telemetry {
        diag.insert("client_telemetry".into(), t);
    }
    let hint = if !http_ok {
        json!("upstream returned a non-2xx HTTP status; check the server route")
    } else if !body_ok {
        json!("page responded but rendered no content (blank DOM); check the app's static assets and JS")
    } else if !client_console_errors.is_empty() || !client_page_errors.is_empty() || !client_failed.is_empty() {
        json!("browser client reported console/page/request errors; open the panel to inspect")
    } else {
        Value::Null
    };
    json!({
        "verified": verified,
        "source": "server-probe",
        "panel_kind": "browser",
        "diagnostics": Value::Object(diag),
        "hint": hint,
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
    let report = probe_panel(&st, &bid).await;
    let verified = report.get("verified").and_then(Value::as_bool).unwrap_or(false);
    let mut body = json!({ "ok": true, "block_id": bid, "verified": verified, "verify": report });
    if !verified {
        body["hint"] = report.get("hint").cloned().unwrap_or(Value::Null);
    }
    (StatusCode::OK, Json(body)).into_response()
}
