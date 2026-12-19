//! Authoritative server-side layout tree REST endpoints (`/api/v2/layout/*`).

use axum::extract::{Extension, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use kore_pty::CreateBlockOpts;
use serde_json::{json, Value};

use crate::api::blocks::full_session_name;
use crate::api::{check_auth, resolve_remote_peer, TokenQ};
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

fn resolve_id(st: &DaemonState, raw: &str) -> String {
    let trimmed = raw.trim();
    st.pty
        .resolve_block_id(trimmed)
        .unwrap_or_else(|| trimmed.to_string())
}

fn resolve_opt_id(st: &DaemonState, raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| resolve_id(st, s))
}

fn bad_req(msg: impl Into<String>) -> (StatusCode, Json<Value>) {
    (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": msg.into() })))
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
    let anchor = resolve_opt_id(&st, body["block_id"].as_str());
    let explicit_new = resolve_opt_id(&st, body["new_block_id"].as_str());

    // Pre-validate anchor/duplicate before spawning a new PTY process.
    {
        let tree = st.layout_tree.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref a) = anchor {
            if !tree.contains(a) {
                return bad_req(format!("anchor block not found: {a}"));
            }
        }
        if let Some(ref nb) = explicit_new {
            if tree.contains(nb) {
                return bad_req(format!("block already in layout tree: {nb}"));
            }
        }
    }

    let target_remote_peer = match resolve_remote_peer(&st, body["node_ip"].as_str()) {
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
                command: None,
                size: None,
                env,
                ephemeral: false,
            })
            .await
        {
            Ok(blk) => {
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
        _ => resolve_id(&st, raw),
    };
    let (focused, tree_snap) = {
        let mut tree = st.layout_tree.lock().unwrap_or_else(|e| e.into_inner());
        match tree.focus(&target) {
            Ok(f) => (f, tree.clone()),
            Err(e) => return bad_req(e.to_string()),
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
    let bid = resolve_opt_id(&st, body["block_id"].as_str());
    let (zoomed, tree_snap) = {
        let mut tree = st.layout_tree.lock().unwrap_or_else(|e| e.into_inner());
        match tree.zoom(bid.as_deref()) {
            Ok(z) => (z, tree.clone()),
            Err(e) => return bad_req(e.to_string()),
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
    let Some(src) = resolve_opt_id(&st, body["block_id"].as_str()) else {
        return bad_req("missing block_id");
    };
    let Some(dst) = resolve_opt_id(&st, body["target_block_id"].as_str()) else {
        return bad_req("missing target_block_id");
    };
    let dir = body["dir"].as_str().unwrap_or("right");
    let tree_snap = {
        let mut tree = st.layout_tree.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = tree.move_block(&src, &dst, dir) {
            return bad_req(e.to_string());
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
    let Some(a) = resolve_opt_id(&st, body["block_a"].as_str()) else {
        return bad_req("missing block_a");
    };
    let Some(b) = resolve_opt_id(&st, body["block_b"].as_str()) else {
        return bad_req("missing block_b");
    };
    let tree_snap = {
        let mut tree = st.layout_tree.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = tree.swap(&a, &b) {
            return bad_req(e.to_string());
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
    let bid = resolve_opt_id(&st, body["block_id"].as_str());
    let dir = body["dir"].as_str();
    let delta = body["delta"].as_f64().map(|v| v as f32);
    let ratio = body["ratio"].as_f64().map(|v| v as f32);
    let tree_snap = {
        let mut tree = st.layout_tree.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = tree.resize(bid.as_deref(), dir, delta, ratio) {
            return bad_req(e.to_string());
        }
        tree.clone()
    };
    st.broadcast_layout_tree(&tree_snap);
    (StatusCode::OK, Json(json!({ "ok": true, "tree": tree_snap })))
}
