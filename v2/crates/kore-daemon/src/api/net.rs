//! Network, real TCP tunnels, real webhook notifications, dynamic remote relay,
//! single-use pairing codes, and WS broadcast endpoints (`/api/v2/{tunnels,config,notify,remote,ui-prompt,open-url}`, `/pair`).

use axum::extract::{Extension, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use kore_proto::endpoint::TransportKind;
use kore_proto::pairing::{PairClaimRequest, PairSessionCreateRequest};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::{check_auth, remote_peer_for, TokenQ};
use crate::pairing::ClaimError;
use crate::server::{DaemonState, IsLocalUds};
use crate::sysinfo;

pub fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/api/v2/tunnels", get(api_tunnels_list).post(api_tunnels_post))
        .route("/api/v2/config", get(api_config_get).post(api_config_set))
        .route("/api/v2/notify/history", get(api_notify_history))
        .route("/api/v2/notify/test", post(api_notify_test))
        .route("/api/v2/remote/status", get(api_remote_status))
        .route("/api/v2/remote/config", post(api_remote_config))
        .route("/api/v2/remote/start", post(api_remote_start))
        .route("/api/v2/remote/stop", post(api_remote_stop))
        .route("/api/v2/remote/pair", post(api_remote_pair))
        .route("/api/v2/pair", post(api_pair_create))
        .route("/api/v2/pair/claim", post(api_pair_claim))
        .route("/api/v2/pair/devices", get(api_pair_devices))
        .route("/api/v2/pair/revoke", post(api_pair_revoke))
        .route("/pair", get(api_pair_redeem))
        .route("/api/v2/ui-prompt", post(api_ui_prompt))
        .route("/api/v2/open-url", post(api_open_url))
}

async fn api_tunnels_list(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    if let Some(peer) = remote_peer_for(&st, q.node_ip.as_deref()) {
        return st.cluster.proxy_get(&peer, "/api/v2/tunnels").await;
    }
    (StatusCode::OK, Json(json!({ "ok": true, "tunnels": st.tunnels.list() })))
}

async fn api_tunnels_post(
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
        return st.cluster.proxy_post(&peer, "/api/v2/tunnels", &body).await;
    }
    match body["action"].as_str().unwrap_or("create") {
        "delete" | "remove" => {
            let id = body["id"].as_str().unwrap_or("");
            let deleted = st.tunnels.delete(id);
            if deleted {
                (StatusCode::OK, Json(json!({ "ok": true, "id": id, "tunnels": st.tunnels.list() })))
            } else {
                (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": format!("tunnel not found: {id}") })))
            }
        }
        "create" => {
            let listen_port = u16::try_from(body["listen_port"].as_u64().unwrap_or(0)).unwrap_or(0);
            let target_host = body["target_host"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("127.0.0.1")
                .to_string();
            let target_port = u16::try_from(body["target_port"].as_u64().unwrap_or(0)).unwrap_or(0);
            let node_ip = body["node_ip"].as_str().unwrap_or(&st.self_ip).to_string();
            match st.tunnels.create(listen_port, target_host, target_port, node_ip).await {
                Ok(tun) => (StatusCode::OK, Json(json!({ "ok": true, "tunnel": tun, "tunnels": st.tunnels.list() }))),
                Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e.to_string() }))),
            }
        }
        other => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": format!("unknown tunnel action: {other}") }))),
    }
}

async fn api_config_get(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    (StatusCode::OK, Json(json!({ "ok": true, "config": st.store.get_config() })))
}

async fn api_config_set(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let updated = st.store.patch_config(body);
    (StatusCode::OK, Json(json!({ "ok": true, "config": updated })))
}

async fn api_notify_history(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let cfg = st.store.get_config();
    let notif = cfg.get("notifications").cloned().unwrap_or_else(|| json!({}));
    let enabled = notif["enabled"].as_bool().unwrap_or(false);
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "enabled": enabled,
            "history": st.store.list_notify_history(),
            "config": notif,
        })),
    )
}

