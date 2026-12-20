//! Workbench state, shares, BrowserView reverse proxy, undo-close, activity, telemetry, and audio
//! REST endpoints (`/api/v2/{layout,undo-close,activity,telemetry,audio,shares,share/*,wview*}`, `/s/:token`).

use axum::extract::{Extension, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine as _;
use kore_pty::CreateBlockOpts;
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::api::cluster::block_to_session_json;
use crate::api::{check_auth, remote_peer_for, TokenQ};
use crate::server::{DaemonState, IsLocalUds, EMBEDDED_WORKBENCH_HTML};
use crate::share_store::unix_now;
use crate::state_store::UndoCloseRecord;
use crate::ws::BroadcastEvent;

pub fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/api/v2/layout", get(api_layout_get).post(api_layout_save))
        .route("/api/v2/undo-close", get(api_undo_list).post(api_undo_post))
        .route("/api/v2/activity", get(api_activity_list).post(api_activity_post))
        .route("/api/v2/telemetry", get(api_telemetry_get).post(api_telemetry_post))
        .route("/api/v2/audio", get(api_audio_get).post(api_audio_set))
        .route("/api/v2/shares", get(api_shares_list).post(api_shares_create))
        .route("/api/v2/shares/revoke", post(api_shares_revoke))
        .route("/s/:token", get(share_page_handler))
        .route("/api/v2/share/:token", get(api_share_info))
        .route("/api/v2/share/:token/read", get(api_share_read))
        .route("/api/v2/share/:token/export", get(api_share_export))
        .route("/api/v2/wview-ticket", get(api_wview_ticket))
        .route("/api/v2/wview/:ticket/:b64", any(api_wview_proxy_root))
        .route("/api/v2/wview/:ticket/:b64/*rest", any(api_wview_proxy_path))
}

#[derive(Deserialize)]
struct LayoutQ {
    #[serde(default = "default_profile")]
    profile: String,
    #[serde(default)]
    token: Option<String>,
}
fn default_profile() -> String {
    "default".into()
}

async fn api_layout_get(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<LayoutQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let (revision, payload) = st.store.get_layout(&q.profile);
    (StatusCode::OK, Json(json!({ "ok": true, "revision": revision, "payload": payload })))
}

async fn api_layout_save(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let profile = body["profile"].as_str().unwrap_or("default");
    let payload = body["payload"].clone();
    let revision = st.store.save_layout(profile, payload.clone());
    let _ = st.broadcast_tx.send(BroadcastEvent::LayoutSync(json!({
        "t": "layout_sync",
        "profile": profile,
        "revision": revision,
        "payload": payload,
    })));
    (StatusCode::OK, Json(json!({ "ok": true, "revision": revision })))
}

async fn api_undo_list(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let items = st.store.list_undo_close();
    (StatusCode::OK, Json(json!({ "ok": true, "entries": items, "items": items })))
}

async fn api_undo_post(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    if let Some(peer) = remote_peer_for(&st, body["node_ip"].as_str()) {
        let resp = st.cluster.proxy_post(&peer, "/api/v2/undo-close", &body).await;
        st.notify_roster();
        return resp;
    }
    match body["action"].as_str().unwrap_or("") {
        "close" => {
            let name = body["name"].as_str().unwrap_or("");
            let secs = body["undoable_for_secs"].as_u64().unwrap_or(60).clamp(5, 600);
            let now = unix_now();
            let blk = st.pty.get_block(name);
            let rec = UndoCloseRecord {
                undo_id: format!("undo_{}", &Uuid::new_v4().simple().to_string()[..10]),
                node_ip: st.self_ip.clone(),
                name: blk.as_ref().map(|b| b.name.clone()).unwrap_or_else(|| name.to_string()),
                entity_id: blk.as_ref().map(|b| b.id.clone()).unwrap_or_default(),
                label: blk.as_ref().map(|b| b.title.clone()).unwrap_or_default(),
                provider: blk
                    .as_ref()
                    .and_then(|b| b.agent.as_ref().map(|a| a.provider.clone()))
                    .unwrap_or_else(|| "shell".into()),
                cwd: blk.as_ref().map(|b| b.cwd.clone()).unwrap_or_default(),
                closed_at: now,
                expires_at: now + secs,
                undoable_for_secs: secs,
            };
            if let Some(b) = blk {
                let _ = st.pty.kill_block(&b.id);
                st.layout_remove_leaf(&b.id);
                st.notify_roster();
            }
            st.store.push_undo_close(rec.clone());
            let _ = st.broadcast_tx.send(BroadcastEvent::UndoClose(json!({
                "t": "undo_close",
                "items": st.store.list_undo_close(),
            })));
            (StatusCode::OK, Json(json!({ "ok": true, "entry": rec })))
        }
        "restore" => {
            let undo_id = body["undo_id"].as_str().unwrap_or("");
            let Some(rec) = st.store.take_undo_close(undo_id) else {
                return (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": "undo entry expired or not found" })));
            };
            let (block_id, session_id) = st.mint_local_block_ids();
            match st
                .pty
                .create_block(CreateBlockOpts {
                    block_id,
                    home_node_id: Some(st.identity.node_id.0.clone()),
                    name: Some(rec.name.clone()),
                    session_id,
                    cwd: if rec.cwd.is_empty() { None } else { Some(rec.cwd) },
                    command: None,
                    size: None,
                    env: Vec::new(),
                    ephemeral: false,
                    ..Default::default()
                })
                .await
            {
                Ok(blk) => {
                    if let Err(e) = st.model_register_local_block_async(blk.clone()).await {
                        let _ = st.pty.kill_block(&blk.id);
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({ "ok": false, "error": format!("persist object_model: {e}") })),
                        );
                    }
                    st.layout_ensure_leaf(&blk.id);
                    st.notify_roster();
                    let _ = st.broadcast_tx.send(BroadcastEvent::UndoClose(json!({
                        "t": "undo_close",
                        "items": st.store.list_undo_close(),
                    })));
                    (StatusCode::OK, Json(json!({ "ok": true, "session": block_to_session_json(&st, &blk), "block": blk })))
                }
                Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e.to_string() }))),
            }
        }
        other => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": format!("unknown action: {other}") }))),
    }
}

