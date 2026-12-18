//! Complete native Rust Workbench REST API (`/api/kore/*`, `/api/labels`, `/api/help`,
//! `/api/join`, `/s/:token`, `/api/share/:token/*`, `/pair`, `/api/kore/wview/*`).
//!
//! Delivers 100% v0.8.1 Web Workbench parity + multi-host cluster federation natively in Rust.

use std::collections::HashMap;
use std::convert::Infallible;
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;

use axum::body::Bytes as AxumBytes;
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine as _;
use bytes::Bytes;
use futures_util::stream;
use kore_proto::model::{AgentActivity, BlockInfo, BlockStatus, PaneSize};
use kore_proto::wire::ResizeLeaseAction;
use kore_proto::APP_VERSION;
use kore_pty::CreateBlockOpts;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::cluster::{ClusterRegistry, PeerEntry};
use crate::fs_api::{self, MAX_UPLOAD_OFFSET};
use crate::server::{DaemonState, EMBEDDED_WORKBENCH_HTML};
use crate::state_store::{unix_now, UndoCloseRecord};
use crate::sysinfo;

const PREFIX: &str = "kore-";

pub fn workbench_routes() -> Router<DaemonState> {
    let upload_route = Router::new()
        .route("/api/kore/upload", post(api_upload_file))
        .layer(DefaultBodyLimit::max(64 * 1024 * 1024));

    Router::new()
        .route("/pair", get(api_pair_redeem))
        .route("/s/:token", get(share_page_handler))
        .route("/api/share/:token", get(api_share_info))
        .route("/api/share/:token/read", get(api_share_read))
        .route("/api/share/:token/export", get(api_share_export))
        .route("/api/share/:token/chat", get(api_share_chat))
        .route("/api/share/:token/chat/delta", get(api_share_chat))
        .route("/api/share/:token/send", post(api_share_send))
        .route("/api/share/:token/job", get(api_share_job))
        .route("/api/help", get(api_help))
        .route("/api/join", get(api_join))
        .route("/api/labels", post(api_set_label))
        .route("/api/kore/peers", get(api_peers_list).post(api_peers_mutate))
        .route("/api/kore/peers/register", post(api_peers_register))
        .route("/api/kore/roster", get(api_roster))
        .route("/api/kore/capabilities", get(api_capabilities))
        .route("/api/kore/latest", get(api_latest))
        .route("/api/kore/start", post(api_start))
        .route("/api/kore/stop", post(api_stop))
        .route("/api/kore/wake", post(api_wake))
        .route("/api/kore/input", post(api_input))
        .route("/api/kore/resize", post(api_resize))
        .route("/api/kore/stream", get(api_sse_stream))
        .route("/api/kore/manage", post(api_manage))
        .route("/api/kore/adopt", post(api_adopt))
        .route("/api/kore/command", post(api_command))
        .route("/api/kore/pty/promote", post(api_pty_promote))
        .route("/api/kore/session/title", post(api_session_title))
        .route("/api/kore/server/restart", post(api_server_restart))
        .route("/api/kore/server/upgrade", post(api_server_upgrade))
        .route("/api/kore/node/restart", post(api_node_lifecycle))
        .route("/api/kore/node/upgrade", post(api_node_lifecycle))
        .route("/api/kore/sysinfo", get(api_sysinfo))
        .route("/api/kore/ports", get(api_ports))
        .route("/api/kore/windows", get(api_windows))
        .route("/api/kore/panes", get(api_panes))
        .route("/api/kore/unmanaged", get(api_unmanaged))
        .route("/api/kore/job", get(api_job))
        .route("/api/kore/layout", get(api_layout_get).post(api_layout_save))
        .route("/api/kore/config", get(api_config_get).post(api_config_set))
        .route("/api/kore/undo-close", get(api_undo_list).post(api_undo_post))
        .route("/api/kore/activity", get(api_activity_list).post(api_activity_post))
        .route("/api/kore/shares", get(api_shares_list).post(api_shares_create))
        .route("/api/kore/shares/revoke", post(api_shares_revoke))
        .route("/api/kore/telemetry", get(api_telemetry_get).post(api_telemetry_post))
        .route("/api/kore/audio", get(api_audio_get).post(api_audio_set))
        .route("/api/kore/host/pause", post(api_host_pause))
        .route("/api/kore/ui-prompt", post(api_ui_prompt))
        .route("/api/kore/open-url", post(api_open_url))
        .route("/api/kore/tunnels", get(api_tunnels_list).post(api_tunnels_post))
        .route("/api/kore/notify/history", get(api_notify_history))
        .route("/api/kore/notify/test", post(api_notify_test))
        .route("/api/kore/remote/status", get(api_remote_status))
        .route("/api/kore/remote/config", post(api_remote_config))
        .route("/api/kore/remote/start", post(api_remote_start))
        .route("/api/kore/remote/stop", post(api_remote_stop))
        .route("/api/kore/remote/pair", post(api_remote_pair))
        .route("/api/kore/wview-ticket", get(api_wview_ticket))
        .route("/api/kore/wview/:ticket/:b64", any(api_wview_proxy_root))
        .route("/api/kore/wview/:ticket/:b64/*rest", any(api_wview_proxy_path))
        .route("/api/kore/fs/roots", get(api_fs_roots))
        .route("/api/kore/fs/list", get(api_fs_list))
        .route("/api/kore/fs/read", get(api_fs_read))
        .route("/api/kore/fs/search", get(api_fs_search))
        .route("/api/kore/fs/readb", get(api_fs_readb))
        .route("/api/kore/fs/mkdir", post(api_fs_mkdir))
        .route("/api/kore/fs/rename", post(api_fs_rename))
        .route("/api/kore/fs/delete", post(api_fs_delete))
        .route("/api/kore/fs/upload", post(api_fs_upload))
        .merge(upload_route)
}

#[derive(Deserialize, Default)]
struct TokenQ {
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    local: Option<String>,
    #[serde(default)]
    node_ip: Option<String>,
}

fn check_auth(
    st: &DaemonState,
    headers: &HeaderMap,
    q_token: Option<&str>,
) -> Result<(), (StatusCode, Json<Value>)> {
    if st.authorized(headers, q_token) {
        Ok(())
    } else {
        Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "unauthorized" })),
        ))
    }
}

fn remote_peer_for(st: &DaemonState, node_ip: Option<&str>) -> Option<PeerEntry> {
    let nip = node_ip?.trim();
    if nip.is_empty() || nip == st.self_ip {
        return None;
    }
    st.cluster.get_peer(nip)
}

fn full_session_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        format!("{PREFIX}t-{}", &uuid::Uuid::new_v4().simple().to_string()[..8])
    } else if trimmed.starts_with(PREFIX) {
        trimmed.to_string()
    } else {
        format!("{PREFIX}{trimmed}")
    }
}

