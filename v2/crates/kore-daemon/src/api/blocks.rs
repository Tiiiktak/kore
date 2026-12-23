//! Terminal block lifecycle REST endpoints (`/api/v2/blocks*`).

use std::time::{Duration, Instant};

use axum::extract::{Extension, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use bytes::Bytes;
use kore_proto::model::PaneSize;
use kore_proto::wire::ResizeLeaseAction;
use kore_pty::{CreateBlockOpts, ResolveBlockError};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::api::{check_auth, parse_bool_q, pct_q, resolve_remote_peer_owner, TokenQ, PREFIX};
use crate::server::{DaemonState, IsLocalUds};
use crate::share_store::unix_now;
use crate::state_store::UndoCloseRecord;
use crate::ws::BroadcastEvent;

pub fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/api/v2/blocks", get(api_list_blocks).post(api_create_block))
        .route("/api/v2/blocks/:id", get(api_get_block).delete(api_delete_block))
        .route("/api/v2/blocks/:id/program-status", get(api_block_program_status))
        .route("/api/v2/blocks/:id/program-resume", get(api_block_program_resume))
        .route("/api/v2/blocks/kill", post(api_kill_block))
        .route("/api/v2/blocks/wake", post(api_wake_block))
        .route("/api/v2/blocks/promote", post(api_promote_block))
        .route("/api/v2/blocks/title", post(api_set_title))
        .route("/api/v2/blocks/input", post(api_input_block))
        .route("/api/v2/blocks/resize", post(api_resize_block))
        .route("/api/v2/blocks/capture", get(api_capture_block))
}

pub(crate) fn resolve_block_or_err(
    st: &DaemonState,
    query: &str,
) -> Result<String, (StatusCode, Json<Value>)> {
    st.pty.resolve_block_id_checked(query).map_err(|err| match err {
        ResolveBlockError::NotFound(_) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "code": "not_found", "error": err.to_string() })),
        ),
        ResolveBlockError::Ambiguous { ref candidates, .. } => {
            let cand_json: Vec<Value> = candidates
                .iter()
                .map(|c| json!({ "id": c.id, "name": c.name }))
                .collect();
            (
                StatusCode::CONFLICT,
                Json(json!({
                    "ok": false,
                    "code": "ambiguous",
                    "error": err.to_string(),
                    "candidates": cand_json,
                })),
            )
        }
    })
}

pub(crate) fn parse_and_validate_env(
    val: &Value,
) -> Result<Vec<(String, String)>, (StatusCode, Json<Value>)> {
    if val.is_null() {
        return Ok(Vec::new());
    }
    let Some(obj) = val.as_object() else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "code": "bad_request", "error": "env must be a JSON object" })),
        ));
    };
    let mut pairs = Vec::with_capacity(obj.len());
    for (k, v) in obj {
        let Some(s) = v.as_str() else {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "code": "bad_request", "error": format!("env value for {k:?} must be a string") })),
            ));
        };
        if let Err(msg) = kore_pty::manager::validate_user_env_pair(k, s) {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "code": "bad_request", "error": msg })),
            ));
        }
        pairs.push((k.clone(), s.to_string()));
    }
    Ok(pairs)
}

async fn api_get_block(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) { return e; }
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), q.node_ip.as_deref()) {
        Ok(Some(peer)) => {
            let path = format!("/api/v2/blocks/{}", pct_q(&id));
            return st.cluster.proxy_get(&peer, &path).await;
        }
        Err(e) => return e,
        Ok(None) => {}
    }
    let bid = match resolve_block_or_err(&st, &id) {
        Ok(b) => b,
        Err(e) => return e,
    };
    let Some(block) = st.pty.get_block(&bid) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "code": "not_found", "error": format!("block target \"{id}\" not found") })),
        );
    };
    (StatusCode::OK, Json(json!({ "ok": true, "block": block })))
}

pub(crate) fn full_session_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        format!("{PREFIX}t-{}", &Uuid::new_v4().simple().to_string()[..8])
    } else if trimmed.starts_with(PREFIX) {
        trimmed.to_string()
    } else {
        format!("{PREFIX}{trimmed}")
    }
}