async fn api_activity_list(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    (StatusCode::OK, Json(json!({ "ok": true, "records": st.store.list_activities() })))
}

async fn api_activity_post(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let action = body["action"].as_str().unwrap_or("");
    let sk = body["session_key"].as_str().unwrap_or("");
    let unread = body["unread"].as_bool();
    st.store.mutate_activity(action, sk, unread);

    if let Some(ev_state) = body["state"].as_str().filter(|s| matches!(*s, "waiting" | "done" | "error")) {
        let notify = st.notify.clone();
        let ev_s = ev_state.to_string();
        let sk_s = sk.to_string();
        let ttl = body["title"].as_str().unwrap_or(sk).to_string();
        let msg = body["msg"].as_str().unwrap_or(ev_state).to_string();
        tokio::spawn(async move {
            let _ = notify.on_activity_event(&ev_s, &sk_s, &ttl, &msg).await;
        });
    }

    let _ = st.broadcast_tx.send(BroadcastEvent::Activity(json!({
        "t": "activity",
        "records": st.store.list_activities(),
    })));
    (StatusCode::OK, Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct TelemetryQ {
    #[serde(default = "default_tel_limit")]
    limit: usize,
    #[serde(default)]
    token: Option<String>,
}
fn default_tel_limit() -> usize {
    100
}

async fn api_telemetry_get(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TelemetryQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let events = st.store.tail_telemetry(q.limit);
    (StatusCode::OK, Json(json!({ "ok": true, "count": events.len(), "events": events })))
}

async fn api_telemetry_post(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let events = body["events"].as_array().cloned().unwrap_or_else(|| vec![body]);
    let saved = st.store.append_telemetry(&events);
    (StatusCode::OK, Json(json!({ "ok": true, "saved": saved })))
}

async fn api_audio_get(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let (enabled, codec) = st.store.audio_state();
    (StatusCode::OK, Json(json!({ "ok": true, "enabled": enabled, "codec": codec })))
}

async fn api_audio_set(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let (enabled, codec) = st.store.set_audio_state(
        body["enabled"].as_bool().unwrap_or(false),
        body["codec"].as_str().map(String::from),
    );
    (StatusCode::OK, Json(json!({ "ok": true, "enabled": enabled, "codec": codec })))
}

#[derive(Deserialize)]
struct SharesQ {
    #[serde(default)]
    node_ip: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    token: Option<String>,
}

async fn api_shares_list(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<SharesQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    (StatusCode::OK, Json(json!({ "ok": true, "shares": st.store.shares.list_shares(&q.node_ip, &q.name) })))
}

async fn api_shares_create(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let raw_name = body["name"].as_str().unwrap_or("").trim();
    let raw_bid = body["block_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| (!raw_name.is_empty()).then(|| st.pty.resolve_block_id(raw_name)).flatten());
    let ttl_s = body["ttl_s"].as_u64().unwrap_or(3600);
    let label = body["label"].as_str().unwrap_or("").to_string();

    let snap = st.model_store.snapshot();
    let model_blk = raw_bid
        .as_deref()
        .and_then(|bid| snap.blocks.iter().find(|b| b.block_id.as_str() == bid))
        .or_else(|| snap.blocks.iter().find(|b| b.block_id.as_str() == raw_name));

    let (rec, tok) = if let Some(blk) = model_blk {
        st.store.shares.create_scoped_share(
            blk.session_id.0.clone(),
            blk.block_id.0.clone(),
            ttl_s,
            label,
        )
    } else if let (Some(sid), Some(bid)) = (
        body["session_id"].as_str().map(str::trim).filter(|s| !s.is_empty()),
        body["block_id"].as_str().map(str::trim).filter(|s| !s.is_empty()),
    ) {
        st.store
            .shares
            .create_scoped_share(sid.to_string(), bid.to_string(), ttl_s, label)
    } else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "ok": false,
                "code": "not_found",
                "error": "share target block not found in object model"
            })),
        );
    };
    let mut v = rec.to_public_json();
    if let Some(obj) = v.as_object_mut() {
        obj.insert("token".into(), json!(tok));
    }
    (StatusCode::OK, Json(json!({ "ok": true, "share": v })))
}

