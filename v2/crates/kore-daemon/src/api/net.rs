//! Network, real TCP tunnels, real webhook notifications, dynamic remote relay,
//! single-use pairing codes, and WS broadcast endpoints (`/api/v2/{tunnels,config,notify,remote,ui-prompt,open-url}`, `/pair`).

use axum::extract::{Extension, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::api::{check_auth, remote_peer_for, TokenQ};
use crate::server::{DaemonState, IsLocalUds};
use crate::sysinfo;
use crate::ws::BroadcastEvent;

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
        .route("/pair", get(api_pair_redeem))
        .route("/api/v2/ui-prompt", post(api_ui_prompt))
        .route("/api/v2/open-url", post(api_open_url))
        .route("/api/v2/help", get(api_help))
        .route("/api/v2/call/:method", post(api_call_method))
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

async fn api_ui_prompt(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let id = body["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| format!("pr_{}", &Uuid::new_v4().simple().to_string()[..10]));
    let title = body["title"].as_str().unwrap_or("Kore").to_string();
    let message = body["message"].as_str().unwrap_or("").to_string();
    let kind = body["kind"].as_str().unwrap_or("info").to_string();
    let payload = json!({
        "t": "ui_prompt",
        "id": id,
        "title": title,
        "message": message,
        "kind": kind,
    });
    let delivered = st.broadcast_tx.send(BroadcastEvent::UiPrompt(payload)).unwrap_or(0);
    (StatusCode::OK, Json(json!({ "ok": true, "id": id, "delivered": delivered })))
}

async fn api_open_url(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let url = body["url"].as_str().unwrap_or("").trim().to_string();
    if url.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "missing url" })));
    }
    let payload = json!({ "t": "open_url", "url": url });
    let delivered = st.broadcast_tx.send(BroadcastEvent::OpenUrl(payload)).unwrap_or(0);
    (StatusCode::OK, Json(json!({ "ok": true, "url": url, "delivered": delivered })))
}

const V2_CALL_METHODS: &[(&str, &str)] = &[
    ("server.status", "Return daemon status, host identity, and session count"),
    ("server.version", "Return Kore daemon version, protocol version, and VT engine version"),
    ("server.whoami", "Return caller identity and daemon host info"),
    ("session.list", "List active terminal blocks/sessions"),
    ("layout.tree", "Return the authoritative layout tree snapshot"),
    ("help.all", "Describe available API methods"),
];

async fn api_help(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let methods: Vec<Value> = V2_CALL_METHODS
        .iter()
        .map(|(name, desc)| json!({ "name": name, "description": desc }))
        .collect();
    (StatusCode::OK, Json(json!({ "methods": methods })))
}

async fn api_call_method(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    AxumPath(method): AxumPath<String>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(_body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    match method.as_str() {
        "server.status" => {
            let blocks = st.pty.list_blocks();
            (
                StatusCode::OK,
                Json(json!({
                    "pid": std::process::id(),
                    "instance_id": st.boot_id,
                    "host_id": st.host_id,
                    "label": st.label,
                    "started_at": kore_proto::rfc3339_from_unix(st.started_epoch),
                    "kore_version": kore_proto::APP_VERSION,
                    "version": kore_proto::APP_VERSION,
                    "api_revision": kore_proto::API_REVISION,
                    "exit_empty": false,
                    "boot_id": st.boot_id,
                    "session_count": blocks.len(),
                    "tailscale": {
                        "state": "disabled",
                        "allow_tailnet_members": false,
                    },
                })),
            )
        }
        "server.version" => (
            StatusCode::OK,
            Json(json!({
                "kore_version": kore_proto::APP_VERSION,
                "platform": kore_proto::platform_string(),
                "commit": kore_proto::BUILD_COMMIT,
                "built_at": kore_proto::BUILD_TIME,
                "dirty": kore_proto::BUILD_DIRTY,
                "api_revision": kore_proto::API_REVISION,
                "version": kore_proto::APP_VERSION,
                "protocol": kore_proto::PROTOCOL_VERSION,
                "vt_engine": kore_pty::vt_engine_version(),
            })),
        ),
        "server.whoami" => {
            #[cfg(unix)]
            let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
            #[cfg(not(unix))]
            let (uid, gid) = (0u32, 0u32);
            let account = std::env::var("USER")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| if uid == 0 { "root".into() } else { format!("uid {uid}") });
            let (kind, transport, display) = if is_uds.0 {
                ("peer", "unix", format!("uid {uid}"))
            } else {
                ("token", "tcp", "bearer token".to_string())
            };
            (
                StatusCode::OK,
                Json(json!({
                    "principal": {
                        "kind": kind,
                        "transport": transport,
                        "display": display,
                        "remote_addr": if is_uds.0 { "@" } else { "tcp" },
                        "uid": uid,
                        "gid": gid,
                        "pid": std::process::id(),
                    },
                    "account": account,
                    "host_id": st.host_id,
                    "label": st.label,
                    "transport": transport,
                })),
            )
        }
        "session.list" => (
            StatusCode::OK,
            Json(json!({ "blocks": st.pty.list_blocks() })),
        ),
        "layout.tree" => {
            let tree = st.layout_tree.lock().unwrap_or_else(|e| e.into_inner()).clone();
            (StatusCode::OK, Json(json!({ "tree": tree })))
        }
        "help.all" => {
            let methods: Vec<Value> = V2_CALL_METHODS
                .iter()
                .map(|(name, desc)| json!({ "name": name, "description": desc }))
                .collect();
            (StatusCode::OK, Json(json!({ "methods": methods })))
        }
        _ => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "ok": false,
                "code": "method_not_found",
                "error": format!("unknown method \"{method}\" (status=404 code=method_not_found)")
            })),
        ),
    }
}