fn block_name_arg(body: &Value) -> &str {
    body["name"]
        .as_str()
        .or_else(|| body["block_id"].as_str())
        .or_else(|| body["id"].as_str())
        .unwrap_or("")
}

fn build_command(body: &Value) -> Result<Option<Vec<String>>, String> {
    if let Some(arr) = body["command"].as_array() {
        let cmd: Vec<String> = arr
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .filter(|s| !s.is_empty())
            .collect();
        if !cmd.is_empty() {
            return Ok(Some(cmd));
        }
    }
    let provider = body["provider"].as_str().unwrap_or("shell").trim();
    let binary = body["binary"].as_str().map(str::trim).filter(|s| !s.is_empty());
    let extra: Vec<String> = body["extra_args"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
        .unwrap_or_default();

    if provider == "shell" && binary.is_none() && extra.is_empty() {
        return Ok(None);
    }
    let bin = match binary {
        Some(b) => b.to_string(),
        None => match provider {
            "claude" => "claude".into(),
            "codex" => "codex".into(),
            "agy" => "agy".into(),
            "gemini" => "gemini".into(),
            "acp" => return Err("ACP provider requires an explicit binary path".into()),
            _ => return Ok(None),
        },
    };
    let mut cmd = vec![bin];
    if let Some(m) = body["model"].as_str().filter(|s| !s.trim().is_empty()) {
        cmd.extend(["--model".into(), m.trim().to_string()]);
    }
    if let Some(r) = body["resume_id"].as_str().filter(|s| !s.trim().is_empty()) {
        cmd.extend(["--resume".into(), r.trim().to_string()]);
    }
    if provider == "claude" {
        if let Some(pm) = body["permission_mode"].as_str().filter(|s| !s.trim().is_empty()) {
            cmd.extend(["--permission-mode".into(), pm.trim().to_string()]);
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

async fn api_list_blocks(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) { return e; }
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), q.node_ip.as_deref()) {
        Ok(Some(peer)) => return st.cluster.proxy_get(&peer, "/api/v2/blocks").await,
        Err(e) => return e,
        Ok(None) => {}
    }
    (StatusCode::OK, Json(json!({ "ok": true, "host": st.host_info(), "blocks": st.pty.list_blocks() })))
}

async fn api_create_block(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) { return e; }
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), body["node_ip"].as_str()) {
        Ok(Some(peer)) => {
            let resp = st.cluster.proxy_post(&peer, "/api/v2/blocks", &body).await;
            st.notify_roster();
            return resp;
        }
        Ok(None) => {}
        Err(e) => return e,
    }

    let req_id = body["client_request_id"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    if let Some(ref rid) = req_id {
        let mut cache = st.recent_starts.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|_, (ts, _)| ts.elapsed() < Duration::from_secs(15));
        if let Some((_, cached)) = cache.get(rid) {
            return (StatusCode::OK, Json(cached.clone()));
        }
    }

    let command = match build_command(&body) {
        Ok(c) => c,
        Err(msg) => return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": msg }))),
    };
    let name = full_session_name(body["name"].as_str().unwrap_or(""));
    let cwd = body["cwd"].as_str().filter(|s| !s.trim().is_empty()).map(String::from);
    let ephemeral = body["ephemeral"].as_bool().unwrap_or(false);
    let size = body.get("size").and_then(|v| serde_json::from_value::<PaneSize>(v.clone()).ok());
    let env = match parse_and_validate_env(&body["env"]) {
        Ok(e) => e,
        Err(resp) => return resp,
    };

    let (block_id, session_id) = st.mint_local_block_ids();
    match st
        .pty
        .create_block(CreateBlockOpts {
            block_id,
            home_node_id: Some(st.identity.node_id.0.clone()),
            name: Some(name),
            session_id,
            cwd,
            command,
            size,
            env,
            ephemeral,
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
            if !blk.ephemeral {
                st.layout_ensure_leaf(&blk.id);
            }
            let resp_val = json!({
                "ok": true, "state": "done", "name": blk.name, "session": blk.name,
                "node_ip": st.self_ip, "cwd": blk.cwd, "runtime": "native-pty",
                "ephemeral": blk.ephemeral, "entity_id": blk.id, "block": blk,
            });
            if let Some(rid) = req_id {
                st.recent_starts
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(rid, (Instant::now(), resp_val.clone()));
            }
            let _ = st.broadcast_tx.send(BroadcastEvent::BlockLifecycle(json!({
                "t": "block_created", "node_ip": st.self_ip, "block": resp_val["block"],
            })));
            st.notify_roster();
            (StatusCode::OK, Json(resp_val))
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e.to_string() }))),
    }
}

