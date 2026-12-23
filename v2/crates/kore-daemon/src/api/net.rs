//! Network, real TCP tunnels, real webhook notifications, dynamic remote relay,
//! and single-use pairing code endpoints (`/api/v2/{tunnels,config,notify,remote,pair*}`).

use std::net::SocketAddr;

use axum::body::Bytes as AxumBytes;
use axum::extract::{ConnectInfo, Extension, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use kore_proto::endpoint::TransportKind;
use kore_proto::pairing::{PairClaimRequest, PairSessionCreateRequest};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::{check_auth, check_master_auth, resolve_remote_peer_owner, TokenQ};
use crate::pairing::ClaimError;
use crate::server::{DaemonState, IsLocalUds};
use crate::sysinfo;

pub fn routes() -> Router<DaemonState> {
    Router::new()
        .route(
            "/api/v2/tunnels",
            get(api_tunnels_list)
                .post(api_tunnels_post)
                .delete(api_tunnels_delete),
        )
        .route("/api/v2/tunnels/:id", delete(api_tunnels_delete_by_id))
        .route("/api/v2/config", get(api_config_get).post(api_config_set))
        .route(
            "/api/v2/notify/config",
            get(api_notify_config_get).post(api_notify_config_set),
        )
        .route("/api/v2/notify/history", get(api_notify_history))
        .route("/api/v2/notify/test", post(api_notify_test))
        .route("/api/v2/remote/status", get(api_remote_status))
        .route("/api/v2/remote/config", post(api_remote_config))
        .route("/api/v2/remote/start", post(api_remote_start))
        .route("/api/v2/remote/stop", post(api_remote_stop))
        .route("/api/v2/pair", post(api_pair_create))
        .route("/api/v2/pair/claim", post(api_pair_claim))
        .route("/api/v2/pair/devices", get(api_pair_devices))
        .route("/api/v2/pair/revoke", post(api_pair_revoke))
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
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), q.node_ip.as_deref()) {
        Ok(Some(peer)) => return st.cluster.proxy_get(&peer, "/api/v2/tunnels").await,
        Err(e) => return e,
        Ok(None) => {}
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
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), body["node_ip"].as_str()) {
        Ok(Some(peer)) => return st.cluster.proxy_post(&peer, "/api/v2/tunnels", &body).await,
        Err(e) => return e,
        Ok(None) => {}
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

#[derive(Deserialize, Default)]
struct TunnelDeleteQ {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    node_ip: Option<String>,
    #[serde(default)]
    token: Option<String>,
}

async fn api_tunnels_delete(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TunnelDeleteQ>,
    body: AxumBytes,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let parsed_body = (!body.is_empty())
        .then(|| serde_json::from_slice::<Value>(&body).ok())
        .flatten();
    let node_ip = q.node_ip.as_deref().or_else(|| {
        parsed_body
            .as_ref()
            .and_then(|v| v["node_ip"].as_str())
    });
    let id = q
        .id
        .or_else(|| {
            parsed_body
                .as_ref()
                .and_then(|v| v["id"].as_str().map(String::from))
        })
        .unwrap_or_default()
        .trim()
        .to_string();
    if id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "code": "bad_request", "error": "missing tunnel id" })),
        );
    }
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), node_ip) {
        Ok(Some(peer)) => {
            return st
                .cluster
                .proxy_post(&peer, "/api/v2/tunnels", &json!({ "action": "delete", "id": id }))
                .await;
        }
        Err(e) => return e,
        Ok(None) => {}
    }
    if st.tunnels.delete(&id) {
        (StatusCode::OK, Json(json!({ "ok": true, "id": id, "tunnels": st.tunnels.list() })))
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "code": "not_found", "error": format!("tunnel not found: {id}") })),
        )
    }
}

async fn api_tunnels_delete_by_id(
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
            Json(json!({ "ok": false, "code": "bad_request", "error": "missing tunnel id" })),
        );
    }
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), q.node_ip.as_deref()) {
        Ok(Some(peer)) => {
            return st
                .cluster
                .proxy_post(&peer, "/api/v2/tunnels", &json!({ "action": "delete", "id": trimmed }))
                .await;
        }
        Err(e) => return e,
        Ok(None) => {}
    }
    if st.tunnels.delete(trimmed) {
        (StatusCode::OK, Json(json!({ "ok": true, "id": trimmed, "tunnels": st.tunnels.list() })))
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "code": "not_found", "error": format!("tunnel not found: {trimmed}") })),
        )
    }
}

fn redact_config_for_non_master(mut cfg: Value) -> Value {
    if let Some(obj) = cfg.as_object_mut() {
        for key in ["remote", "remote_access"] {
            if let Some(r) = obj.get_mut(key).and_then(Value::as_object_mut) {
                r.remove("relay_token");
            }
        }
        if let Some(notif) = obj.get_mut("notifications").and_then(Value::as_object_mut) {
            if let Some(channels) = notif.get_mut("channels").and_then(Value::as_array_mut) {
                for ch in channels.iter_mut() {
                    if let Some(co) = ch.as_object_mut() {
                        for secret_key in ["token", "secret", "webhook", "webhook_url", "password", "api_key"] {
                            co.remove(secret_key);
                        }
                    }
                }
            }
        }
    }
    cfg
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
    let cfg = st.store.get_config();
    let out = if is_uds.0 || st.authorized_master(&headers, q.token.as_deref()) {
        cfg
    } else {
        redact_config_for_non_master(cfg)
    };
    (StatusCode::OK, Json(json!({ "ok": true, "config": out })))
}