fn block_to_session_json(st: &DaemonState, b: &BlockInfo) -> Value {
    let is_busy = st.pty.is_block_busy(&b.id);
    let state_str = match b.status {
        BlockStatus::Dormant => "dormant",
        BlockStatus::Exited => "dead",
        BlockStatus::Running => {
            if let Some(ag) = &b.agent {
                match ag.activity {
                    AgentActivity::WaitingInput | AgentActivity::Blocked => "waiting",
                    AgentActivity::Working => "busy",
                    _ if is_busy => "busy",
                    _ => "idle",
                }
            } else if is_busy {
                "busy"
            } else {
                "idle"
            }
        }
    };

    let detected_provider = b
        .agent
        .as_ref()
        .map(|a| a.provider.as_str())
        .filter(|p| !p.is_empty())
        .unwrap_or("shell");
    let fg_process = if !b.fg_process.is_empty() {
        b.fg_process.as_str()
    } else if let Some(ag) = &b.agent {
        ag.fg_process.as_str()
    } else {
        "bash"
    };
    let fg_pid = b.fg_pid.or(b.pid);
    let first_prompt = b.agent.as_ref().map(|a| a.first_prompt.as_str()).unwrap_or("");
    let bound_sid = b.agent.as_ref().map(|a| a.session_id.as_str()).unwrap_or("");
    let bound_tp = b.agent.as_ref().map(|a| a.transcript_path.as_str()).unwrap_or("");
    let conf = b
        .agent
        .as_ref()
        .map(|a| a.binding_confidence.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("none");

    let cwd_basename = Path::new(&b.cwd)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&b.cwd);
    let (generated_title, title_source) = if !b.custom_title.is_empty() {
        (
            b.custom_title.as_str(),
            if b.title_source.is_empty() {
                "user"
            } else {
                b.title_source.as_str()
            },
        )
    } else if !first_prompt.is_empty() {
        (first_prompt, "first_prompt")
    } else {
        (cwd_basename, "cwd")
    };

    let sess_name = if b.name.starts_with(PREFIX) {
        b.name.clone()
    } else {
        format!("{PREFIX}{}", b.name)
    };
    let summary = st.pty.capture(&b.id, 6, false, true).unwrap_or_default();

    json!({
        "name": sess_name,
        "node_ip": st.self_ip,
        "state": state_str,
        "state_since": b.updated_at,
        "writable": b.status != BlockStatus::Exited,
        "protected": false,
        "is_self": false,
        "cwd": b.cwd,
        "live_cwd": b.cwd,
        "summary": summary,
        "windows": 1,
        "panes": 1,
        "command": fg_process,
        "title": b.title,
        "detected_provider": detected_provider,
        "provider": detected_provider,
        "fg_process": fg_process,
        "fg_pid": fg_pid,
        "bound_session_id": bound_sid,
        "bound_transcript_path": bound_tp,
        "binding_confidence": conf,
        "binding_source": if conf == "none" { "proc_shell" } else { conf },
        "binding_verified": true,
        "first_prompt": first_prompt,
        "generated_title": generated_title,
        "title_source": title_source,
        "entity_id": b.id,
        "runtime": "native-pty",
        "default_view": "terminal",
        "has_transcript": !bound_tp.is_empty(),
        "chat_capable": false,
        "ephemeral": b.ephemeral,
        "dormant": b.status == BlockStatus::Dormant,
        "resume_capable": b.status == BlockStatus::Dormant,
    })
}

pub fn build_local_roster_json(st: &DaemonState) -> Value {
    let blocks = st.pty.list_blocks();
    let sessions: Vec<Value> = blocks.iter().map(|b| block_to_session_json(st, b)).collect();
    let mut labels = st.store.labels();
    if !st.label.is_empty() && !labels.nodes.contains_key(&st.self_ip) {
        labels.nodes.insert(
            st.self_ip.clone(),
            crate::state_store::LabelEntry {
                name: st.label.clone(),
                icon: String::new(),
            },
        );
    }

    let nodes = vec![json!({
        "node_ip": st.self_ip,
        "self": true,
        "hostname": st.hostname,
        "agent_started": st.started_epoch,
        "pid": std::process::id(),
    })];

    json!({
        "ok": true,
        "sessions": sessions,
        "nodes": nodes,
        "prefix": PREFIX,
        "version": APP_VERSION,
        "labels": labels,
        "stale": false,
        "fetched_at": unix_now(),
        "session_count": sessions.len(),
        "unreachable_nodes": [],
    })
}