async fn api_notify_test(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let ch_id = body["channel_id"].as_str();
    let title = body["title"].as_str();
    let msg = body["body"].as_str();
    let res = st.notify.send_test(ch_id, title, msg).await;
    (StatusCode::OK, Json(res))
}

fn build_remote_status(st: &DaemonState) -> Value {
    let rs = st.relay.lock().unwrap_or_else(|e| e.into_inner()).status();
    let cfg = st.store.get_config();
    let remote_cfg = cfg.get("remote_access").cloned().unwrap_or_else(|| json!({}));
    let lan_url = format!("http://{}:{}", st.self_ip, st.bind_port);
    let custom_url = remote_cfg["custom_url"].as_str().unwrap_or("").trim();
    let effective = if !custom_url.is_empty() {
        custom_url.to_string()
    } else if !rs.relay_url.is_empty() {
        rs.relay_url.clone()
    } else {
        lan_url.clone()
    };
    json!({
        "ok": true,
        "running": rs.running,
        "connected": rs.connected,
        "relay_url": rs.relay_url,
        "host_id": st.host_id,
        "label": st.label,
        "local_port": st.bind_port,
        "lan_url": lan_url,
        "effective_url": effective,
        "state": if rs.running { "running" } else { "stopped" },
        "public_url": rs.relay_url,
        "config": remote_cfg,
        "tools": {
            "ssh": sysinfo::has_binary_in_path("ssh"),
            "cloudflared": sysinfo::has_binary_in_path("cloudflared"),
            "tailscale": sysinfo::has_binary_in_path("tailscale"),
            "frpc": sysinfo::has_binary_in_path("frpc"),
        },
    })
}

async fn api_remote_status(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    (StatusCode::OK, Json(build_remote_status(&st)))
}

async fn api_remote_config(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let relay_url = body["relay_url"].as_str().map(String::from);
    let relay_token = body["relay_token"].as_str().map(String::from);
    {
        let mut r = st.relay.lock().unwrap_or_else(|e| e.into_inner());
        r.set_config(relay_url, relay_token);
    }
    let _ = st.store.patch_config(json!({ "remote_access": body.clone(), "remote": body }));
    (StatusCode::OK, Json(build_remote_status(&st)))
}

async fn api_remote_start(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let url_ov = body["relay_url"].as_str().map(String::from);
    let tok_ov = body["relay_token"].as_str().map(String::from);
    if body.as_object().is_some_and(|m| !m.is_empty()) {
        let _ = st.store.patch_config(json!({ "remote_access": body }));
    }
    let res = {
        let mut r = st.relay.lock().unwrap_or_else(|e| e.into_inner());
        r.start(st.clone(), url_ov, tok_ov)
    };
    match res {
        Ok(()) => (StatusCode::OK, Json(build_remote_status(&st))),
        Err(msg) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": msg }))),
    }
}

async fn api_remote_stop(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    {
        let mut r = st.relay.lock().unwrap_or_else(|e| e.into_inner());
        r.stop();
    }
    (StatusCode::OK, Json(build_remote_status(&st)))
}

async fn api_remote_pair(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let ttl_s = body["ttl_s"].as_u64().unwrap_or(900).clamp(60, 3600);
    let (code, expires_at) = st.store.shares.create_pair_code(ttl_s);
    let lan_base = format!("http://{}:{}", st.self_ip, st.bind_port);
    let cfg = st.store.get_config();
    let custom = cfg
        .pointer("/remote_access/custom_url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .trim_end_matches('/');
    let effective_base = if !custom.is_empty() { custom } else { &lan_base };
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "code": code,
            "expires_at": expires_at,
            "ttl_s": ttl_s,
            "pair_url": format!("{effective_base}/pair?code={code}"),
            "lan_pair_url": format!("{lan_base}/pair?code={code}"),
            "base_url": effective_base,
        })),
    )
}

#[derive(Deserialize)]
struct PairRedeemQ {
    code: String,
}