/// Active-agent 2FA confirmation guard for legacy REST block kill/delete endpoints
/// (`DELETE /api/v2/blocks/:id` and `POST /api/v2/blocks/kill`). Prevents bypassing
/// the v2.1 `block.close` confirmation challenge via v2.0 REST endpoints.
fn check_rest_block_kill_2fa(
    st: &DaemonState,
    block_id: &str,
    headers: &HeaderMap,
    is_uds: IsLocalUds,
    q_token: Option<&str>,
) -> Result<(), (StatusCode, Json<Value>)> {
    let guard_enabled = std::env::var("KORE_PROTECT_DEFAULT_SESSION")
        .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"))
        .unwrap_or(true);
    if !guard_enabled {
        return Ok(());
    }
    let Some(pty_blk) = st.pty.get_block(block_id) else {
        return Ok(());
    };
    if pty_blk.ephemeral {
        return Ok(());
    }
    let Some(ag) = pty_blk.agent.as_ref() else {
        return Ok(());
    };
    if ag.provider.is_empty() || ag.provider == "shell" {
        return Ok(());
    }
    let auth = match crate::auth::authenticate_request(st, headers, is_uds, None, q_token) {
        Ok(a) => a,
        Err(_) => {
            return Err((
                StatusCode::UNAUTHORIZED,
                Json(json!({ "ok": false, "error": "unauthorized" })),
            ))
        }
    };
    let confirm_tok = headers
        .get("x-kore-confirm")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let confirmed = confirm_tok.is_some_and(|tok| {
        st.runtime
            .consume_confirmation(tok, &auth.identity, "block.close", block_id)
    });
    if confirmed {
        return Ok(());
    }
    let lbl = if !pty_blk.custom_title.is_empty() {
        pty_blk.custom_title.clone()
    } else {
        pty_blk.name.clone()
    };
    let agent_desc = format!(
        "{}:{}",
        ag.provider,
        if !ag.title.is_empty() {
            ag.title.as_str()
        } else {
            lbl.as_str()
        }
    );
    let summary = format!(
        "Closing block {lbl:?} ({block_id}) will terminate active agent {agent_desc}"
    );
    let challenge = st.runtime.issue_confirmation(
        &auth.identity,
        "block.close",
        block_id,
        lbl.clone(),
        1,
        vec![agent_desc],
        vec![format!("{lbl} ({block_id})")],
        summary.clone(),
    );
    let err = kore_proto::object_model::RpcError::confirmation_required(
        format!("confirmation required: {summary}"),
        challenge,
    );
    Err((StatusCode::CONFLICT, Json(json!({ "ok": false, "error": err }))))
}

