//! Authoritative server-side layout tree REST endpoints (`/api/v2/layout/*`).

use axum::extract::{Extension, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use kore_pty::CreateBlockOpts;
use serde_json::{json, Value};

use crate::api::blocks::{full_session_name, parse_and_validate_env, resolve_block_or_err};
use crate::api::{check_auth, resolve_remote_peer_owner, TokenQ};
use crate::layout_tree::parse_split_dir;
use crate::server::{DaemonState, IsLocalUds};
use crate::ws::BroadcastEvent;

pub fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/api/v2/layout/tree", get(api_layout_tree))
        .route("/api/v2/layout/split", post(api_layout_split))
        .route("/api/v2/layout/focus", post(api_layout_focus))
        .route("/api/v2/layout/zoom", post(api_layout_zoom))
        .route("/api/v2/layout/move", post(api_layout_move))
        .route("/api/v2/layout/swap", post(api_layout_swap))
        .route("/api/v2/layout/resize", post(api_layout_resize))
}

fn resolve_opt_checked(
    st: &DaemonState,
    raw: Option<&str>,
) -> Result<Option<String>, (StatusCode, Json<Value>)> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(q) => resolve_block_or_err(st, q).map(Some),
    }
}

fn bad_req(msg: impl Into<String>) -> (StatusCode, Json<Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "ok": false, "code": "bad_request", "error": msg.into() })),
    )
}

fn tree_err(msg: String) -> (StatusCode, Json<Value>) {
    if msg.contains("not found") {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "code": "not_found", "error": msg })),
        )
    } else {
        bad_req(msg)
    }
}

async fn api_layout_tree(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let tree = st.layout_tree.lock().unwrap_or_else(|e| e.into_inner()).clone();
    (StatusCode::OK, Json(json!({ "ok": true, "tree": tree })))
}

async fn api_layout_split(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let dir = body["dir"].as_str().unwrap_or("right");
    if let Err(e) = parse_split_dir(dir) {
        return bad_req(e.to_string());
    }
    let ratio = body["ratio"].as_f64().map(|v| v as f32).unwrap_or(0.5);
    let anchor = match resolve_opt_checked(&st, body["block_id"].as_str()) {
        Ok(a) => a,
        Err(e) => return e,
    };
    let explicit_new = match resolve_opt_checked(&st, body["new_block_id"].as_str()) {
        Ok(nb) => nb,
        Err(e) => return e,
    };

    // Pre-validate anchor/duplicate before spawning a new PTY process.
    {
        let tree = st.layout_tree.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref a) = anchor {
            if !tree.contains(a) {
                return tree_err(format!("anchor block not found: {a}"));
            }
        }
        if let Some(ref nb) = explicit_new {
            if tree.contains(nb) {
                return bad_req(format!("block already in layout tree: {nb}"));
            }
        }
    }

    let target_remote_peer = match resolve_remote_peer_owner(&st, &headers, is_uds, q.token.as_deref(), body["node_ip"].as_str()) {
        Ok(p) => p,
        Err(e) => return e,
    };

    let (new_bid, created_block, created_now, created_remote_peer) = if let Some(nb) = explicit_new {
        (nb, None, false, target_remote_peer)
    } else if let Some(peer) = target_remote_peer {
        let mut req = json!({ "provider": "shell" });
        if let Some(c) = body["cwd"].as_str().filter(|s| !s.trim().is_empty()) {
            req["cwd"] = json!(c);
        }
        if let Some(n) = body["name"].as_str().filter(|s| !s.trim().is_empty()) {
            req["name"] = json!(n);
        }
        if let Some(env_obj) = body.get("env").and_then(|v| v.as_object()).filter(|m| !m.is_empty()) {
            req["env"] = Value::Object(env_obj.clone());
        }
        let (status, Json(resp)) = st.cluster.proxy_post(&peer, "/api/v2/blocks", &req).await;
        if !status.is_success() || resp["ok"] != true {
            return (status, Json(resp));
        }
        let Some(bid) = resp["entity_id"]
            .as_str()
            .or_else(|| resp["block"]["id"].as_str())
            .map(String::from)
        else {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "error": "remote peer returned no block id" })),
            );
        };
        (bid, Some(resp["block"].clone()), true, Some(peer))
    } else {
        let name = full_session_name(body["name"].as_str().unwrap_or(""));
        let cwd = body["cwd"].as_str().filter(|s| !s.trim().is_empty()).map(String::from);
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
                command: None,
                size: None,
                env,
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
                let blk_json = json!(blk);
                (blk.id, Some(blk_json), true, None)
            }
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "ok": false, "error": e.to_string() })),
                );
            }
        }
    };

    // Serialize the tree mutation with block creation. Split owns leaf insertion
    // so a newly created block becomes the focused split leaf instead of being
    // pre-appended as an unfocused root leaf. Release the mutex guard before any
    // error cleanup to avoid re-entrant locking via `layout_remove_leaf`.
    let tree_result = {
        let mut tree = st.layout_tree.lock().unwrap_or_else(|e| e.into_inner());
        let split_result = if !created_now && tree.contains(&new_bid) {
            Err(format!("block already in layout tree: {new_bid}"))
        } else {
            // If a concurrent roster refresh already inserted our brand-new
            // block as a leaf, remove that leaf first so `split` places it at
            // the requested anchor/direction instead of failing with duplicate.
            if created_now && tree.contains(&new_bid) {
                tree.remove_leaf(&new_bid);
            }
            let res = if tree.root.is_none() {
                if let Some(ref a) = anchor {
                    if a == &new_bid {
                        tree.ensure_leaf(&new_bid);
                        Ok(())
                    } else {
                        tree.split(Some(a), dir, ratio, &new_bid).map_err(|e| e.to_string())
                    }
                } else {
                    // First block in an empty window becomes the root leaf.
                    tree.ensure_leaf(&new_bid);
                    Ok(())
                }
            } else {
                tree.split(anchor.as_deref(), dir, ratio, &new_bid).map_err(|e| e.to_string())
            };
            if res.is_ok() {
                if let Some(ref peer) = created_remote_peer {
                    tree.mark_remote(&new_bid, &peer.node_ip);
                }
            }
            res
        };
        split_result.map(|()| tree.clone())
    };

    let tree_snap = match tree_result {
        Ok(snap) => snap,
        Err(e) => {
            if created_now {
                if let Some(peer) = created_remote_peer {
                    let _ = st.cluster.proxy_delete(&peer, &format!("/api/v2/blocks/{new_bid}")).await;
                } else {
                    let _ = st.pty.kill_block(&new_bid);
                }
                st.layout_remove_leaf(&new_bid);
            }
            return bad_req(e);
        }
    };
    if created_now && created_remote_peer.is_none() {
        if let Some(ref blk_json) = created_block {
            let _ = st.broadcast_tx.send(BroadcastEvent::BlockLifecycle(json!({
                "t": "block_created", "node_ip": st.self_ip, "block": blk_json,
            })));
        }
    }
    st.broadcast_layout_tree(&tree_snap);
    if created_now {
        st.notify_roster();
    }

    let mut out = json!({ "ok": true, "block_id": new_bid, "tree": tree_snap });
    if let Some(blk) = created_block {
        out["created_block"] = blk;
    }
    (StatusCode::OK, Json(out))
}

