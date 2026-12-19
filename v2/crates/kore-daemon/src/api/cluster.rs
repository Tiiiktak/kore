//! Cluster & Host REST endpoints (`/api/v2/{host,roster,sysinfo,join,peers,labels,host/pause,ports,latest,capabilities}`).

use std::collections::HashMap;
use std::time::Duration;

use axum::extract::{Extension, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use kore_proto::APP_VERSION;
use serde_json::{json, Value};

pub use crate::api::roster::{
    block_to_session_json, build_cluster_roster_json, build_local_roster_json,
};
use crate::api::{check_auth, remote_peer_for, TokenQ};
use crate::cluster::{ClusterRegistry, PeerEntry};
use crate::server::{DaemonState, IsLocalUds};
use crate::share_store::unix_now;
use crate::sysinfo;

pub fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/api/v2/host", get(api_host))
        .route("/api/v2/roster", get(api_roster))
        .route("/api/v2/sysinfo", get(api_sysinfo))
        .route("/api/v2/join", get(api_join))
        .route("/api/v2/peers", get(api_peers_list).post(api_peers_mutate))
        .route("/api/v2/peers/register", post(api_peers_register))
        .route("/api/v2/labels", post(api_set_label))
        .route("/api/v2/host/pause", post(api_host_pause))
        .route("/api/v2/ports", get(api_ports))
        .route("/api/v2/latest", get(api_latest))
        .route("/api/v2/capabilities", get(api_capabilities))
        .route("/api/v2/daemon/reap-foreign", post(api_reap_foreign))
}

async fn api_host(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let info = st.host_info();
    let mut val = serde_json::to_value(&info).unwrap_or_else(|_| json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert("ok".into(), json!(true));
        obj.insert("node_id".into(), json!(st.identity.node_id.0.as_str()));
        obj.insert("v2_1_host_id".into(), json!(st.identity.host_id.0.as_str()));
        obj.insert(
            "foreign_ptys".into(),
            json!(st.model_store.as_ref().map(|m| m.foreign_blocks().len()).unwrap_or(0)),
        );
        obj.insert("host".into(), serde_json::to_value(&info).unwrap_or_default());
    }
    (StatusCode::OK, Json(val))
}

async fn api_reap_foreign(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let home = body["home_node_id"]
        .as_str()
        .or_else(|| body["home"].as_str())
        .map(str::trim)
        .unwrap_or("");
    if home.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "code": "bad_request", "error": "home_node_id is required" })),
        );
    }
    let home_uuid = match uuid::Uuid::parse_str(home) {
        Ok(u) => u.hyphenated().to_string(),
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "code": "bad_request",
                    "error": format!("invalid home_node_id UUID: {home:?}")
                })),
            );
        }
    };
    if home_uuid.eq_ignore_ascii_case(&st.identity.node_id.0) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "code": "bad_request",
                "error": format!("refusing to reap this daemon's own node_id ({home_uuid})")
            })),
        );
    }
    let home_id = kore_proto::object_model::NodeId::from(home_uuid.as_str());
    let protected: std::collections::BTreeSet<String> = st
        .model_store
        .as_ref()
        .map(|ms| {
            ms.snapshot()
                .blocks
                .into_iter()
                .map(|b| b.block_id.0)
                .collect()
        })
        .unwrap_or_default();
    match st.pty.reap_foreign_home(&home_id, &protected).await {
        Ok((reaped_ptys, deleted_checkpoints)) => {
            if let Some(ref ms) = st.model_store {
                ms.clear_foreign_for_home(&home_id);
            }
            st.notify_roster();
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "home_node_id": home,
                    "reaped_ptys": reaped_ptys,
                    "deleted_checkpoints": deleted_checkpoints,
                })),
            )
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "code": "internal", "error": e.to_string() })),
        ),
    }
}