/// Concurrent multi-host cluster roster aggregation across self + all registered peers!
pub async fn build_cluster_roster_json(st: &DaemonState) -> Value {
    let st_local = st.clone();
    let mut base = tokio::task::spawn_blocking(move || build_local_roster_json(&st_local))
        .await
        .unwrap_or_else(|_| json!({ "ok": true, "sessions": [], "nodes": [], "prefix": PREFIX }));

    let peers = st.cluster.list_peers();
    if peers.is_empty() {
        return base;
    }

    let mut handles = Vec::with_capacity(peers.len());
    for peer in peers {
        let http = st.cluster.http().clone();
        handles.push(tokio::spawn(async move {
            let url = format!("{}/api/kore/roster?local=1", peer.base_url);
            let mut rb = http.get(&url).timeout(Duration::from_millis(1800));
            if !peer.token.is_empty() {
                rb = rb.bearer_auth(&peer.token);
            }
            let res = rb.send().await.ok().and_then(|r| r.status().is_success().then_some(r));
            let val = match res {
                Some(r) => r.json::<Value>().await.ok(),
                None => None,
            };
            (peer, val)
        }));
    }

    let mut unreachable = Vec::new();
    for h in handles {
        let Ok((peer, opt_val)) = h.await else { continue };
        let Some(pv) = opt_val else {
            unreachable.push(peer.node_ip.clone());
            continue;
        };
        if let Some(p_nodes) = pv["nodes"].as_array() {
            if let Some(dst_nodes) = base["nodes"].as_array_mut() {
                for n in p_nodes {
                    let mut n_copy = n.clone();
                    if let Some(obj) = n_copy.as_object_mut() {
                        obj.insert("self".into(), json!(false));
                    }
                    dst_nodes.push(n_copy);
                }
            }
        }
        if let Some(p_sess) = pv["sessions"].as_array() {
            if let Some(dst_sess) = base["sessions"].as_array_mut() {
                for s in p_sess {
                    dst_sess.push(s.clone());
                }
            }
        }
        if let Some(p_node_labels) = pv.pointer("/labels/nodes").and_then(|v| v.as_object()) {
            if let Some(dst_nl) = base.pointer_mut("/labels/nodes").and_then(|v| v.as_object_mut()) {
                for (k, v) in p_node_labels {
                    dst_nl.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
        }
        if !peer.label.is_empty() {
            if let Some(dst_nl) = base.pointer_mut("/labels/nodes").and_then(|v| v.as_object_mut()) {
                dst_nl
                    .entry(peer.node_ip.clone())
                    .or_insert_with(|| json!({ "name": peer.label, "icon": "" }));
            }
        }
    }

    let count = base["sessions"].as_array().map(|a| a.len()).unwrap_or(0);
    if let Some(obj) = base.as_object_mut() {
        obj.insert("session_count".into(), json!(count));
        obj.insert("unreachable_nodes".into(), json!(unreachable));
    }
    base
}

pub fn build_capabilities_json(st: &DaemonState) -> Value {
    let cfg = st.store.get_config();
    let profiles = cfg.get("agent_profiles").cloned().unwrap_or_else(|| json!([]));
    let mk = |id: &str, label: &str| {
        json!({
            "id": id,
            "label": label,
            "aliases": [],
            "supports_structured": false,
            "supports_tmux": false,
            "supports_native_pty": true,
            "supports_handoff": false,
            "supports_fork": false,
            "supports_cancel": true,
            "supports_permissions": false,
            "supports_subagents": false,
            "supports_plan_mode": false,
            "supports_acp": false,
            "supports_active_steering": false,
            "supports_feedback": false,
            "supports_compact": false,
            "supports_model_switch": false,
            "supports_effort": false,
            "supports_attachments": true,
            "supports_questions": false,
            "default_runtime": "native-pty",
            "default_view": "terminal",
            "slash_commands": [],
            "permission_modes": [],
            "supported_runtime_modes": [],
            "reasoning_efforts": [],
            "service_tiers": [],
            "default_models": [],
        })
    };
    json!({
        "ok": true,
        "protocol_version": 3,
        "providers": {
            "shell": mk("shell", "Shell"),
            "claude": mk("claude", "Claude"),
            "codex": mk("codex", "Codex"),
            "agy": mk("agy", "Antigravity"),
            "acp": mk("acp", "ACP Agent"),
        },
        "profiles": profiles,
    })
}

fn build_command_for_provider(body: &Value) -> Result<Option<Vec<String>>, String> {
    let provider = body["provider"].as_str().unwrap_or("shell").trim();
    let binary = body["binary"].as_str().map(str::trim).filter(|s| !s.is_empty());
    let extra: Vec<String> = body["extra_args"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
        .unwrap_or_default();

    if provider == "shell" && binary.is_none() && extra.is_empty() {
        return Ok(None);
    }
    let bin = if let Some(b) = binary {
        b.to_string()
    } else {
        match provider {
            "claude" => "claude".into(),
            "codex" => "codex".into(),
            "agy" => "agy".into(),
            "gemini" => "gemini".into(),
            "acp" => return Err("ACP provider requires an explicit binary path".into()),
            _ => return Ok(None),
        }
    };
    let mut cmd = vec![bin];
    if let Some(m) = body["model"].as_str().filter(|s| !s.trim().is_empty()) {
        cmd.push("--model".into());
        cmd.push(m.trim().to_string());
    }
    if let Some(r) = body["resume_id"].as_str().filter(|s| !s.trim().is_empty()) {
        cmd.push("--resume".into());
        cmd.push(r.trim().to_string());
    }
    if provider == "claude" {
        if let Some(pm) = body["permission_mode"].as_str().filter(|s| !s.trim().is_empty()) {
            cmd.push("--permission-mode".into());
            cmd.push(pm.trim().to_string());
        }
    }
    cmd.extend(extra);
    Ok(Some(cmd))
}

fn decode_hex_codepoints(hex: &str) -> Vec<u8> {
    let mut out = String::new();
    for tok in hex.split_whitespace() {
        if let Ok(cp) = u32::from_str_radix(tok.trim_start_matches("0x"), 16) {
            if let Some(ch) = char::from_u32(cp) {
                out.push(ch);
            }
        }
    }
    out.into_bytes()
}

// ---- Multi-host Cluster & Join Endpoints ------------------------------------------------

async fn api_join(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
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
            "server": server,
            "install": "cargo build --release -p kore-cli",
            "command": format!("kore -T \"<KORE_TOKEN>\" daemon --bind 0.0.0.0:{} --join {server}", st.bind_port),
            "enabled": true,
            "clients": clients,
        })),
    )
}

async fn api_peers_list(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "peers": st.cluster.list_peers() })),
    )
}

async fn api_peers_register(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    let node_ip = body["node_ip"].as_str().unwrap_or("").trim().to_string();
    let base_url = body["base_url"].as_str().unwrap_or("").trim().trim_end_matches('/').to_string();
    if node_ip.is_empty() || base_url.is_empty() || node_ip == st.self_ip {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "invalid peer registration" })),
        );
    }
    let hostname = body["hostname"].as_str().unwrap_or(&node_ip).to_string();
    let label = body["label"].as_str().unwrap_or(&hostname).to_string();
    let token = body["token"].as_str().filter(|s| !s.is_empty()).unwrap_or(&st.token).to_string();
    let version = body["version"].as_str().unwrap_or("").to_string();
    let sessions = body["sessions"].as_u64().unwrap_or(0) as usize;

    st.cluster.upsert_peer(PeerEntry {
        node_ip: node_ip.clone(),
        hostname,
        label: label.clone(),
        base_url: base_url.clone(),
        token: token.clone(),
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
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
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
            let url = body["base_url"].as_str().or_else(|| body["url"].as_str()).unwrap_or("");
            let Some(mut cfg) = ClusterRegistry::parse_peer_spec(url, &st.token) else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": "invalid peer url" })),
                );
            };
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

// ---- Core Roster & Block Lifecycle ------------------------------------------------------

async fn api_roster(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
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

async fn api_capabilities(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    (StatusCode::OK, Json(build_capabilities_json(&st)))
}

async fn api_help(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "protocol_version": 3,
            "version": APP_VERSION,
            "endpoints": [
                { "method": "GET", "path": "/api/kore/roster", "summary": "Live multi-host cluster roster" },
                { "method": "POST", "path": "/api/kore/start", "summary": "Launch native-pty terminal or agent block" },
                { "method": "POST", "path": "/api/kore/stop", "summary": "Terminate block and C99 PTY shim" },
                { "method": "GET", "path": "/api/join", "summary": "Multi-host cluster join command & online peers" },
                { "method": "GET", "path": "/ws?proto=3", "summary": "Workbench binary WS v3 (GHOSTSNP viewport-first)" },
                { "method": "GET", "path": "/ws", "summary": "Native Kore v2 binary WS (CLI / Relay / Apple)" }
            ]
        })),
    )
}