async fn api_config_set(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_master_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let updated = st.store.patch_config(body);
    (StatusCode::OK, Json(json!({ "ok": true, "config": updated })))
}

fn notify_config_response(notif: Value) -> Value {
    let enabled = notif["enabled"].as_bool().unwrap_or(false);
    let cooldown_s = notif["cooldown_s"].as_u64().unwrap_or(60);
    let events = notif.get("events").cloned().unwrap_or_else(|| {
        json!({ "waiting": true, "done": true, "error": true })
    });
    let channels = notif
        .get("channels")
        .cloned()
        .filter(|v| v.is_array())
        .unwrap_or_else(|| json!([]));
    json!({
        "ok": true,
        "enabled": enabled,
        "cooldown_s": cooldown_s,
        "events": events,
        "channels": channels,
        "config": notif,
    })
}

async fn api_notify_config_get(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_master_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let cfg = st.store.get_config();
    let notif = cfg.get("notifications").cloned().unwrap_or_else(|| json!({}));
    (StatusCode::OK, Json(notify_config_response(notif)))
}

async fn api_notify_config_set(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_master_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let incoming = body.get("notifications").unwrap_or(&body);
    let Some(src_obj) = incoming.as_object() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "code": "bad_request", "error": "notifications config must be a JSON object" })),
        );
    };
    let mut merged = st
        .store
        .get_config()
        .get("notifications")
        .cloned()
        .filter(|v| v.is_object())
        .unwrap_or_else(|| json!({}));
    if let Some(dst_obj) = merged.as_object_mut() {
        for (k, v) in src_obj {
            dst_obj.insert(k.clone(), v.clone());
        }
    }
    let updated = st.store.patch_config(json!({ "notifications": merged }));
    let notif = updated.get("notifications").cloned().unwrap_or_else(|| json!({}));
    (StatusCode::OK, Json(notify_config_response(notif)))
}

async fn api_notify_history(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_master_auth(&st, &headers, is_uds, q.token.as_deref()) {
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
    body: AxumBytes,
) -> impl IntoResponse {
    if let Err(e) = check_master_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let payload: Value = if body.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "code": "bad_request", "error": format!("invalid json: {e}") })),
                );
            }
        }
    };
    let ch_id = payload["channel_id"].as_str();
    let title = payload["title"].as_str();
    let msg = payload["body"].as_str();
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
    if let Err(e) = check_master_auth(&st, &headers, is_uds, q.token.as_deref()) {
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
    if let Err(e) = check_master_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let relay_url = body["relay_url"].as_str().map(String::from);
    let relay_token = body["relay_token"].as_str().map(String::from);
    let relay_fp = body["tls_fingerprint"]
        .as_str()
        .or_else(|| body["fp"].as_str())
        .map(String::from);
    {
        let mut r = st.relay.lock().unwrap_or_else(|e| e.into_inner());
        r.set_config(relay_url, relay_token);
        if relay_fp.is_some() {
            r.set_tls_fp(relay_fp);
        }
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
    if let Err(e) = check_master_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let url_ov = body["relay_url"].as_str().map(String::from);
    let tok_ov = body["relay_token"].as_str().map(String::from);
    let fp_ov = body["tls_fingerprint"]
        .as_str()
        .or_else(|| body["fp"].as_str())
        .map(String::from);
    if body.as_object().is_some_and(|m| !m.is_empty()) {
        let _ = st.store.patch_config(json!({ "remote_access": body }));
    }
    let res = {
        let mut r = st.relay.lock().unwrap_or_else(|e| e.into_inner());
        if fp_ov.is_some() {
            r.set_tls_fp(fp_ov);
        }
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
    if let Err(e) = check_master_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    {
        let mut r = st.relay.lock().unwrap_or_else(|e| e.into_inner());
        r.stop();
    }
    (StatusCode::OK, Json(build_remote_status(&st)))
}

pub(crate) fn default_daemon_addrs(st: &DaemonState) -> Vec<String> {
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
    body: AxumBytes,
) -> impl IntoResponse {
    if !is_uds.0 && !st.authorized_master(&headers, q.token.as_deref()) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "master token or local UDS required to create pairing session" })),
        );
    }
    let req_node = headers
        .get("x-kore-node")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(q.node_ip.as_deref());
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), req_node) {
        Ok(Some(peer)) => {
            let fwd_body: Value = if body.is_empty() {
                json!({})
            } else {
                match serde_json::from_slice(&body) {
                    Ok(v) => v,
                    Err(e) => {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "ok": false, "code": "bad_request", "error": format!("invalid json: {e}") })),
                        );
                    }
                }
            };
            return st.cluster.proxy_post(&peer, "/api/v2/pair", &fwd_body).await;
        }
        Err(e) => return e,
        Ok(None) => {}
    }
    let req: PairSessionCreateRequest = if body.is_empty() {
        PairSessionCreateRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "code": "bad_request", "error": format!("invalid json: {e}") })),
                );
            }
        }
    };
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
    Extension(is_uds): Extension<IsLocalUds>,
    peer: Option<ConnectInfo<SocketAddr>>,
    Json(req): Json<PairClaimRequest>,
) -> Response {
    // Never trust spoofable request headers (X-Forwarded-For / User-Agent) for
    // pairing brute-force rate limiting; key strictly by transport peer IP.
    let client_key = if is_uds.0 {
        "uds".to_string()
    } else if let Some(ConnectInfo(addr)) = peer {
        addr.ip().to_string()
    } else {
        "direct".to_string()
    };

    match st.pairing.claim(
        &client_key,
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
    let token_id = body["token_id"]
        .as_str()
        .or_else(|| body["id"].as_str())
        .unwrap_or("")
        .trim();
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