async fn api_roster(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let val = if q.local.as_deref() == Some("1") {
        let st_c = st.clone();
        tokio::task::spawn_blocking(move || build_local_roster_json(&st_c))
            .await
            .unwrap_or_else(|_| json!({ "ok": true, "sessions": [], "nodes": [] }))
    } else {
        build_cluster_roster_json(&st).await
    };
    (StatusCode::OK, Json(val))
}

async fn api_sysinfo(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let cfg = st.store.get_config();
    let want_gpu = cfg["sysinfo_gpu"].as_str().unwrap_or("1") == "1";
    let metrics = tokio::task::spawn_blocking(move || sysinfo::collect_local_metrics(want_gpu))
        .await
        .unwrap_or_else(|_| sysinfo::collect_local_metrics(false));
    let mut nodes: HashMap<String, Value> = HashMap::new();
    nodes.insert(st.self_ip.clone(), serde_json::to_value(metrics).unwrap_or_default());

    if q.local.as_deref() != Some("1") {
        let peers = st.cluster.list_peers();
        let mut handles = Vec::with_capacity(peers.len());
        for peer in peers {
            let http = st.cluster.http().clone();
            handles.push(tokio::spawn(async move {
                let url = format!("{}/api/v2/sysinfo?local=1", peer.base_url);
                let mut rb = http.get(&url).timeout(Duration::from_millis(2000));
                if !peer.token.is_empty() {
                    rb = rb.bearer_auth(&peer.token);
                }
                rb.send().await.ok()?.json::<Value>().await.ok()
            }));
        }
        for h in handles {
            if let Ok(Some(pv)) = h.await {
                if let Some(pnodes) = pv["nodes"].as_object() {
                    for (k, v) in pnodes {
                        nodes.insert(k.clone(), v.clone());
                    }
                }
            }
        }
    }
    (StatusCode::OK, Json(json!({ "ok": true, "at": unix_now(), "nodes": nodes })))
}

async fn api_join(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let now = unix_now();
    let server = format!("http://{}:{}", st.self_ip, st.bind_port);
    let clients: Vec<Value> = st
        .cluster
        .list_peers()
        .into_iter()
        .map(|p| {
            json!({
                "node_ip": p.node_ip,
                "hostname": p.hostname,
                "label": p.label,
                "online": p.online(now),
                "last_seen_s": now.saturating_sub(p.last_seen),
                "sessions": p.sessions,
            })
        })
        .collect();
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "enabled": true,
            "server": server,
            "command": format!("kore -T \"<KORE_TOKEN>\" daemon --bind 0.0.0.0:{} --join {server}", st.bind_port),
            "install": "cargo build --release -p kore-cli",
            "clients": clients,
        })),
    )
}

async fn api_peers_list(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    (StatusCode::OK, Json(json!({ "ok": true, "peers": st.cluster.list_peers() })))
}

async fn api_peers_register(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let node_ip = body["node_ip"].as_str().unwrap_or("").trim().to_string();
    let base_url = body["base_url"].as_str().unwrap_or("").trim().trim_end_matches('/').to_string();
    if node_ip.is_empty() || base_url.is_empty() || node_ip == st.self_ip {
        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "invalid peer registration" })));
    }
    let hostname = body["hostname"].as_str().unwrap_or(&node_ip).to_string();
    let label = body["label"].as_str().unwrap_or(&hostname).to_string();
    let token = body["token"].as_str().filter(|s| !s.is_empty()).unwrap_or(&st.token).to_string();
    let version = body["version"].as_str().unwrap_or("").to_string();
    let sessions = body["sessions"].as_u64().unwrap_or(0) as usize;

    st.cluster.upsert_peer(PeerEntry {
        node_ip: node_ip.clone(),
        hostname,
        label,
        base_url,
        token,
        version,
        sessions,
        last_seen: unix_now(),
        static_peer: false,
    });
    st.notify_roster();
    (StatusCode::OK, Json(json!({ "ok": true, "node_ip": node_ip })))
}