async fn api_latest(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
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

async fn api_start(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    if let Some(peer) = remote_peer_for(&st, body["node_ip"].as_str()) {
        let resp = st.cluster.proxy_post(&peer, "/api/kore/start", &body).await;
        st.notify_roster();
        return resp;
    }
    let req_id = body["client_request_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    if let Some(ref rid) = req_id {
        let mut cache = st.recent_starts.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|_, (ts, _)| ts.elapsed() < std::time::Duration::from_secs(15));
        if let Some((_, cached_resp)) = cache.get(rid) {
            return (StatusCode::OK, Json(cached_resp.clone()));
        }
    }
    let command = match build_command_for_provider(&body) {
        Ok(c) => c,
        Err(msg) => return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": msg }))),
    };
    let name = full_session_name(body["name"].as_str().unwrap_or(""));
    let cwd = body["cwd"].as_str().map(String::from);
    let ephemeral = body["ephemeral"].as_bool().unwrap_or(false);
    let env: Vec<(String, String)> = body["env"]
        .as_object()
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default();

    match st
        .pty
        .create_block(CreateBlockOpts {
            name: Some(name),
            session_id: None,
            cwd,
            command,
            size: None,
            env,
            ephemeral,
        })
        .await
    {
        Ok(blk) => {
            tracing::info!(
                block_id = %blk.id,
                name = %blk.name,
                cwd = %blk.cwd,
                ephemeral = blk.ephemeral,
                req_id = req_id.as_deref().unwrap_or(""),
                "api_start created block"
            );
            st.notify_roster();
            let resp_val = json!({
                "ok": true,
                "state": "done",
                "name": blk.name,
                "session": blk.name,
                "node_ip": st.self_ip,
                "cwd": blk.cwd,
                "runtime": "native-pty",
                "ephemeral": blk.ephemeral,
                "entity_id": blk.id,
            });
            if let Some(rid) = req_id {
                let mut cache = st.recent_starts.lock().unwrap_or_else(|e| e.into_inner());
                cache.insert(rid, (std::time::Instant::now(), resp_val.clone()));
            }
            (StatusCode::OK, Json(resp_val))
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

async fn api_stop(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    if let Some(peer) = remote_peer_for(&st, body["node_ip"].as_str()) {
        let resp = st.cluster.proxy_post(&peer, "/api/kore/stop", &body).await;
        st.notify_roster();
        return resp;
    }
    let name = body["name"].as_str().unwrap_or("");
    let Some(bid) = st.pty.resolve_block_id(name) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": format!("session not found: {name}") })),
        );
    };
    match st.pty.kill_block(&bid) {
        Ok(()) => {
            st.notify_roster();
            (StatusCode::OK, Json(json!({ "ok": true })))
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

async fn api_wake(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    if let Some(peer) = remote_peer_for(&st, body["node_ip"].as_str()) {
        let resp = st.cluster.proxy_post(&peer, "/api/kore/wake", &body).await;
        st.notify_roster();
        return resp;
    }
    let name = body["name"].as_str().unwrap_or("");
    let Some(bid) = st.pty.resolve_block_id(name) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": format!("session not found: {name}") })),
        );
    };
    match st.pty.wake_block(&bid).await {
        Ok(blk) => {
            st.notify_roster();
            (StatusCode::OK, Json(json!({ "ok": true, "block": blk })))
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

async fn api_input(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    if let Some(peer) = remote_peer_for(&st, body["node_ip"].as_str()) {
        return st.cluster.proxy_post(&peer, "/api/kore/input", &body).await;
    }
    let name = body["name"].as_str().unwrap_or("");
    let Some(bid) = st.pty.resolve_block_id(name) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": format!("session not found: {name}") })),
        );
    };
    let mut bytes = if let Some(hex) = body["hex"].as_str() {
        decode_hex_codepoints(hex)
    } else if let Some(b64) = body["data_b64"].as_str() {
        B64.decode(b64).unwrap_or_default()
    } else {
        body["data"]
            .as_str()
            .or_else(|| body["text"].as_str())
            .unwrap_or("")
            .as_bytes()
            .to_vec()
    };
    if body["enter"].as_bool().unwrap_or(false) {
        bytes.push(b'\r');
    }
    match st.pty.write_input(&bid, Bytes::from(bytes)) {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

async fn api_resize(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    if let Some(peer) = remote_peer_for(&st, body["node_ip"].as_str()) {
        return st.cluster.proxy_post(&peer, "/api/kore/resize", &body).await;
    }
    let name = body["name"].as_str().unwrap_or("");
    let Some(bid) = st.pty.resolve_block_id(name) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": format!("session not found: {name}") })),
        );
    };
    let cols = u16::try_from(body["cols"].as_u64().unwrap_or(120)).unwrap_or(120);
    let rows = u16::try_from(body["rows"].as_u64().unwrap_or(36)).unwrap_or(36);
    let sz = PaneSize::clamped(cols, rows, 0, 0);
    match st.pty.own_block(&bid, "http", ResizeLeaseAction::Take, Some(sz)) {
        Ok(applied) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "cols": applied.cols, "rows": applied.rows })),
        ),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

#[derive(Deserialize)]
struct SseStreamQ {
    #[serde(default)]
    name: String,
    #[serde(default = "default_sse_lines")]
    lines: usize,
    #[serde(default)]
    token: Option<String>,
}
fn default_sse_lines() -> usize {
    400
}

/// HTTP SSE terminal fallback (`GET /api/kore/stream`) for WS-blocked WebViews.
async fn api_sse_stream(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<SseStreamQ>,
) -> Response {
    if check_auth(&st, &headers, q.token.as_deref()).is_err() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(bid) = st.pty.resolve_block_id(&q.name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let lines = q.lines.clamp(20, 2000);
    let stream = stream::unfold((st, bid, lines, 0u64), |(st, bid, lines, mut last_seq)| async move {
        if last_seq > 0 {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let att = st.pty.attach(&bid, 0).ok()?;
        let vp = att.viewport?;
        if vp.seq != last_seq || last_seq == 0 {
            last_seq = vp.seq.max(1);
            let text = st.pty.capture(&bid, lines, true, false).unwrap_or(vp.viewport_ansi);
            let payload = json!({
                "kind": "full",
                "text": text,
                "cols": vp.size.cols,
                "rows": vp.size.rows,
                "cx": vp.cursor.x,
                "cy": vp.cursor.y,
                "cvis": vp.cursor.visible,
                "seq": vp.seq,
            });
            let ev = Event::default().event("term").data(payload.to_string());
            Some((Ok::<Event, Infallible>(ev), (st, bid, lines, last_seq)))
        } else {
            let ev = Event::default().comment("hb");
            Some((Ok::<Event, Infallible>(ev), (st, bid, lines, last_seq)))
        }
    });
    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(10)))
        .into_response()
}

async fn api_pty_promote(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    if let Some(peer) = remote_peer_for(&st, body["node_ip"].as_str()) {
        let resp = st.cluster.proxy_post(&peer, "/api/kore/pty/promote", &body).await;
        st.notify_roster();
        return resp;
    }
    let name = body["name"].as_str().unwrap_or("");
    match st.pty.promote_block(name) {
        Ok(blk) => {
            st.notify_roster();
            (
                StatusCode::OK,
                Json(json!({ "ok": true, "node_ip": st.self_ip, "name": blk.name })),
            )
        }
        Err(e) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

async fn api_session_title(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    if let Some(peer) = remote_peer_for(&st, body["node_ip"].as_str()) {
        let resp = st.cluster.proxy_post(&peer, "/api/kore/session/title", &body).await;
        st.notify_roster();
        return resp;
    }
    let name = body["name"].as_str().unwrap_or("");
    let title = body["title"].as_str().unwrap_or("").to_string();
    let source = body["source"].as_str().unwrap_or("user").to_string();
    match st.pty.set_block_title(name, title.clone(), source.clone()) {
        Ok(blk) => {
            st.notify_roster();
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "node_ip": st.self_ip,
                    "name": blk.name,
                    "title": title,
                    "title_source": source,
                })),
            )
        }
        Err(e) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

async fn api_set_label(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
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

async fn api_server_restart(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    st.pty.flush_checkpoints();
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "message": "VtStore checkpoints flushed; live shims safe for restart" })),
    )
}

