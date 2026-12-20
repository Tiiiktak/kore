//! Workbench activity, shares, and BrowserView reverse proxy
//! REST endpoints (`/api/v2/{activity,shares,share/*,wview*}`, `/s/:token`).

use axum::body::Bytes as AxumBytes;
use axum::extract::{Extension, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{any, delete, get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::cluster::block_to_session_json;
use crate::api::{check_auth, TokenQ};
use crate::server::{DaemonState, IsLocalUds, EMBEDDED_WORKBENCH_HTML};
use crate::ws::BroadcastEvent;

pub fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/api/v2/activity", get(api_activity_list).post(api_activity_post))
        .route(
            "/api/v2/shares",
            get(api_shares_list)
                .post(api_shares_create)
                .delete(api_shares_delete),
        )
        .route("/api/v2/shares/:id", delete(api_shares_delete_by_id))
        .route("/api/v2/shares/revoke", post(api_shares_revoke))
        .route("/s/:token", get(share_page_handler))
        .route("/api/v2/share/:token", get(api_share_info))
        .route("/api/v2/share/:token/read", get(api_share_read))
        .route("/api/v2/share/:token/export", get(api_share_export))
        .route("/api/v2/wview-ticket", get(api_wview_ticket))
        .route("/api/v2/wview/:ticket/:b64", any(api_wview_proxy_root))
        .route("/api/v2/wview/:ticket/:b64/*rest", any(api_wview_proxy_path))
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
struct SharesQ {
    #[serde(default)]
    node_ip: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    id: Option<String>,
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

    let req_node_ip = body["node_ip"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&st.self_ip)
        .to_string();

    let snap = st.model_store.snapshot();
    let model_blk = raw_bid
        .as_deref()
        .and_then(|bid| snap.blocks.iter().find(|b| b.block_id.as_str() == bid))
        .or_else(|| snap.blocks.iter().find(|b| b.block_id.as_str() == raw_name));

    let (rec, tok) = if let Some(blk) = model_blk {
        let display_name = if !raw_name.is_empty() {
            raw_name.to_string()
        } else {
            st.pty
                .get_block(blk.block_id.as_str())
                .map(|b| b.name)
                .unwrap_or_else(|| blk.block_id.0.clone())
        };
        st.store.shares.create_scoped_share_with_meta(
            req_node_ip,
            display_name,
            blk.session_id.0.clone(),
            blk.block_id.0.clone(),
            ttl_s,
            label,
        )
    } else if let (Some(sid), Some(bid)) = (
        body["session_id"].as_str().map(str::trim).filter(|s| !s.is_empty()),
        body["block_id"].as_str().map(str::trim).filter(|s| !s.is_empty()),
    ) {
        let display_name = if !raw_name.is_empty() {
            raw_name.to_string()
        } else {
            bid.to_string()
        };
        st.store.shares.create_scoped_share_with_meta(
            req_node_ip,
            display_name,
            sid.to_string(),
            bid.to_string(),
            ttl_s,
            label,
        )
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

async fn api_shares_delete(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<SharesQ>,
    body: AxumBytes,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let body_id = (!body.is_empty())
        .then(|| serde_json::from_slice::<Value>(&body).ok())
        .flatten()
        .and_then(|v| v["id"].as_str().map(String::from));
    let id = q
        .id
        .or(body_id)
        .unwrap_or_default()
        .trim()
        .to_string();
    if id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "code": "bad_request", "error": "missing share id" })),
        );
    }
    if st.store.shares.revoke_share(&id) {
        (StatusCode::OK, Json(json!({ "ok": true, "id": id })))
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "code": "not_found", "error": format!("share not found: {id}") })),
        )
    }
}

async fn api_shares_delete_by_id(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "code": "bad_request", "error": "missing share id" })),
        );
    }
    if st.store.shares.revoke_share(trimmed) {
        (StatusCode::OK, Json(json!({ "ok": true, "id": trimmed })))
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "code": "not_found", "error": format!("share not found: {trimmed}") })),
        )
    }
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
            .resolve_block_id(share.target_block_ref())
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
            "session": st.pty.get_block(share.target_block_ref()).map(|b| block_to_session_json(&st, &b)),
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
        .resolve_block_id(share.target_block_ref())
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
        .resolve_block_id(share.target_block_ref())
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