async fn api_peers_mutate(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    match body["action"].as_str().unwrap_or("add") {
        "remove" => {
            let nip = body["node_ip"].as_str().unwrap_or("");
            st.cluster.remove_peer(nip);
            st.store.remove_peer(nip);
            st.notify_roster();
            (StatusCode::OK, Json(json!({ "ok": true })))
        }
        _ => {
            let url = body["url"].as_str().or_else(|| body["base_url"].as_str()).unwrap_or("");
            let Some(mut cfg) = ClusterRegistry::parse_peer_spec(url, &st.token) else {
                return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "invalid peer url" })));
            };
            if let Some(nip) = body["node_ip"].as_str().filter(|s| !s.trim().is_empty()) {
                cfg.node_ip = nip.trim().to_string();
            }
            if let Some(tok) = body["token"].as_str().filter(|s| !s.is_empty()) {
                cfg.token = tok.to_string();
            }
            if let Some(lbl) = body["label"].as_str().filter(|s| !s.is_empty()) {
                cfg.label = lbl.to_string();
            }
            st.cluster.upsert_peer(PeerEntry {
                node_ip: cfg.node_ip.clone(),
                hostname: cfg.label.clone(),
                label: cfg.label.clone(),
                base_url: cfg.base_url.clone(),
                token: cfg.token.clone(),
                version: String::new(),
                sessions: 0,
                last_seen: unix_now(),
                static_peer: true,
            });
            st.store.save_peer(cfg.clone());
            st.notify_roster();
            (StatusCode::OK, Json(json!({ "ok": true, "node_ip": cfg.node_ip })))
        }
    }
}

async fn api_set_label(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let kind = body["kind"].as_str().unwrap_or("session");
    let key = body["key"].as_str().unwrap_or("");
    let name = body["name"].as_str().unwrap_or("");
    let icon = body["icon"].as_str().unwrap_or("");
    st.store.set_label(kind, key, name, icon);
    st.notify_roster();
    (StatusCode::OK, Json(json!({ "ok": true })))
}

async fn api_host_pause(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let nip = body["node_ip"].as_str().unwrap_or(&st.self_ip);
    let paused = body["paused"]
        .as_bool()
        .unwrap_or_else(|| body["action"].as_str() == Some("suspend"));
    st.store.set_host_paused(nip, paused);
    (StatusCode::OK, Json(json!({ "ok": true, "node_ip": nip, "paused": paused, "suspended": paused })))
}

async fn api_ports(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    if let Some(peer) = remote_peer_for(&st, q.node_ip.as_deref()) {
        return st.cluster.proxy_get(&peer, "/api/v2/ports").await;
    }
    let ports = tokio::task::spawn_blocking(sysinfo::list_listening_ports)
        .await
        .unwrap_or_default();
    (StatusCode::OK, Json(json!({ "ok": true, "node_ip": st.self_ip, "ports": ports })))
}

async fn api_latest(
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
        Json(json!({
            "ok": true,
            "current": APP_VERSION,
            "latest": APP_VERSION,
            "outdated": false,
            "source": "rust-v2",
        })),
    )
}

async fn api_capabilities(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let cfg = st.store.get_config();
    let profiles = cfg.get("agent_profiles").cloned().unwrap_or_else(|| json!([]));
    let mk = |id: &str, label: &str| {
        json!({
            "id": id,
            "label": label,
            "default_runtime": "native-pty",
            "default_view": "terminal",
            "supports_native_pty": true,
            "supports_attachments": true,
            "supports_cancel": true,
        })
    };
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "runtime": "native-pty",
            "proto": 2,
            "providers": [
                mk("shell", "Shell"),
                mk("claude", "Claude Code"),
                mk("codex", "Codex"),
                mk("agy", "Antigravity"),
                mk("acp", "ACP Agent"),
            ],
            "profiles": profiles,
        })),
    )
}