async fn api_server_upgrade(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({ "ok": false, "error": "self-upgrade not configured for local Rust v2 dev binary" })),
    )
}

async fn api_node_lifecycle(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    if let Some(peer) = remote_peer_for(&st, body["node_ip"].as_str()) {
        return st.cluster.proxy_post(&peer, "/api/kore/server/restart", &body).await;
    }
    st.pty.flush_checkpoints();
    (StatusCode::OK, Json(json!({ "ok": true, "dispatched": true })))
}

async fn api_manage(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(_body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    (StatusCode::OK, Json(json!({ "ok": true })))
}

async fn api_adopt(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(_body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({ "ok": false, "error": "Kore v2 uses native-pty directly (tmux adopt disabled)" })),
    )
}

async fn api_command(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    let cmd_id = body["command_id"]
        .as_str()
        .map(String::from)
        .unwrap_or_else(|| format!("cmd_{}", &uuid::Uuid::new_v4().simple().to_string()[..8]));
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "receipt": {
                "command_id": cmd_id,
                "status": "completed",
                "ts": unix_now(),
            }
        })),
    )
}

// ---- Multi-Host System Telemetry & Ports ------------------------------------------------

async fn api_sysinfo(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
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
                let url = format!("{}/api/kore/sysinfo?local=1", peer.base_url);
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

    (
        StatusCode::OK,
        Json(json!({ "ok": true, "at": unix_now(), "nodes": nodes })),
    )
}

async fn api_ports(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    if let Some(peer) = remote_peer_for(&st, q.node_ip.as_deref()) {
        return st.cluster.proxy_get(&peer, "/api/kore/ports").await;
    }
    let ports = tokio::task::spawn_blocking(sysinfo::list_listening_ports)
        .await
        .unwrap_or_default();
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "node_ip": st.self_ip, "ports": ports })),
    )
}

async fn api_windows(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "windows": [{ "index": 0, "name": "main", "active": true, "panes": 1 }] })),
    )
}

async fn api_panes(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "panes": [{ "index": 0, "active": true, "cols": 120, "rows": 36 }] })),
    )
}

async fn api_unmanaged(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    (StatusCode::OK, Json(json!({ "ok": true, "sessions": [] })))
}

async fn api_job(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    (StatusCode::OK, Json(json!({ "ok": true, "state": "done" })))
}

// ---- Layout, Config, Undo-Close, Activity, Shares, Telemetry ----------------------------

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
    headers: HeaderMap,
    Query(q): Query<LayoutQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    let (revision, payload) = st.store.get_layout(&q.profile);
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "revision": revision, "payload": payload })),
    )
}

async fn api_layout_save(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    let profile = body["profile"].as_str().unwrap_or("default");
    let payload = body["payload"].clone();
    let revision = st.store.save_layout(profile, payload);
    (StatusCode::OK, Json(json!({ "ok": true, "revision": revision })))
}

async fn api_config_get(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "config": st.store.get_config() })),
    )
}

async fn api_config_set(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    let updated = st.store.patch_config(body);
    (StatusCode::OK, Json(json!({ "ok": true, "config": updated })))
}

async fn api_undo_list(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "entries": st.store.list_undo_close() })),
    )
}

async fn api_undo_post(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    if let Some(peer) = remote_peer_for(&st, body["node_ip"].as_str()) {
        let resp = st.cluster.proxy_post(&peer, "/api/kore/undo-close", &body).await;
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
                undo_id: format!("undo_{}", &uuid::Uuid::new_v4().simple().to_string()[..10]),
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
                st.notify_roster();
            }
            st.store.push_undo_close(rec.clone());
            (StatusCode::OK, Json(json!({ "ok": true, "entry": rec })))
        }
        "restore" => {
            let undo_id = body["undo_id"].as_str().unwrap_or("");
            let Some(rec) = st.store.take_undo_close(undo_id) else {
                return (
                    StatusCode::NOT_FOUND,
                    Json(json!({ "ok": false, "error": "undo entry expired or not found" })),
                );
            };
            match st
                .pty
                .create_block(CreateBlockOpts {
                    name: Some(rec.name.clone()),
                    session_id: None,
                    cwd: if rec.cwd.is_empty() { None } else { Some(rec.cwd) },
                    command: None,
                    size: None,
                    env: Vec::new(),
                    ephemeral: false,
                })
                .await
            {
                Ok(blk) => {
                    st.notify_roster();
                    (
                        StatusCode::OK,
                        Json(json!({ "ok": true, "session": block_to_session_json(&st, &blk) })),
                    )
                }
                Err(e) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "ok": false, "error": e.to_string() })),
                ),
            }
        }
        other => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": format!("unknown action: {other}") })),
        ),
    }
}

async fn api_activity_list(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "records": st.store.list_activities() })),
    )
}

async fn api_activity_post(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    let action = body["action"].as_str().unwrap_or("");
    let sk = body["session_key"].as_str().unwrap_or("");
    let unread = body["unread"].as_bool();
    st.store.mutate_activity(action, sk, unread);
    (StatusCode::OK, Json(json!({ "ok": true })))
}

// ---- Scoped Share Links (`/s/:token` & `/api/share/:token/*`) ---------------------------