async fn api_layout_focus(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let raw = body["target"]
        .as_str()
        .or_else(|| body["block_id"].as_str())
        .unwrap_or("")
        .trim();
    if raw.is_empty() {
        return bad_req("missing focus target");
    }
    let target = match raw.to_ascii_lowercase().as_str() {
        "left" | "right" | "up" | "down" | "next" | "prev" => raw.to_string(),
        _ => match resolve_block_or_err(&st, raw) {
            Ok(id) => id,
            Err(e) => return e,
        },
    };
    let (focused, tree_snap) = {
        let mut tree = st.layout_tree.lock().unwrap_or_else(|e| e.into_inner());
        match tree.focus(&target) {
            Ok(f) => (f, tree.clone()),
            Err(e) => return tree_err(e.to_string()),
        }
    };
    st.broadcast_layout_tree(&tree_snap);
    (StatusCode::OK, Json(json!({ "ok": true, "focused_block": focused, "tree": tree_snap })))
}

async fn api_layout_zoom(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let bid = match resolve_opt_checked(&st, body["block_id"].as_str()) {
        Ok(b) => b,
        Err(e) => return e,
    };
    let (zoomed, tree_snap) = {
        let mut tree = st.layout_tree.lock().unwrap_or_else(|e| e.into_inner());
        match tree.zoom(bid.as_deref()) {
            Ok(z) => (z, tree.clone()),
            Err(e) => return tree_err(e.to_string()),
        }
    };
    st.broadcast_layout_tree(&tree_snap);
    (StatusCode::OK, Json(json!({ "ok": true, "zoomed_block": zoomed, "tree": tree_snap })))
}

async fn api_layout_move(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let src = match resolve_opt_checked(&st, body["block_id"].as_str()) {
        Ok(Some(s)) => s,
        Ok(None) => return bad_req("missing block_id"),
        Err(e) => return e,
    };
    let dst = match resolve_opt_checked(&st, body["target_block_id"].as_str()) {
        Ok(Some(d)) => d,
        Ok(None) => return bad_req("missing target_block_id"),
        Err(e) => return e,
    };
    let dir = body["dir"].as_str().unwrap_or("right");
    let tree_snap = {
        let mut tree = st.layout_tree.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = tree.move_block(&src, &dst, dir) {
            return tree_err(e.to_string());
        }
        tree.clone()
    };
    st.broadcast_layout_tree(&tree_snap);
    (StatusCode::OK, Json(json!({ "ok": true, "tree": tree_snap })))
}

async fn api_layout_swap(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let a = match resolve_opt_checked(&st, body["block_a"].as_str()) {
        Ok(Some(v)) => v,
        Ok(None) => return bad_req("missing block_a"),
        Err(e) => return e,
    };
    let b = match resolve_opt_checked(&st, body["block_b"].as_str()) {
        Ok(Some(v)) => v,
        Ok(None) => return bad_req("missing block_b"),
        Err(e) => return e,
    };
    let tree_snap = {
        let mut tree = st.layout_tree.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = tree.swap(&a, &b) {
            return tree_err(e.to_string());
        }
        tree.clone()
    };
    st.broadcast_layout_tree(&tree_snap);
    (StatusCode::OK, Json(json!({ "ok": true, "tree": tree_snap })))
}

async fn api_layout_resize(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&st, &headers, is_uds, q.token.as_deref()) {
        return e;
    }
    let bid = match resolve_opt_checked(&st, body["block_id"].as_str()) {
        Ok(b) => b,
        Err(e) => return e,
    };
    let dir = body["dir"].as_str();
    let delta = body["delta"].as_f64().map(|v| v as f32);
    let ratio = body["ratio"].as_f64().map(|v| v as f32);
    let tree_snap = {
        let mut tree = st.layout_tree.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = tree.resize(bid.as_deref(), dir, delta, ratio) {
            return tree_err(e.to_string());
        }
        tree.clone()
    };
    st.broadcast_layout_tree(&tree_snap);
    (StatusCode::OK, Json(json!({ "ok": true, "tree": tree_snap })))
}