async fn api_shares_revoke(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let ok = st.store.shares.revoke_share(body["id"].as_str().unwrap_or(""));
    (StatusCode::OK, Json(json!({ "ok": ok })))
}

async fn share_page_handler(
    State(st): State<DaemonState>,
    AxumPath(token): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    let Some(share) = st.store.shares.verify_share_token(&token) else {
        return (StatusCode::NOT_FOUND, "Share link expired or invalid").into_response();
    };
    let accept = headers
        .get(axum::http::header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if accept.contains("text/html") {
        Html(EMBEDDED_WORKBENCH_HTML).into_response()
    } else {
        let text = st
            .pty
            .resolve_block_id(&share.name)
            .and_then(|bid| st.pty.capture(&bid, 400, false, false).ok())
            .unwrap_or_default();
        (
            [(axum::http::header::CONTENT_TYPE, "text/markdown; charset=utf-8")],
            format!("# {}\n\n```text\n{text}\n```\n", share.name),
        )
            .into_response()
    }
}

async fn api_share_info(
    State(st): State<DaemonState>,
    AxumPath(token): AxumPath<String>,
) -> impl IntoResponse {
    let Some(share) = st.store.shares.verify_share_token(&token) else {
        return (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": "invalid or expired share token" })));
    };
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "share": share.to_public_json(),
            "session": st.pty.get_block(&share.name).map(|b| block_to_session_json(&st, &b)),
        })),
    )
}

async fn api_share_read(
    State(st): State<DaemonState>,
    AxumPath(token): AxumPath<String>,
) -> impl IntoResponse {
    let Some(share) = st.store.shares.verify_share_token(&token) else {
        return (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": "invalid or expired share token" })));
    };
    let text = st
        .pty
        .resolve_block_id(&share.name)
        .and_then(|bid| st.pty.capture(&bid, 400, true, false).ok())
        .unwrap_or_default();
    (StatusCode::OK, Json(json!({ "ok": true, "text": text, "output": text })))
}

async fn api_share_export(
    State(st): State<DaemonState>,
    AxumPath(token): AxumPath<String>,
) -> Response {
    let Some(share) = st.store.shares.verify_share_token(&token) else {
        return (StatusCode::NOT_FOUND, "invalid or expired share token").into_response();
    };
    let text = st
        .pty
        .resolve_block_id(&share.name)
        .and_then(|bid| st.pty.capture(&bid, 1000, false, false).ok())
        .unwrap_or_default();
    (
        [(axum::http::header::CONTENT_TYPE, "text/markdown; charset=utf-8")],
        format!("# {}\n\n```text\n{text}\n```\n", share.name),
    )
        .into_response()
}

async fn api_wview_ticket(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let (ticket, exp) = st.store.shares.mint_wview_ticket();
    (StatusCode::OK, Json(json!({ "ok": true, "ticket": ticket, "exp": exp })))
}

async fn api_wview_proxy_root(
    State(st): State<DaemonState>,
    AxumPath((ticket, b64)): AxumPath<(String, String)>,
) -> Response {
    proxy_wview(&st, &ticket, &b64, "").await
}

async fn api_wview_proxy_path(
    State(st): State<DaemonState>,
    AxumPath((ticket, b64, rest)): AxumPath<(String, String, String)>,
) -> Response {
    proxy_wview(&st, &ticket, &b64, &rest).await
}

async fn proxy_wview(st: &DaemonState, ticket: &str, b64: &str, rest: &str) -> Response {
    if !st.store.shares.verify_wview_ticket(ticket) {
        return (StatusCode::UNAUTHORIZED, "Invalid or expired preview ticket").into_response();
    }
    let origin_bytes = URL_SAFE_NO_PAD
        .decode(b64)
        .or_else(|_| URL_SAFE.decode(b64))
        .unwrap_or_default();
    let origin = String::from_utf8_lossy(&origin_bytes).trim_end_matches('/').to_string();
    if !(origin.starts_with("http://") || origin.starts_with("https://")) {
        return (StatusCode::BAD_REQUEST, "Invalid preview origin").into_response();
    }
    let target = if rest.is_empty() {
        format!("{origin}/")
    } else {
        format!("{origin}/{}", rest.trim_start_matches('/'))
    };
    match st.cluster.http().get(&target).send().await {
        Ok(resp) => {
            let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let ct = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|h| h.to_str().ok())
                .unwrap_or("application/octet-stream")
                .to_string();
            let bytes = resp.bytes().await.unwrap_or_default();
            (status, [(axum::http::header::CONTENT_TYPE, ct)], bytes).into_response()
        }
        Err(e) => (StatusCode::BAD_GATEWAY, format!("Preview upstream error: {e}")).into_response(),
    }
}