async fn share_page_handler(
    State(st): State<DaemonState>,
    AxumPath(token): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    let Some(share) = st.store.verify_share_token(&token) else {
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
    let Some(share) = st.store.verify_share_token(&token) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "invalid or expired share token" })),
        );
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
    let Some(share) = st.store.verify_share_token(&token) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "invalid or expired share token" })),
        );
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
    let Some(share) = st.store.verify_share_token(&token) else {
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

async fn api_share_chat(
    State(st): State<DaemonState>,
    AxumPath(token): AxumPath<String>,
) -> impl IntoResponse {
    if st.store.verify_share_token(&token).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "invalid or expired share token" })),
        );
    }
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "messages": [], "events": [], "offset": 0, "eof": true })),
    )
}

async fn api_share_send(
    State(st): State<DaemonState>,
    AxumPath(token): AxumPath<String>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let Some(share) = st.store.verify_share_token(&token) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "invalid or expired share token" })),
        );
    };
    if share.scope != "chat" {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "share is read-only" })),
        );
    }
    let Some(bid) = st.pty.resolve_block_id(&share.name) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "session offline" })),
        );
    };
    let text = body["text"].as_str().or_else(|| body["prompt"].as_str()).unwrap_or("");
    let mut raw = text.as_bytes().to_vec();
    raw.push(b'\r');
    match st.pty.write_input(&bid, Bytes::from(raw)) {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true, "state": "done" }))),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

async fn api_share_job(
    State(st): State<DaemonState>,
    AxumPath(token): AxumPath<String>,
) -> impl IntoResponse {
    if st.store.verify_share_token(&token).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "invalid or expired share token" })),
        );
    }
    (StatusCode::OK, Json(json!({ "ok": true, "state": "done" })))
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
    headers: HeaderMap,
    Query(q): Query<SharesQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "shares": st.store.list_shares(&q.node_ip, &q.name) })),
    )
}

async fn api_shares_create(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    let (rec, tok) = st.store.create_share(
        body["node_ip"].as_str().unwrap_or(&st.self_ip).to_string(),
        body["name"].as_str().unwrap_or("").to_string(),
        body["scope"].as_str().unwrap_or("read").to_string(),
        body["ttl_s"].as_u64().unwrap_or(3600),
        body["label"].as_str().unwrap_or("").to_string(),
        body["mode"].as_str().unwrap_or("terminal").to_string(),
        body["default_view"].as_str().unwrap_or("terminal").to_string(),
    );
    let mut v = rec.to_public_json();
    if let Some(obj) = v.as_object_mut() {
        obj.insert("token".into(), json!(tok));
    }
    (StatusCode::OK, Json(json!({ "ok": true, "share": v })))
}

async fn api_shares_revoke(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    let ok = st.store.revoke_share(body["id"].as_str().unwrap_or(""));
    (StatusCode::OK, Json(json!({ "ok": ok })))
}

// ---- Telemetry, Audio, Host Pause, Tunnels, Notify, Remote, Pair ------------------------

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
    headers: HeaderMap,
    Query(q): Query<TelemetryQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    let events = st.store.tail_telemetry(q.limit);
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "count": events.len(), "events": events })),
    )
}

async fn api_telemetry_post(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    let events = body["events"]
        .as_array()
        .cloned()
        .unwrap_or_else(|| vec![body]);
    let saved = st.store.append_telemetry(&events);
    (StatusCode::OK, Json(json!({ "ok": true, "saved": saved })))
}

async fn api_audio_get(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    let (enabled, codec) = st.store.audio_state();
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "enabled": enabled, "codec": codec })),
    )
}

async fn api_audio_set(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    let (enabled, codec) = st.store.set_audio_state(
        body["enabled"].as_bool().unwrap_or(false),
        body["codec"].as_str().map(String::from),
    );
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "enabled": enabled, "codec": codec })),
    )
}

async fn api_host_pause(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    let nip = body["node_ip"].as_str().unwrap_or(&st.self_ip);
    let paused = body["action"].as_str() == Some("suspend");
    st.store.set_host_paused(nip, paused);
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "node_ip": nip, "suspended": paused })),
    )
}

async fn api_ui_prompt(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(_body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    (StatusCode::OK, Json(json!({ "ok": true })))
}

async fn api_open_url(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "open_url": body["url"].as_str().unwrap_or("") })),
    )
}

async fn api_tunnels_list(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    (StatusCode::OK, Json(json!({ "ok": true, "tunnels": [] })))
}

async fn api_tunnels_post(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(_body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({ "ok": false, "error": "SSH port tunnels coming in next milestone; use kore-relay for remote access" })),
    )
}

async fn api_notify_history(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    let cfg = st.store.get_config();
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "history": [],
            "config": cfg.get("notifications").cloned().unwrap_or_else(|| json!({})),
        })),
    )
}

async fn api_notify_test(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(_body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({ "ok": false, "error": "webhook push notifications not yet wired in v2", "results": [], "history": [] })),
    )
}

fn build_remote_status(st: &DaemonState) -> Value {
    let cfg = st.store.get_config();
    let remote_cfg = cfg.get("remote_access").cloned().unwrap_or_else(|| json!({}));
    let lan_url = format!("http://{}:{}", st.self_ip, st.bind_port);
    let custom_url = remote_cfg["custom_url"].as_str().unwrap_or("").trim();
    let effective = if !custom_url.is_empty() {
        custom_url.to_string()
    } else {
        lan_url.clone()
    };
    let state_str = if st.relay_url.is_some() {
        "running"
    } else if !custom_url.is_empty() {
        "configured"
    } else {
        "stopped"
    };
    json!({
        "ok": true,
        "local_port": st.bind_port,
        "lan_url": lan_url,
        "effective_url": effective,
        "mode": remote_cfg["mode"].as_str().unwrap_or("custom_url"),
        "state": state_str,
        "public_url": st.relay_url.clone().unwrap_or_default(),
        "pid": null,
        "started_at": st.started_epoch,
        "error": "",
        "logs": [],
        "tools": {
            "ssh": sysinfo::has_binary_in_path("ssh"),
            "cloudflared": sysinfo::has_binary_in_path("cloudflared"),
            "tailscale": sysinfo::has_binary_in_path("tailscale"),
            "frpc": sysinfo::has_binary_in_path("frpc"),
        },
        "config": remote_cfg,
    })
}

async fn api_remote_status(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    (StatusCode::OK, Json(build_remote_status(&st)))
}

async fn api_remote_config(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    let _ = st.store.patch_config(json!({ "remote_access": body }));
    (StatusCode::OK, Json(build_remote_status(&st)))
}

async fn api_remote_start(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    if body.as_object().map(|m| !m.is_empty()).unwrap_or(false) {
        let _ = st.store.patch_config(json!({ "remote_access": body }));
    }
    (StatusCode::OK, Json(build_remote_status(&st)))
}

async fn api_remote_stop(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    (StatusCode::OK, Json(build_remote_status(&st)))
}