async fn api_delete_block(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    peer_cred: Option<Extension<Option<crate::auth::UdsPeerCred>>>,
    remote: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) { return e; }
    let remote_addr = remote
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| if is_uds.0 { "uds".into() } else { "unknown".into() });
    let peer_pid = peer_cred.and_then(|e| e.0).and_then(|c| c.pid);
    let ua = headers.get("user-agent").and_then(|v| v.to_str().ok()).unwrap_or("");
    tracing::warn!(
        target = %id,
        node_ip = ?q.node_ip,
        remote_addr = %remote_addr,
        is_uds = is_uds.0,
        peer_pid = ?peer_pid,
        user_agent = %ua,
        "audit DELETE /api/v2/blocks/:id"
    );
    match crate::api::resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), q.node_ip.as_deref()) {
        Ok(Some(peer)) => {
            let confirm_hdr = headers.get("x-kore-confirm").and_then(|v| v.to_str().ok());
            let (status, Json(resp)) = st
                .cluster
                .proxy_delete_with_confirm(&peer, &format!("/api/v2/blocks/{}", pct_q(&id)), confirm_hdr)
                .await;
            if status.is_success() && resp["ok"] == true {
                st.layout_remove_leaf(&id);
                st.runtime.remove_remote_block(&kore_proto::object_model::BlockId::new(&id));
                st.notify_roster();
            }
            return (status, Json(resp));
        }
        Err(e) => return e,
        Ok(None) => {}
    }
    let resolved = match resolve_block_or_err(&st, &id) {
        Ok(b) => b,
        Err(e) => return e,
    };
    if let Err(e) = check_rest_block_kill_2fa(&st, &resolved, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let sess_name = st.pty.get_block(&resolved).map(|b| full_session_name(&b.name));
    match st.pty.kill_block_and_wait(&resolved).await {
        Ok(()) => {
            st.layout_remove_leaf(&resolved);
            if let Some(sn) = sess_name {
                if st.store.remove_activity_for_block(&st.self_ip, &sn) {
                    let _ = st.broadcast_tx.send(BroadcastEvent::Activity(json!({
                        "t": "activity",
                        "records": st.store.list_activities(),
                    })));
                }
            }
            let _ = st.broadcast_tx.send(BroadcastEvent::BlockLifecycle(json!({
                "t": "block_killed", "node_ip": st.self_ip, "block_id": resolved,
            })));
            st.notify_roster();
            (StatusCode::OK, Json(json!({ "ok": true })))
        }
        Err(e) => (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": e.to_string() }))),
    }
}

async fn api_kill_block(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    peer_cred: Option<Extension<Option<crate::auth::UdsPeerCred>>>,
    remote: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) { return e; }
    let remote_addr = remote
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| if is_uds.0 { "uds".into() } else { "unknown".into() });
    let peer_pid = peer_cred.and_then(|e| e.0).and_then(|c| c.pid);
    let ua = headers.get("user-agent").and_then(|v| v.to_str().ok()).unwrap_or("");
    tracing::warn!(
        target = %block_name_arg(&body),
        node_ip = ?body["node_ip"].as_str(),
        remote_addr = %remote_addr,
        is_uds = is_uds.0,
        peer_pid = ?peer_pid,
        user_agent = %ua,
        "audit POST /api/v2/blocks/kill"
    );
    match crate::api::resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), body["node_ip"].as_str()) {
        Ok(Some(peer)) => {
            let confirm_hdr = headers.get("x-kore-confirm").and_then(|v| v.to_str().ok());
            let (status, Json(resp)) = st
                .cluster
                .proxy_post_with_confirm(&peer, "/api/v2/blocks/kill", &body, confirm_hdr)
                .await;
            if status.is_success() && resp["ok"] == true {
                if let Some(bid) = resp["block_id"]
                    .as_str()
                    .or_else(|| resp["entity_id"].as_str())
                    .or_else(|| body["block_id"].as_str())
                    .or_else(|| body["name"].as_str())
                    .filter(|s| !s.is_empty())
                {
                    st.layout_remove_leaf(bid);
                    st.runtime.remove_remote_block(&kore_proto::object_model::BlockId::new(bid));
                }
            }
            st.notify_roster();
            return (status, Json(resp));
        }
        Ok(None) => {}
        Err(e) => return e,
    }
    let name = block_name_arg(&body);
    let bid = match resolve_block_or_err(&st, name) {
        Ok(b) => b,
        Err(e) => return e,
    };
    if let Err(e) = check_rest_block_kill_2fa(&st, &bid, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let skip_undo = body["skip_undo"].as_bool().unwrap_or(false);
    let now = unix_now();
    let undo_rec = if skip_undo {
        None
    } else {
        st.pty.get_block(&bid).filter(|blk| !blk.ephemeral).map(|blk| UndoCloseRecord {
            undo_id: format!("undo_{}", &Uuid::new_v4().simple().to_string()[..10]),
            node_ip: st.self_ip.clone(),
            name: blk.name.clone(),
            entity_id: blk.id.clone(),
            label: blk.title.clone(),
            provider: blk.agent.as_ref().map(|a| a.provider.clone()).unwrap_or_else(|| "shell".into()),
            cwd: blk.cwd.clone(),
            closed_at: now,
            expires_at: now + 60,
            undoable_for_secs: 60,
        })
    };
    let sess_name = st.pty.get_block(&bid).map(|b| full_session_name(&b.name));
    match st.pty.kill_block_and_wait(&bid).await {
        Ok(()) => {
            st.layout_remove_leaf(&bid);
            if let Some(sn) = sess_name {
                if st.store.remove_activity_for_block(&st.self_ip, &sn) {
                    let _ = st.broadcast_tx.send(BroadcastEvent::Activity(json!({
                        "t": "activity",
                        "records": st.store.list_activities(),
                    })));
                }
            }
            if let Some(rec) = undo_rec {
                st.store.push_undo_close(rec);
                let _ = st.broadcast_tx.send(BroadcastEvent::UndoClose(json!({
                    "t": "undo_close", "items": st.store.list_undo_close(),
                })));
            }
            let _ = st.broadcast_tx.send(BroadcastEvent::BlockLifecycle(json!({
                "t": "block_killed", "node_ip": st.self_ip, "block_id": bid,
            })));
            st.notify_roster();
            (StatusCode::OK, Json(json!({ "ok": true, "block_id": bid })))
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e.to_string() }))),
    }
}

