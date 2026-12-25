//! Workbench activity, shares, and BrowserView reverse proxy
//! REST endpoints (`/api/v2/{activity,shares,share/*,wview*}`, `/s/:token`).

use axum::body::Bytes as AxumBytes;
use axum::extract::{Extension, Path as AxumPath, Query, RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{any, delete, get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Value};

const MAX_WVIEW_BODY_BYTES: usize = 16 * 1024 * 1024;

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
        .route("/api/v2/wview/:ticket/:b64/", any(api_wview_proxy_root))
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
        if !kore_proto::object_model::is_terminal_block(&blk.creator_name, &blk.flavor) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "code": "bad_request",
                    "error": "share links may only target terminal blocks"
                })),
            );
        }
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
    method: Method,
    headers: HeaderMap,
    RawQuery(raw_query): RawQuery,
    AxumPath((ticket, b64)): AxumPath<(String, String)>,
    body: AxumBytes,
) -> Response {
    proxy_wview(&st, method, &headers, &ticket, &b64, "", raw_query.as_deref(), body).await
}

async fn api_wview_proxy_path(
    State(st): State<DaemonState>,
    method: Method,
    headers: HeaderMap,
    RawQuery(raw_query): RawQuery,
    AxumPath((ticket, b64, rest)): AxumPath<(String, String, String)>,
    body: AxumBytes,
) -> Response {
    proxy_wview(&st, method, &headers, &ticket, &b64, &rest, raw_query.as_deref(), body).await
}

pub(crate) fn is_blocked_wview_ipv4(v4: std::net::Ipv4Addr) -> bool {
    let octets = v4.octets();
    // Block 0.0.0.0/8 ("this network"), 169.254.0.0/16 (link-local / AWS+GCP+Azure IMDS),
    // 100.64.0.0/10 (CGNAT / Alibaba Cloud IMDS 100.100.100.200), broadcast, multicast.
    octets[0] == 0
        || v4.is_link_local()
        || v4.is_broadcast()
        || v4.is_multicast()
        || (octets[0] == 100 && (octets[1] & 0xc0) == 64)
}

pub(crate) fn is_blocked_wview_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => is_blocked_wview_ipv4(v4),
        std::net::IpAddr::V6(v6) => {
            if v6.is_unspecified()
                || v6.is_multicast()
                // Link-local fe80::/10
                || (v6.segments()[0] & 0xffc0) == 0xfe80
                // Unique-Local Address fc00::/7 (includes AWS IPv6 IMDS fd00:ec2::254)
                || (v6.segments()[0] & 0xfe00) == 0xfc00
            {
                return true;
            }
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_blocked_wview_ipv4(v4);
            }
            false
        }
    }
}

pub(crate) fn validate_wview_target_url(raw: &str) -> Result<reqwest::Url, &'static str> {
    let url = reqwest::Url::parse(raw).map_err(|_| "Invalid preview URL")?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("Only http/https preview origins are permitted");
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Embedded credentials are forbidden in preview URLs");
    }
    let Some(raw_host) = url.host_str() else {
        return Err("Preview URL missing host");
    };
    let host_unbracketed = raw_host.trim_matches(|c| c == '[' || c == ']');
    if let Ok(ip) = host_unbracketed.parse::<std::net::IpAddr>() {
        if is_blocked_wview_ip(ip) {
            return Err("Preview target IP is blocked (metadata/link-local/CGNAT/ULA/unspecified)");
        }
    } else {
        let lower = host_unbracketed.trim_end_matches('.').to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "metadata.google.internal" | "metadata" | "instance-data"
        ) {
            return Err("Preview cloud metadata host is blocked");
        }
    }
    Ok(url)
}

fn is_safe_wview_segment(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'=')
}

fn rewrite_wview_location(loc: &str, upstream_origin: &str, prefix: &str) -> String {
    let trimmed = loc.trim();
    if trimmed.starts_with('/') && !trimmed.starts_with("//") && !trimmed.starts_with("/api/v2/wview/") {
        return format!("{prefix}{trimmed}");
    }
    let origin_norm = upstream_origin.trim_end_matches('/');
    if let Some(rest) = trimmed.strip_prefix(origin_norm) {
        if rest.is_empty() {
            return format!("{prefix}/");
        }
        if rest.starts_with('/') || rest.starts_with('?') || rest.starts_with('#') {
            return format!("{prefix}{rest}");
        }
    }
    trimmed.to_string()
}