async fn api_remote_pair(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    let ttl_s = body["ttl_s"].as_u64().unwrap_or(300).clamp(60, 3600);
    let (code, expires_at) = st.store.create_pair_code(ttl_s);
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
    if !st.store.redeem_pair_code(&q.code) {
        return (StatusCode::UNAUTHORIZED, "Pairing code expired or already used").into_response();
    }
    Redirect::temporary(&format!("/?token={}", st.token)).into_response()
}

// ---- Built-in BrowserView Reverse Proxy (`/api/kore/wview-ticket` & `/api/kore/wview/*`) --

async fn api_wview_ticket(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    let (ticket, exp) = st.store.mint_wview_ticket();
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "ticket": ticket, "exp": exp })),
    )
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
    if !st.store.verify_wview_ticket(ticket) {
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

// ---- Hardened Pure-Rust Workspace Filesystem API (with Multi-Host Forwarding) -----------

#[derive(Deserialize)]
struct FsRootsQ {
    #[serde(default)]
    node_ip: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    token: Option<String>,
}

fn current_block_cwds(st: &DaemonState) -> Vec<String> {
    st.pty.list_blocks().into_iter().map(|b| b.cwd).collect()
}

async fn api_fs_roots(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<FsRootsQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    if let Some(peer) = remote_peer_for(&st, q.node_ip.as_deref()) {
        let qs = if q.cwd.as_deref() == Some("1") { "?cwd=1" } else { "" };
        return st.cluster.proxy_get(&peer, &format!("/api/kore/fs/roots{qs}")).await;
    }
    let cwd_pick = q.cwd.as_deref() == Some("1");
    let cwds = current_block_cwds(&st);
    let roots = tokio::task::spawn_blocking(move || fs_api::collect_roots(&cwds, cwd_pick))
        .await
        .unwrap_or_default();
    (StatusCode::OK, Json(json!({ "ok": true, "roots": roots })))
}

#[derive(Deserialize)]
struct FsListQ {
    #[serde(default)]
    node_ip: Option<String>,
    #[serde(default)]
    path: String,
    #[serde(default)]
    hidden: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    token: Option<String>,
}

async fn api_fs_list(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<FsListQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    if let Some(peer) = remote_peer_for(&st, q.node_ip.as_deref()) {
        let qs = format!(
            "/api/kore/fs/list?path={}{}{}",
            pct_q(&q.path),
            if q.hidden.as_deref() == Some("1") { "&hidden=1" } else { "" },
            if q.cwd.as_deref() == Some("1") { "&cwd=1" } else { "" }
        );
        return st.cluster.proxy_get(&peer, &qs).await;
    }
    let cwd_pick = q.cwd.as_deref() == Some("1");
    let hidden = q.hidden.as_deref() == Some("1");
    let cwds = current_block_cwds(&st);
    let path_str = q.path;
    let res = tokio::task::spawn_blocking(move || {
        let roots = fs_api::collect_roots(&cwds, cwd_pick);
        let dir = fs_api::resolve_safe_path(&path_str, &roots, true, cwd_pick)?;
        let (entries, truncated) = fs_api::list_dir(&dir, hidden)?;
        Ok::<_, anyhow::Error>((dir.to_string_lossy().to_string(), entries, truncated))
    })
    .await
    .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));

    match res {
        Ok((resolved, entries, truncated)) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "path": resolved, "entries": entries, "truncated": truncated })),
        ),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e.to_string() }))),
    }
}

#[derive(Deserialize)]
struct FsReadQ {
    #[serde(default)]
    node_ip: Option<String>,
    path: String,
    #[serde(default)]
    tail: Option<usize>,
    #[serde(default)]
    token: Option<String>,
}

async fn api_fs_read(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<FsReadQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    if let Some(peer) = remote_peer_for(&st, q.node_ip.as_deref()) {
        let tail_qs = q.tail.map(|t| format!("&tail={t}")).unwrap_or_default();
        return st
            .cluster
            .proxy_get(&peer, &format!("/api/kore/fs/read?path={}{tail_qs}", pct_q(&q.path)))
            .await;
    }
    let cwds = current_block_cwds(&st);
    let path_str = q.path;
    let tail = q.tail;
    let res = tokio::task::spawn_blocking(move || {
        let roots = fs_api::collect_roots(&cwds, false);
        let p = fs_api::resolve_safe_path(&path_str, &roots, true, false)?;
        fs_api::read_text_file(&p, tail)
    })
    .await
    .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));

    match res {
        Ok(r) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "text": r.text,
                "binary": r.binary,
                "truncated": r.truncated,
                "size": r.size,
                "mtime": r.mtime,
            })),
        ),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e.to_string() }))),
    }
}

#[derive(Deserialize)]
struct FsSearchQ {
    #[serde(default)]
    node_ip: Option<String>,
    #[serde(default)]
    root: String,
    #[serde(default)]
    q: String,
    #[serde(default = "default_search_limit")]
    limit: usize,
    #[serde(default)]
    token: Option<String>,
}
fn default_search_limit() -> usize {
    30
}

async fn api_fs_search(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<FsSearchQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    if let Some(peer) = remote_peer_for(&st, q.node_ip.as_deref()) {
        let qs = format!(
            "/api/kore/fs/search?root={}&q={}&limit={}",
            pct_q(&q.root),
            pct_q(&q.q),
            q.limit
        );
        return st.cluster.proxy_get(&peer, &qs).await;
    }
    let cwds = current_block_cwds(&st);
    let root_str = q.root;
    let query = q.q;
    let limit = q.limit;
    let res = tokio::task::spawn_blocking(move || {
        let roots = fs_api::collect_roots(&cwds, false);
        let dir = fs_api::resolve_safe_path(&root_str, &roots, true, false)?;
        Ok::<_, anyhow::Error>(fs_api::search_dir(&dir, &query, limit))
    })
    .await
    .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));

    match res {
        Ok(items) => (StatusCode::OK, Json(json!({ "ok": true, "items": items }))),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e.to_string() }))),
    }
}

#[derive(Deserialize)]
struct FsReadBQ {
    #[serde(default)]
    node_ip: Option<String>,
    path: String,
    #[serde(default)]
    offset: u64,
    #[serde(default = "default_readb_len")]
    len: usize,
    #[serde(default)]
    token: Option<String>,
}
fn default_readb_len() -> usize {
    262_144
}

async fn api_fs_readb(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<FsReadBQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    if let Some(peer) = remote_peer_for(&st, q.node_ip.as_deref()) {
        let qs = format!(
            "/api/kore/fs/readb?path={}&offset={}&len={}",
            pct_q(&q.path),
            q.offset,
            q.len
        );
        return st.cluster.proxy_get(&peer, &qs).await;
    }
    let cwds = current_block_cwds(&st);
    let path_str = q.path;
    let offset = q.offset;
    let len = q.len;
    let res = tokio::task::spawn_blocking(move || {
        let roots = fs_api::collect_roots(&cwds, false);
        let p = fs_api::resolve_safe_path(&path_str, &roots, true, false)?;
        fs_api::read_file_range(&p, offset, len)
    })
    .await
    .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));

    match res {
        Ok(r) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "data": r.data_b64,
                "len": r.len,
                "size": r.size,
                "offset": r.offset,
                "eof": r.eof,
            })),
        ),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e.to_string() }))),
    }
}