async fn api_wake_block(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) { return e; }
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), body["node_ip"].as_str()) {
        Ok(Some(peer)) => {
            let resp = st.cluster.proxy_post(&peer, "/api/v2/blocks/wake", &body).await;
            st.notify_roster();
            return resp;
        }
        Err(e) => return e,
        Ok(None) => {}
    }
    let name = block_name_arg(&body);
    let bid = match resolve_block_or_err(&st, name) {
        Ok(b) => b,
        Err(e) => return e,
    };
    match st.pty.wake_block(&bid).await {
        Ok(blk) => {
            if !blk.ephemeral {
                st.layout_ensure_leaf(&blk.id);
            }
            let _ = st.broadcast_tx.send(BroadcastEvent::BlockLifecycle(json!({
                "t": "block_woken", "node_ip": st.self_ip, "block": blk,
            })));
            st.notify_roster();
            (StatusCode::OK, Json(json!({ "ok": true, "block": blk })))
        }
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e.to_string() }))),
    }
}

async fn api_promote_block(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) { return e; }
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), body["node_ip"].as_str()) {
        Ok(Some(peer)) => {
            let resp = st.cluster.proxy_post(&peer, "/api/v2/blocks/promote", &body).await;
            st.notify_roster();
            return resp;
        }
        Err(e) => return e,
        Ok(None) => {}
    }
    let name = block_name_arg(&body);
    let bid = match resolve_block_or_err(&st, name) {
        Ok(b) => b,
        Err(e) => return e,
    };
    let was_ephemeral = st
        .pty
        .get_block(&bid)
        .map(|b| b.ephemeral)
        .unwrap_or(true);
    match st.pty.set_ephemeral(&bid, false) {
        Ok(blk) => {
            if let Err(e) = st.model_register_local_block_async(blk.clone()).await {
                // Roll back the PTY ephemeral flag & checkpoint on store write failure (N4).
                if was_ephemeral {
                    let _ = st.pty.set_ephemeral(&bid, true);
                }
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "ok": false, "error": format!("persist object_model: {e}") })),
                );
            }
            st.notify_roster();
            (StatusCode::OK, Json(json!({ "ok": true, "node_ip": st.self_ip, "name": blk.name, "ephemeral": blk.ephemeral, "block": blk })))
        }
        Err(e) => (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": e.to_string() }))),
    }
}

async fn api_set_title(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) { return e; }
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), body["node_ip"].as_str()) {
        Ok(Some(peer)) => {
            let resp = st.cluster.proxy_post(&peer, "/api/v2/blocks/title", &body).await;
            st.notify_roster();
            return resp;
        }
        Err(e) => return e,
        Ok(None) => {}
    }
    let name = block_name_arg(&body);
    let bid = match resolve_block_or_err(&st, name) {
        Ok(b) => b,
        Err(e) => return e,
    };
    let title = body["title"].as_str().unwrap_or("").to_string();
    let source = body["source"].as_str().unwrap_or("user").to_string();
    match st.pty.set_block_title(&bid, title.clone(), source.clone()) {
        Ok(blk) => {
            st.notify_roster();
            (StatusCode::OK, Json(json!({ "ok": true, "node_ip": st.self_ip, "name": blk.name, "title": title, "title_source": source })))
        }
        Err(e) => (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": e.to_string() }))),
    }
}