/// Rewrite root-relative attribute URLs (`src="/..."`, `href="/..."`, `action="/..."`,
/// `poster="/..."`, `data-src="/..."`) in proxied HTML and inject `<base>` + an early
/// `fetch`/`XMLHttpRequest`/`EventSource` root-path shim so proxied apps load static
/// assets and relative API calls cleanly inside the opaque sandbox origin.
fn rewrite_wview_html(html: &str, prefix: &str) -> String {
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len() + 1024);
    let mut i = 0usize;
    let mut last = 0usize;
    let attrs: &[&[u8]] = &[b"src", b"href", b"action", b"poster", b"data-src"];

    while i < bytes.len() {
        // Check if position `i` starts a matching attribute name preceded by whitespace.
        let mut matched_len = 0usize;
        if i > 0 && bytes[i - 1].is_ascii_whitespace() {
            for attr in attrs {
                let alen = attr.len();
                if i + alen < bytes.len()
                    && bytes[i..i + alen].eq_ignore_ascii_case(attr)
                {
                    matched_len = alen;
                    break;
                }
            }
        }
        if matched_len > 0 {
            let mut j = i + matched_len;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'=' {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                    let val_start = j + 1;
                    if val_start < bytes.len()
                        && bytes[val_start] == b'/'
                        && bytes.get(val_start + 1) != Some(&b'/')
                        && !html[val_start..].starts_with("/api/v2/wview/")
                    {
                        out.push_str(&html[last..val_start]);
                        out.push_str(prefix);
                        last = val_start;
                        i = val_start + 1;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    out.push_str(&html[last..]);

    let lower = out.to_ascii_lowercase();
    let has_base = lower.contains("<base ") || lower.contains("<base>");
    let base_tag = if has_base {
        String::new()
    } else {
        format!(r#"<base href="{prefix}/">"#)
    };
    let shim = format!(
        r#"{base_tag}<script data-kore-wview-shim="1">(function(){{var P="{prefix}";var O=(location.protocol==="http:"||location.protocol==="https:")&&location.host?location.protocol+"//"+location.host:"";function R(u){{if(typeof u!=="string"||!u)return u;if(u[0]==="/"&&u[1]!=="/"&&u.indexOf("/api/v2/wview/")!==0)return P+u;if(O&&u.indexOf(O+"/")===0&&u.indexOf(O+"/api/v2/wview/")!==0)return O+P+u.slice(O.length);return u;}}var F=window.fetch;if(F){{window.fetch=function(i,o){{if(typeof i==="string")return F.call(this,R(i),o);if(i&&typeof URL!=="undefined"&&i instanceof URL)return F.call(this,R(i.href),o);if(i&&typeof Request!=="undefined"&&i instanceof Request){{var n=R(i.url);if(n!==i.url)return F.call(this,new Request(n,i),o);}}return F.call(this,i,o);}};}}var X=window.XMLHttpRequest&&XMLHttpRequest.prototype.open;if(X){{XMLHttpRequest.prototype.open=function(m,u){{var a=Array.prototype.slice.call(arguments);if(typeof u==="string")a[1]=R(u);else if(u&&typeof URL!=="undefined"&&u instanceof URL)a[1]=R(u.href);return X.apply(this,a);}};}}var E=window.EventSource;if(E){{window.EventSource=function(u,o){{return new E(R(typeof u==="string"?u:String(u)),o);}};window.EventSource.prototype=E.prototype;}}}})();</script>"#
    );

    if let Some(head_pos) = lower.find("<head") {
        if let Some(gt_rel) = out[head_pos..].find('>') {
            let insert_at = head_pos + gt_rel + 1;
            let mut with_shim = String::with_capacity(out.len() + shim.len());
            with_shim.push_str(&out[..insert_at]);
            with_shim.push_str(&shim);
            with_shim.push_str(&out[insert_at..]);
            return with_shim;
        }
    }
    if let Some(html_pos) = lower.find("<html") {
        if let Some(gt_rel) = out[html_pos..].find('>') {
            let insert_at = html_pos + gt_rel + 1;
            let mut with_shim = String::with_capacity(out.len() + shim.len());
            with_shim.push_str(&out[..insert_at]);
            with_shim.push_str(&shim);
            with_shim.push_str(&out[insert_at..]);
            return with_shim;
        }
    }
    format!("{shim}{out}")
}

/// Rewrite root-relative `url(/...)` references in proxied CSS stylesheets.
fn rewrite_wview_css(css: &str, prefix: &str) -> String {
    let bytes = css.as_bytes();
    let mut out = String::with_capacity(css.len() + 128);
    let mut i = 0usize;
    let mut last = 0usize;
    while i + 4 < bytes.len() {
        if bytes[i..i + 4].eq_ignore_ascii_case(b"url(") {
            let mut j = i + 4;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                j += 1;
            }
            if j < bytes.len()
                && bytes[j] == b'/'
                && bytes.get(j + 1) != Some(&b'/')
                && !css[j..].starts_with("/api/v2/wview/")
            {
                out.push_str(&css[last..j]);
                out.push_str(prefix);
                last = j;
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&css[last..]);
    out
}

fn attach_wview_cors_headers(hdrs: &mut HeaderMap) {
    hdrs.insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    hdrs.insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE, HEAD, OPTIONS"),
    );
    hdrs.insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("*"),
    );
}

#[allow(clippy::too_many_arguments)]
async fn proxy_wview(
    st: &DaemonState,
    method: Method,
    req_headers: &HeaderMap,
    ticket: &str,
    b64: &str,
    rest: &str,
    raw_query: Option<&str>,
    req_body: AxumBytes,
) -> Response {
    if !is_safe_wview_segment(ticket) || !is_safe_wview_segment(b64) {
        return (StatusCode::BAD_REQUEST, "Invalid preview route parameters").into_response();
    }
    if !st.store.shares.verify_wview_ticket(ticket) {
        return (StatusCode::UNAUTHORIZED, "Invalid or expired preview ticket").into_response();
    }
    // Answer CORS preflight for opaque-origin sandboxed `fetch`/`XHR` calls cleanly.
    if method == Method::OPTIONS {
        let mut res = StatusCode::NO_CONTENT.into_response();
        attach_wview_cors_headers(res.headers_mut());
        return res;
    }
    if req_body.len() > MAX_WVIEW_BODY_BYTES {
        return (StatusCode::PAYLOAD_TOO_LARGE, "Preview request body exceeds 16 MiB limit").into_response();
    }
    let origin_bytes = URL_SAFE_NO_PAD
        .decode(b64)
        .or_else(|_| URL_SAFE.decode(b64))
        .unwrap_or_default();
    let origin = String::from_utf8_lossy(&origin_bytes).trim_end_matches('/').to_string();
    let mut target = if rest.is_empty() {
        format!("{origin}/")
    } else {
        format!("{origin}/{}", rest.trim_start_matches('/'))
    };
    if let Some(q) = raw_query.filter(|s| !s.is_empty()) {
        target.push('?');
        target.push_str(q);
    }
    let parsed = match validate_wview_target_url(&target) {
        Ok(u) => u,
        Err(msg) => return (StatusCode::BAD_REQUEST, msg).into_response(),
    };
    // Resolve hostname once, verify every resolved IP against our SSRF blocklist, and pin the
    // vetted SocketAddrs on the reqwest client so DNS rebinding cannot bypass validation.
    let host_str = parsed.host_str().unwrap_or("").trim_matches(|c| c == '[' || c == ']').to_string();
    let port = parsed.port_or_known_default().unwrap_or(80);
    let mut client_builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(15));
    if host_str.parse::<std::net::IpAddr>().is_err() {
        let resolved_addrs: Vec<std::net::SocketAddr> = match tokio::net::lookup_host((host_str.as_str(), port)).await {
            Ok(iter) => iter.collect(),
            Err(e) => {
                return (StatusCode::BAD_GATEWAY, format!("Preview DNS resolution failed: {e}")).into_response();
            }
        };
        if resolved_addrs.is_empty() {
            return (StatusCode::BAD_GATEWAY, "Preview host resolved to no addresses").into_response();
        }
        if resolved_addrs.iter().any(|sa| is_blocked_wview_ip(sa.ip())) {
            return (
                StatusCode::BAD_REQUEST,
                "Preview hostname resolves to a blocked IP (metadata/link-local/CGNAT/ULA)",
            )
                .into_response();
        }
        client_builder = client_builder.resolve_to_addrs(&host_str, &resolved_addrs);
    }
    let client = match client_builder.build() {
        Ok(c) => c,
        Err(e) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, format!("Preview client error: {e}")).into_response();
        }
    };
    let req_method = match reqwest::Method::from_bytes(method.as_str().as_bytes()) {
        Ok(m) => m,
        Err(_) => return (StatusCode::METHOD_NOT_ALLOWED, "Unsupported preview HTTP method").into_response(),
    };
    let mut rb = client.request(req_method, parsed);
    for hdr_name in ["content-type", "accept", "range", "if-none-match", "if-modified-since"] {
        if let Some(val) = req_headers.get(hdr_name).and_then(|v| v.to_str().ok()) {
            rb = rb.header(hdr_name, val);
        }
    }
    if !req_body.is_empty() {
        rb = rb.body(req_body.to_vec());
    }
    let proxy_prefix = format!("/api/v2/wview/{ticket}/{b64}");
    match rb.send().await {
        Ok(mut resp) => {
            let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            if let Some(cl) = resp.content_length() {
                if cl > MAX_WVIEW_BODY_BYTES as u64 {
                    return (StatusCode::PAYLOAD_TOO_LARGE, "Preview response exceeds 16 MiB limit").into_response();
                }
            }
            let ct = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|h| h.to_str().ok())
                .unwrap_or("application/octet-stream")
                .to_string();
            let loc_hdr = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|h| h.to_str().ok())
                .map(|l| rewrite_wview_location(l, &origin, &proxy_prefix));
            let mut body = Vec::new();
            loop {
                match resp.chunk().await {
                    Ok(Some(c)) => {
                        if body.len().saturating_add(c.len()) > MAX_WVIEW_BODY_BYTES {
                            return (StatusCode::PAYLOAD_TOO_LARGE, "Preview response exceeds 16 MiB limit").into_response();
                        }
                        body.extend_from_slice(&c);
                    }
                    Ok(None) => break,
                    Err(e) => {
                        return (StatusCode::BAD_GATEWAY, format!("Preview stream error: {e}")).into_response();
                    }
                }
            }
            let ct_lc = ct.to_ascii_lowercase();
            let final_body = if ct_lc.starts_with("text/html") || ct_lc.starts_with("application/xhtml+xml") {
                match String::from_utf8(body) {
                    Ok(s) => rewrite_wview_html(&s, &proxy_prefix).into_bytes(),
                    Err(e) => e.into_bytes(),
                }
            } else if ct_lc.starts_with("text/css") {
                match String::from_utf8(body) {
                    Ok(s) => rewrite_wview_css(&s, &proxy_prefix).into_bytes(),
                    Err(e) => e.into_bytes(),
                }
            } else {
                body
            };
            let mut res = (status, final_body).into_response();
            let hdrs = res.headers_mut();
            if let Ok(v) = HeaderValue::from_str(&ct) {
                hdrs.insert(axum::http::header::CONTENT_TYPE, v);
            }
            if let Some(loc) = loc_hdr {
                if let Ok(v) = HeaderValue::from_str(&loc) {
                    hdrs.insert(axum::http::header::LOCATION, v);
                }
            }
            attach_wview_cors_headers(hdrs);
            // Isolate proxied content in an opaque sandbox origin (NO allow-same-origin)
            // so upstream scripts can NEVER access Workbench localStorage/tokens/API.
            hdrs.insert(
                axum::http::header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(
                    "sandbox allow-scripts allow-forms allow-popups allow-modals allow-downloads",
                ),
            );
            hdrs.insert(
                axum::http::header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            );
            hdrs.insert(
                axum::http::header::REFERRER_POLICY,
                HeaderValue::from_static("no-referrer"),
            );
            res
        }
        Err(e) => (StatusCode::BAD_GATEWAY, format!("Preview upstream error: {e}")).into_response(),
    }
}