async fn api_pair_redeem(State(st): State<DaemonState>, Query(q): Query<PairRedeemQ>) -> Response {
    if !st.store.shares.redeem_pair_code(&q.code) {
        return (StatusCode::UNAUTHORIZED, "Pairing code expired or already used").into_response();
    }
    Redirect::temporary(&format!("/?token={}", st.token)).into_response()
}

fn default_daemon_addrs(st: &DaemonState) -> Vec<String> {
    let scheme = if st.tls_enabled { "https" } else { "http" };
    let mut addrs = Vec::new();
    let cfg = st.store.get_config();
    if let Some(custom) = cfg
        .pointer("/remote_access/custom_url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        addrs.push(custom.trim_end_matches('/').to_string());
    }
    if st.bind_port > 0 {
        let lan = format!("{scheme}://{}:{}", st.self_ip, st.bind_port);
        if !addrs.contains(&lan) {
            addrs.push(lan);
        }
    }
    addrs
}

async fn api_pair_create(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(req): Json<PairSessionCreateRequest>,
) -> impl IntoResponse {
    if !is_uds.0 && !st.authorized_master(&headers, q.token.as_deref()) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "master token or local UDS required to create pairing session" })),
        );
    }
    let label = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&st.label)
        .to_string();
    let mut addrs = req.addrs;
    if addrs.is_empty() {
        addrs = default_daemon_addrs(&st);
    }
    if addrs.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "no reachable TCP/TLS address configured; pass --bind or addrs" })),
        );
    }
    let transport = req
        .transport
        .as_deref()
        .and_then(TransportKind::parse)
        .or(Some(if st.tls_enabled {
            TransportKind::Https
        } else {
            TransportKind::Http
        }));
    let ttl_s = req.ttl_s.unwrap_or(300);
    let resp = st.pairing.create_session(
        &st.host_id,
        &label,
        addrs,
        st.tls_fingerprint.clone(),
        transport,
        ttl_s,
        req.scope,
    );
    (StatusCode::OK, Json(serde_json::to_value(resp).unwrap_or_default()))
}

async fn api_pair_claim(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Json(req): Json<PairClaimRequest>,
) -> Response {
    let client_key = headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| headers.get("user-agent").and_then(|v| v.to_str().ok()))
        .unwrap_or("direct");

    match st.pairing.claim(
        client_key,
        &req,
        &st.host_id,
        &st.label,
        default_daemon_addrs(&st),
        st.tls_fingerprint.clone(),
    ) {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(ClaimError::RateLimited { retry_after_secs }) => {
            let mut res = (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({
                    "ok": false,
                    "code": "rate_limited",
                    "error": "too many failed pairing attempts; try again later",
                    "retry_after_secs": retry_after_secs,
                })),
            )
                .into_response();
            if let Ok(hv) = HeaderValue::from_str(&retry_after_secs.to_string()) {
                res.headers_mut().insert("retry-after", hv);
            }
            res
        }
        Err(ClaimError::InvalidCode) => (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "code": "invalid_pairing_code",
                "error": "pairing code invalid, expired, or already used",
            })),
        )
            .into_response(),
    }
}

async fn api_pair_devices(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "devices": st.pairing.list_devices() })),
    )
}

async fn api_pair_revoke(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if !is_uds.0 && !st.authorized_master(&headers, q.token.as_deref()) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "master token or local UDS required to revoke devices" })),
        );
    }
    let token_id = body["token_id"].as_str().unwrap_or("").trim();
    if token_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "missing token_id" })),
        );
    }
    if st.pairing.revoke_device(token_id) {
        (StatusCode::OK, Json(json!({ "ok": true, "revoked": token_id })))
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": format!("device not found: {token_id}") })),
        )
    }
}

async fn api_ui_prompt(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(_body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({
            "ok": false,
            "code": "not_supported",
            "error": "/api/v2/ui-prompt is not supported in v2.1 M2; use v2.1 client.prompt control RPC (M3/M4)"
        })),
    )
}

async fn api_open_url(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(_body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({
            "ok": false,
            "code": "not_supported",
            "error": "/api/v2/open-url is not supported in v2.1 M2; use v2.1 client.perform/open control RPC (M3/M4)"
        })),
    )
}