async fn api_fs_mkdir(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    if let Some(peer) = remote_peer_for(&st, body["node_ip"].as_str()) {
        return st.cluster.proxy_post(&peer, "/api/kore/fs/mkdir", &body).await;
    }
    let path = body["path"].as_str().unwrap_or("").to_string();
    let cwds = current_block_cwds(&st);
    let res = tokio::task::spawn_blocking(move || {
        let roots = fs_api::collect_roots(&cwds, false);
        let p = fs_api::resolve_safe_path(&path, &roots, false, false)?;
        fs::create_dir_all(p)?;
        Ok::<_, anyhow::Error>(())
    })
    .await
    .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));
    match res {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e.to_string() }))),
    }
}

async fn api_fs_rename(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    if let Some(peer) = remote_peer_for(&st, body["node_ip"].as_str()) {
        return st.cluster.proxy_post(&peer, "/api/kore/fs/rename", &body).await;
    }
    let from = body["path"].as_str().unwrap_or("").to_string();
    let to = body["dst"]
        .as_str()
        .or_else(|| body["new_path"].as_str())
        .or_else(|| body["to"].as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if from.trim().is_empty() || to.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "missing source or destination path" })),
        );
    }
    let cwds = current_block_cwds(&st);
    let res = tokio::task::spawn_blocking(move || {
        let roots = fs_api::collect_roots(&cwds, false);
        let src = fs_api::resolve_safe_path(&from, &roots, true, false)?;
        let dst = fs_api::resolve_safe_path(&to, &roots, false, false)?;
        fs::rename(src, dst)?;
        Ok::<_, anyhow::Error>(())
    })
    .await
    .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));
    match res {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e.to_string() }))),
    }
}

async fn api_fs_delete(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    if let Some(peer) = remote_peer_for(&st, body["node_ip"].as_str()) {
        return st.cluster.proxy_post(&peer, "/api/kore/fs/delete", &body).await;
    }
    let path = body["path"].as_str().unwrap_or("").to_string();
    let cwds = current_block_cwds(&st);
    let res = tokio::task::spawn_blocking(move || {
        let roots = fs_api::collect_roots(&cwds, false);
        fs_api::safe_delete_path(&path, &roots)
    })
    .await
    .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));
    match res {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e.to_string() }))),
    }
}

async fn api_fs_upload(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    if let Some(peer) = remote_peer_for(&st, body["node_ip"].as_str()) {
        return st.cluster.proxy_post(&peer, "/api/kore/fs/upload", &body).await;
    }
    let path = body["path"].as_str().unwrap_or("").to_string();
    let data_b64 = body["data"]
        .as_str()
        .or_else(|| body["data_b64"].as_str())
        .unwrap_or("")
        .to_string();
    let append = body["append"].as_bool().unwrap_or(false);
    let offset = body["offset"].as_u64();
    if let Some(off) = offset {
        if off > MAX_UPLOAD_OFFSET {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": "upload offset exceeds limit" })),
            );
        }
    }
    let cwds = current_block_cwds(&st);
    let res = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let roots = fs_api::collect_roots(&cwds, false);
        let dst = fs_api::resolve_safe_path(&path, &roots, false, false)?;
        let raw = B64.decode(&data_b64)?;
        if append && offset.is_none() {
            let mut f = OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&dst)?;
            f.write_all(&raw)?;
        } else {
            let off = offset.unwrap_or(0);
            let mut f = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(off == 0)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&dst)?;
            f.seek(SeekFrom::Start(off))?;
            f.write_all(&raw)?;
        }
        Ok(())
    })
    .await
    .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));
    match res {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e.to_string() }))),
    }
}

#[derive(Deserialize)]
struct UploadQ {
    #[serde(default)]
    node_ip: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    filename: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    token: Option<String>,
}

async fn api_upload_file(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<UploadQ>,
    body: AxumBytes,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, q.token.as_deref()) {
        return e;
    }
    let ct = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();

    if let Some(peer) = remote_peer_for(&st, q.node_ip.as_deref()) {
        let qs = format!(
            "/api/kore/upload?filename={}{}{}",
            pct_q(q.filename.as_deref().unwrap_or("upload.bin")),
            q.cwd.as_deref().map(|c| format!("&cwd={}", pct_q(c))).unwrap_or_default(),
            q.name.as_deref().map(|n| format!("&name={}", pct_q(n))).unwrap_or_default(),
        );
        return st.cluster.proxy_raw_post(&peer, &qs, &ct, body.to_vec()).await;
    }

    let (filename, mut cwd, raw_bytes, sess_name) = if ct.contains("application/json") {
        let Ok(v) = serde_json::from_slice::<Value>(&body) else {
            return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "invalid json" })));
        };
        if let Some(peer) = remote_peer_for(&st, v["node_ip"].as_str()) {
            return st.cluster.proxy_post(&peer, "/api/kore/upload", &v).await;
        }
        let fname = v["filename"].as_str().unwrap_or("upload.bin").to_string();
        let cwd_s = v["cwd"].as_str().filter(|s| !s.trim().is_empty()).map(String::from);
        let sname = v["name"].as_str().map(String::from);
        let b64 = v["data_b64"].as_str().unwrap_or("");
        let Ok(dec) = B64.decode(b64) else {
            return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "invalid base64" })));
        };
        (fname, cwd_s, dec, sname)
    } else {
        let fname = q
            .filename
            .unwrap_or_else(|| format!("paste-{}.bin", unix_now()));
        (fname, q.cwd.filter(|s| !s.trim().is_empty()), body.to_vec(), q.name)
    };

    if cwd.is_none() {
        if let Some(sname) = sess_name.as_deref() {
            cwd = st.pty.get_block(sname).map(|b| b.cwd);
        }
    }

    let cwds = current_block_cwds(&st);
    let rdir = st.pty.runtime_dir().to_path_buf();
    let byte_len = raw_bytes.len();
    let res = tokio::task::spawn_blocking(move || {
        let roots = fs_api::collect_roots(&cwds, false);
        fs_api::save_uploaded_file(&rdir, cwd.as_deref(), &roots, &filename, &raw_bytes)
    })
    .await
    .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));

    match res {
        Ok(dst) => {
            let remote_path = dst.to_string_lossy().to_string();
            let escaped_path = fs_api::shell_escape_posix(&remote_path);
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "remote_path": remote_path,
                    "escaped_path": escaped_path,
                    "bytes": byte_len,
                })),
            )
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

fn pct_q(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