#[cfg(test)]
mod wview_tests {
    use super::*;

    #[test]
    fn rewrites_html_root_relative_assets_and_injects_base_and_fetch_shim() {
        let html = r#"<!doctype html><html><head><title>App</title><link rel="stylesheet" href="/static/app.css"><script src="/static/compare.js"></script><script src="//cdn.example/x.js"></script></head><body><form action='/api/submit'></form></body></html>"#;
        let out = rewrite_wview_html(html, "/api/v2/wview/t1/b64");
        assert!(out.contains(r#"<base href="/api/v2/wview/t1/b64/">"#));
        assert!(out.contains(r#"href="/api/v2/wview/t1/b64/static/app.css""#));
        assert!(out.contains(r#"src="/api/v2/wview/t1/b64/static/compare.js""#));
        assert!(out.contains(r#"src="//cdn.example/x.js""#));
        assert!(out.contains(r#"action='/api/v2/wview/t1/b64/api/submit'"#));
        assert!(out.contains("data-kore-wview-shim"));
    }

    #[test]
    fn rewrites_css_urls_and_redirect_locations() {
        let css = r#"body{background:url(/img/bg.png);font:url('/fonts/a.woff2');ext:url(//cdn/x.png);}"#;
        let out = rewrite_wview_css(css, "/api/v2/wview/t1/b64");
        assert!(out.contains("url(/api/v2/wview/t1/b64/img/bg.png)"));
        assert!(out.contains("url('/api/v2/wview/t1/b64/fonts/a.woff2')"));
        assert!(out.contains("url(//cdn/x.png)"));

        assert_eq!(
            rewrite_wview_location("/docs", "http://127.0.0.1:8489", "/api/v2/wview/t1/b64"),
            "/api/v2/wview/t1/b64/docs"
        );
        assert_eq!(
            rewrite_wview_location("http://127.0.0.1:8489/a?k=1", "http://127.0.0.1:8489", "/api/v2/wview/t1/b64"),
            "/api/v2/wview/t1/b64/a?k=1"
        );
    }
}