async fn api_input_block(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) { return e; }
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), body["node_ip"].as_str()) {
        Ok(Some(peer)) => return st.cluster.proxy_post(&peer, "/api/v2/blocks/input", &body).await,
        Err(e) => return e,
        Ok(None) => {}
    }
    let name = block_name_arg(&body);
    let bid = match resolve_block_or_err(&st, name) {
        Ok(b) => b,
        Err(e) => return e,
    };
    let mut bytes = if let Some(hex) = body["hex"].as_str() {
        decode_hex_codepoints(hex)
    } else if let Some(b64) = body["data_b64"].as_str() {
        B64.decode(b64).unwrap_or_default()
    } else {
        body["data"].as_str().or_else(|| body["text"].as_str()).unwrap_or("").as_bytes().to_vec()
    };
    if body["enter"].as_bool().unwrap_or(false) {
        bytes.push(b'\r');
    }
    // Timeout wraps ONLY cancel-safe `enqueue_input` (F4): HTTP 200 means the bytes
    // were accepted into the block's bounded input queue and will be written in order
    // unless the block exits/is killed; HTTP 504 means nothing was queued and retrying
    // will not duplicate input.
    match tokio::time::timeout(
        std::time::Duration::from_secs(30),
        st.pty.enqueue_input(&bid, Bytes::from(bytes)),
    )
    .await
    {
        Ok(Ok(_pending)) => (StatusCode::OK, Json(json!({ "ok": true }))),
        Ok(Err(e)) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e.to_string() }))),
        Err(_) => (
            StatusCode::GATEWAY_TIMEOUT,
            Json(json!({ "ok": false, "error": "timed out waiting for PTY input queue" })),
        ),
    }
}

async fn api_resize_block(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) { return e; }
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), body["node_ip"].as_str()) {
        Ok(Some(peer)) => return st.cluster.proxy_post(&peer, "/api/v2/blocks/resize", &body).await,
        Err(e) => return e,
        Ok(None) => {}
    }
    let name = block_name_arg(&body);
    let bid = match resolve_block_or_err(&st, name) {
        Ok(b) => b,
        Err(e) => return e,
    };
    let cols = u16::try_from(body["cols"].as_u64().unwrap_or(120)).unwrap_or(120);
    let rows = u16::try_from(body["rows"].as_u64().unwrap_or(36)).unwrap_or(36);
    let pw = u16::try_from(body["pixel_w"].as_u64().unwrap_or(0)).unwrap_or(0);
    let ph = u16::try_from(body["pixel_h"].as_u64().unwrap_or(0)).unwrap_or(0);
    let sz = PaneSize::clamped(cols, rows, pw, ph);
    match st.pty.own_block(&bid, "http", ResizeLeaseAction::Take, Some(sz)) {
        Ok(applied) => (StatusCode::OK, Json(json!({ "ok": true, "cols": applied.cols, "rows": applied.rows }))),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e.to_string() }))),
    }
}

#[derive(Deserialize)]
struct CaptureQ {
    #[serde(default)]
    node_ip: Option<String>,
    #[serde(default)]
    name: String,
    #[serde(default)]
    lines: Option<usize>,
    #[serde(default)]
    ansi: Option<String>,
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    trim: Option<String>,
    #[serde(default)]
    unwrap: Option<String>,
    #[serde(default)]
    screen: Option<String>,
    #[serde(default)]
    token: Option<String>,
}

async fn api_capture_block(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<CaptureQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) { return e; }
    let ansi = parse_bool_q(q.ansi.as_deref());
    let screen = parse_bool_q(q.screen.as_deref());
    let unwrap = parse_bool_q(q.unwrap.as_deref());
    let format = match q.format.as_deref().map(str::trim) {
        Some(f) if !f.is_empty() => match f.to_ascii_lowercase().as_str() {
            "text" | "plain" => kore_pty::CaptureFormat::Text,
            "html" => kore_pty::CaptureFormat::Html,
            "vt" => kore_pty::CaptureFormat::Vt,
            other => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "ok": false,
                        "code": "bad_request",
                        "error": format!("invalid format {other:?}: want text, html, or vt"),
                    })),
                );
            }
        },
        _ if ansi => kore_pty::CaptureFormat::Vt,
        _ => kore_pty::CaptureFormat::Text,
    };
    let explicit_format = q.format.as_deref().is_some_and(|s| !s.trim().is_empty());
    let trim = match q.trim.as_deref() {
        Some(v) => parse_bool_q(Some(v)),
        None => !explicit_format,
    };
    let effective_lines = match q.lines {
        Some(0) => None,
        Some(n) => Some(n.clamp(1, 100_000)),
        None if explicit_format => None,
        None => Some(200),
    };
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), q.node_ip.as_deref()) {
        Ok(Some(peer)) => {
            let mut qs = format!(
                "/api/v2/blocks/capture?name={}&screen={}&trim={}&unwrap={}",
                pct_q(&q.name),
                usize::from(screen),
                usize::from(trim),
                usize::from(unwrap),
            );
            if let Some(ref fmt) = q.format {
                qs.push_str(&format!("&format={}", pct_q(fmt)));
            } else if ansi {
                qs.push_str("&ansi=1");
            }
            if let Some(n) = effective_lines {
                qs.push_str(&format!("&lines={n}"));
            }
            return st.cluster.proxy_get(&peer, &qs).await;
        }
        Err(e) => return e,
        Ok(None) => {}
    }
    let bid = match resolve_block_or_err(&st, &q.name) {
        Ok(b) => b,
        Err(e) => return e,
    };
    let opts = kore_pty::CaptureOptions {
        format,
        trim,
        unwrap,
        lines: effective_lines,
        screen_only: screen,
    };
    let text = match st.pty.capture_opts(&bid, opts) {
        Ok(t) => t,
        Err(e) => return (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": e.to_string() }))),
    };
    let (cols, rows, cx, cy) = st
        .pty
        .attach(&bid, 0)
        .ok()
        .and_then(|att| att.viewport.map(|vp| (vp.size.cols, vp.size.rows, vp.cursor.x, vp.cursor.y)))
        .unwrap_or((120, 36, 0, 0));
    let line_count = text.lines().count();
    (StatusCode::OK, Json(json!({
        "ok": true, "output": text, "text": text, "lines": line_count,
        "cols": cols, "rows": rows, "cursor_x": cx, "cursor_y": cy,
    })))
}

async fn api_block_program_status(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) { return e; }
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), q.node_ip.as_deref()) {
        Ok(Some(peer)) => {
            let path = format!("/api/v2/blocks/{}/program-status", pct_q(&id));
            return st.cluster.proxy_get(&peer, &path).await;
        }
        Err(e) => return e,
        Ok(None) => {}
    }
    let bid = match resolve_block_or_err(&st, &id) {
        Ok(b) => b,
        Err(e) => return e,
    };
    let Some(status) = st.pty.program_status(&bid) else {
        return (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "code": "not_found", "error": format!("block target \"{id}\" not found") })));
    };
    let rex_records = status.rex_records();
    (StatusCode::OK, Json(json!({
        "ok": true,
        "block_id": bid,
        "records": rex_records,
        "activity": status.activity,
        "program_status": {
            "records": rex_records,
            "activity": status.activity,
            "focused_record_id": status.focused_record_id,
        },
    })))
}

async fn api_block_program_resume(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) { return e; }
    match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), q.node_ip.as_deref()) {
        Ok(Some(peer)) => {
            let path = format!("/api/v2/blocks/{}/program-resume", pct_q(&id));
            return st.cluster.proxy_get(&peer, &path).await;
        }
        Err(e) => return e,
        Ok(None) => {}
    }
    let bid = match resolve_block_or_err(&st, &id) {
        Ok(b) => b,
        Err(e) => return e,
    };
    let Some(records) = st.pty.program_resume_records(&bid) else {
        return (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "code": "not_found", "error": format!("block target \"{id}\" not found") })));
    };
    let rex_records: Vec<serde_json::Value> =
        records.iter().rev().map(|r| r.to_rex_json()).collect();
    (StatusCode::OK, Json(json!({
        "ok": true,
        "block_id": bid,
        "records": rex_records,
    })))
}
