use kore_proto::object_model::{resolve_block_host, BlockEntity, BlockId, ErrorCode, HostCandidate,
    HostId, LocalPty, NodeId, RpcError, SessionId};
use serde_json::{json, Value};
use crate::object_ops::PreparedBlock;
use crate::runtime_state::RemoteBlockRoute;
use crate::server::DaemonState;
use super::input::parse_reply_error_code;

#[derive(Debug, Clone)]
pub(super) struct RemotePeerTarget {
    base_url: String,
    token: String,
    node_ip: String,
    host_id: Option<HostId>,
    node_id: Option<NodeId>,
}

#[derive(Debug, Clone)]
pub(super) enum ResolvedTargetHost {
    Local,
    Remote(RemotePeerTarget),
}

fn strip_scheme_and_path(endpoint: &str) -> &str {
    let s = endpoint
        .trim()
        .strip_prefix("https://")
        .or_else(|| endpoint.trim().strip_prefix("http://"))
        .unwrap_or(endpoint.trim());
    s.split('/').next().unwrap_or(s)
}

fn host_candidates(st: &DaemonState) -> Vec<HostCandidate> {
    let mut local_eps = Vec::new();
    if !st.self_ip.is_empty() {
        local_eps.push(st.self_ip.clone());
        if st.bind_port > 0 {
            local_eps.push(format!("{}:{}", st.self_ip, st.bind_port));
        }
    }
    let mut out = vec![HostCandidate {
        node_id: st.identity.node_id.clone(),
        label: Some(st.label.clone()),
        endpoints: local_eps,
        host_id: Some(st.identity.host_id.clone()),
        legacy_alias: Some(st.identity.legacy_host_name.clone()),
    }];
    for p in st.cluster.list_peers() {
        let mut eps = vec![p.node_ip.clone(), p.base_url.clone()];
        let hp = strip_scheme_and_path(&p.base_url);
        if !hp.is_empty() && !eps.iter().any(|e| e == hp) {
            eps.push(hp.to_string());
        }
        out.push(HostCandidate {
            node_id: p
                .node_id
                .clone()
                .map(NodeId)
                .unwrap_or_else(|| NodeId(p.node_ip.clone())),
            label: Some(p.label.clone()),
            endpoints: eps,
            host_id: p.host_id.clone().map(HostId),
            legacy_alias: Some(p.hostname.clone()),
        });
    }
    if let Ok(list) = st.hosts_store.list() {
        for h in list.hosts {
            out.push(HostCandidate {
                node_id: h.node_id.unwrap_or_default(),
                label: Some(h.label),
                endpoints: h.endpoints,
                host_id: h.host_id,
                legacy_alias: None,
            });
        }
    }
    out
}

fn find_remote_peer_by_query(st: &DaemonState, raw: &str) -> Option<RemotePeerTarget> {
    let q = raw.trim();
    if q.is_empty() {
        return None;
    }
    let q_lower = q.to_ascii_lowercase();
    let q_hp = strip_scheme_and_path(q).to_ascii_lowercase();

    for p in st.cluster.list_peers() {
        let peer_hp = strip_scheme_and_path(&p.base_url).to_ascii_lowercase();
        let matched = p.node_ip.eq_ignore_ascii_case(q)
            || p.label.eq_ignore_ascii_case(q)
            || p.hostname.eq_ignore_ascii_case(q)
            || peer_hp == q_hp
            || p.base_url.trim_end_matches('/').eq_ignore_ascii_case(q.trim_end_matches('/'))
            || p.host_id.as_deref().is_some_and(|h| h.eq_ignore_ascii_case(q))
            || p.node_id.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(q));
        if matched {
            return Some(RemotePeerTarget {
                base_url: p.base_url.trim_end_matches('/').to_string(),
                token: p.token,
                node_ip: p.node_ip,
                host_id: p.host_id.map(HostId),
                node_id: p.node_id.map(NodeId),
            });
        }
    }
    if let Ok(list) = st.hosts_store.list() {
        for h in list.hosts {
            let matched = h.label.eq_ignore_ascii_case(q)
                || h.host_id.as_ref().is_some_and(|id| id.0.eq_ignore_ascii_case(q))
                || h.node_id.as_ref().is_some_and(|id| id.0.eq_ignore_ascii_case(q))
                || h.endpoints.iter().any(|ep| {
                    ep.to_ascii_lowercase() == q_lower
                        || strip_scheme_and_path(ep).to_ascii_lowercase() == q_hp
                });
            if matched {
                if let Some(ep) = h.endpoints.iter().find(|e| {
                    e.starts_with("http://") || e.starts_with("https://") || e.contains(':')
                }) {
                    let base = if ep.starts_with("http://") || ep.starts_with("https://") {
                        ep.trim_end_matches('/').to_string()
                    } else {
                        format!("http://{}", ep.trim_end_matches('/'))
                    };
                    let hp = strip_scheme_and_path(&base);
                    let nip = hp.split(':').next().unwrap_or(hp).to_string();
                    let tok = h
                        .extra
                        .get("token")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("")
                        .to_string();
                    return Some(RemotePeerTarget {
                        base_url: base,
                        token: tok,
                        node_ip: nip,
                        host_id: h.host_id,
                        node_id: h.node_id,
                    });
                }
            }
        }
    }
    None
}

pub(super) fn resolve_target_host_for_create(
    st: &DaemonState,
    host: Option<&str>,
) -> Result<ResolvedTargetHost, RpcError> {
    let Some(raw) = host.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(ResolvedTargetHost::Local);
    };
    let lower = raw.to_ascii_lowercase();
    let self_hp = if st.bind_port > 0 {
        format!("{}:{}", st.self_ip, st.bind_port)
    } else {
        String::new()
    };
    if lower == "local"
        || lower == "localhost"
        || raw.eq_ignore_ascii_case(&st.identity.host_id.0)
        || raw.eq_ignore_ascii_case(&st.identity.node_id.0)
        || raw.eq_ignore_ascii_case(&st.identity.legacy_host_name)
        || raw.eq_ignore_ascii_case(&st.label)
        || (!st.self_ip.is_empty() && raw.eq_ignore_ascii_case(&st.self_ip))
        || (!self_hp.is_empty() && raw.eq_ignore_ascii_case(&self_hp))
    {
        return Ok(ResolvedTargetHost::Local);
    }
    if let Some(peer) = find_remote_peer_by_query(st, raw) {
        return Ok(ResolvedTargetHost::Remote(peer));
    }
    let candidates = host_candidates(st);
    let resolved = resolve_block_host(raw, &candidates)?;
    if resolved == st.identity.node_id {
        return Ok(ResolvedTargetHost::Local);
    }
    if let Some(peer) = find_remote_peer_by_query(st, &resolved.0) {
        return Ok(ResolvedTargetHost::Remote(peer));
    }
    Err(RpcError::new(
        ErrorCode::HostUnreachable,
        format!("remote node {} is not reachable", resolved.0),
    ))
}

pub(super) async fn forward_rpc_to_peer(
    st: &DaemonState,
    base_url: &str,
    token: &str,
    method: &str,
    payload: &Value,
) -> Result<Value, RpcError> {
    forward_rpc_to_peer_with_confirm(st, base_url, token, method, payload, None).await
}

async fn forward_rpc_to_peer_with_confirm(
    st: &DaemonState,
    base_url: &str,
    token: &str,
    method: &str,
    payload: &Value,
    confirm_token: Option<&str>,
) -> Result<Value, RpcError> {
    let url = format!("{}/api/v2/call/{method}", base_url.trim_end_matches('/'));
    let mut rb = st.cluster.http().post(&url).json(payload);
    if !token.is_empty() {
        rb = rb.bearer_auth(token);
    }
    if let Some(ct) = confirm_token.filter(|s| !s.trim().is_empty()) {
        rb = rb.header("X-Kore-Confirm", ct.trim());
    }
    let resp = rb.send().await.map_err(|e| {
        RpcError::new(
            ErrorCode::HostUnreachable,
            format!("peer {base_url} unreachable: {e}"),
        )
    })?;
    let status = resp.status();
    let val: Value = resp.json().await.map_err(|e| {
        RpcError::new(
            ErrorCode::HostUnreachable,
            format!("peer {base_url} invalid JSON response: {e}"),
        )
    })?;
    if status.is_success() {
        return Ok(val);
    }
    if let Some(err_obj) = val.get("error") {
        let code_str = err_obj.get("code").and_then(Value::as_str).unwrap_or("internal");
        let msg = err_obj
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("remote peer error")
            .to_string();
        if let Some(ch_val) = err_obj.get("confirmation") {
            if let Ok(ch) = serde_json::from_value::<kore_proto::object_model::ConfirmationChallenge>(
                ch_val.clone(),
            ) {
                return Err(RpcError::confirmation_required(msg, ch));
            }
        }
        return Err(RpcError::new(parse_reply_error_code(code_str), msg));
    }
    Err(RpcError::new(
        ErrorCode::HostUnreachable,
        format!("peer {base_url} returned HTTP {}", status.as_u16()),
    ))
}

pub(super) async fn spawn_remote_block_on_peer(
    st: &DaemonState,
    peer: &RemotePeerTarget,
    pb: &mut PreparedBlock,
) -> Result<RemoteBlockRoute, RpcError> {
    // 1. Query peer status to learn authoritative `host_id` & `node_id`.
    let status_val = forward_rpc_to_peer(st, &peer.base_url, &peer.token, "server.status", &json!({})).await?;
    let peer_host_id = status_val
        .get("host_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|s| HostId(s.to_string()))
        .or_else(|| peer.host_id.clone())
        .unwrap_or_else(|| HostId(format!("host:{}", peer.node_ip)));
    let peer_node_id = status_val
        .get("node_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|s| NodeId(s.to_string()))
        .or_else(|| peer.node_id.clone())
        .unwrap_or_else(|| NodeId(peer.node_ip.clone()));

    // 2. Find or create a session on the peer to host the remote block.
    let list_val = forward_rpc_to_peer(st, &peer.base_url, &peer.token, "session.list", &json!({})).await?;
    let peer_session_id = if let Some(sid) = list_val
        .get("sessions")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|s| s.get("session_id"))
        .and_then(Value::as_str)
    {
        SessionId::new(sid)
    } else {
        let created = forward_rpc_to_peer(
            st,
            &peer.base_url,
            &peer.token,
            "session.create",
            &json!({ "label": "federation" }),
        )
        .await?;
        let sid = created
            .get("session_id")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::new(ErrorCode::HostUnreachable, "peer session.create missing session_id"))?;
        SessionId::new(sid)
    };

    // 3. Create the detached block on the peer.
    let mut create_req = json!({
        "session_id": peer_session_id,
        "flavor": pb.flavor,
        "label": pb.label,
    });
    if let Some(ref opts) = pb.options {
        create_req["options"] = opts.clone();
    }
    if let Some(ref cfg) = pb.panel_config {
        create_req["panel_config"] = cfg.clone();
    }
    let created_blk = forward_rpc_to_peer(
        st,
        &peer.base_url,
        &peer.token,
        "session.new_block",
        &create_req,
    )
    .await?;
    let peer_block_id = created_blk
        .get("block_id")
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::new(ErrorCode::HostUnreachable, "peer session.new_block missing block_id"))?;
    let peer_block_id = BlockId::new(peer_block_id);

    pb.host_id = peer_host_id;
    pb.node_id = peer_node_id;

    let route = RemoteBlockRoute {
        peer_base_url: peer.base_url.clone(),
        peer_token: peer.token.clone(),
        peer_node_ip: peer.node_ip.clone(),
        peer_session_id,
        peer_block_id,
    };
    Ok(route)
}

pub(super) fn is_loopback_bind_host(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "" | "127.0.0.1" | "::1" | "localhost"
    )
}

pub(super) fn register_remote_routes(st: &DaemonState, routes: &[(BlockId, RemoteBlockRoute)]) {
    for (bid, route) in routes {
        st.runtime.register_remote_block(bid.clone(), route.clone());
    }
}

pub(super) fn resolve_remote_route_for_block(st: &DaemonState, blk: &BlockEntity) -> Option<RemoteBlockRoute> {
    if let Some(route) = st.runtime.remote_block_route(&blk.block_id) {
        return Some(route);
    }
    let query = blk
        .node_id
        .as_ref()
        .map(|n| n.0.as_str())
        .or(blk.legacy_node_ip.as_deref())
        .unwrap_or(blk.host_id.0.as_str());
    let peer = find_remote_peer_by_query(st, query)?;
    Some(RemoteBlockRoute {
        peer_base_url: peer.base_url,
        peer_token: peer.token,
        peer_node_ip: peer.node_ip,
        peer_session_id: blk.session_id.clone(),
        peer_block_id: blk.block_id.clone(),
    })
}

/// Close a federated remote block on its peer after Hub-side authorization/2FA has
/// already succeeded. If the peer's own 2FA guard challenges (e.g. active agent),
/// immediately confirms using the peer-issued single-use token so the remote PTY
/// is cleanly torn down and never leaked as an orphan.
async fn close_remote_block_on_peer(st: &DaemonState, route: &RemoteBlockRoute) {
    let body = json!({
        "session_id": route.peer_session_id,
        "block_id": route.peer_block_id,
    });
    if let Err(err) = forward_rpc_to_peer(
        st,
        &route.peer_base_url,
        &route.peer_token,
        "block.close",
        &body,
    )
    .await
    {
        if let Some(ch) = err.confirmation {
            let _ = forward_rpc_to_peer_with_confirm(
                st,
                &route.peer_base_url,
                &route.peer_token,
                "block.close",
                &body,
                Some(&ch.token),
            )
            .await;
        }
    }
}

pub(super) fn cleanup_remote_spawned(st: &DaemonState, routes: &[(BlockId, RemoteBlockRoute)]) {
    for (_, route) in routes {
        let st_c = st.clone();
        let route_c = route.clone();
        tokio::spawn(async move {
            close_remote_block_on_peer(&st_c, &route_c).await;
        });
    }
}

pub(super) fn cleanup_killed_ptys(st: &DaemonState, block_ids: &[BlockId]) {
    for bid in block_ids {
        if let Some(route) = st.runtime.remove_remote_block(bid) {
            let st_c = st.clone();
            tokio::spawn(async move {
                close_remote_block_on_peer(&st_c, &route).await;
            });
        }
        let _ = st.pty.kill_block(bid.as_str());
        st.data_tickets.close_tunnel_listener(bid.as_str());
        st.input_queues.purge_block(bid.as_str());
        st.model_store.set_local_pty(bid.clone(), None);
        st.input_dedup
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .purge_block(bid.as_str());
    }
}

pub(super) fn mark_live_ptys(st: &DaemonState, block_ids: &[BlockId]) {
    let home = Some(st.identity.node_id.clone());
    for bid in block_ids {
        // Skip non-PTY blocks (e.g. local tunnel listeners tracked in local_spawned for rollback).
        if st.pty.get_block(bid.as_str()).is_some() {
            st.model_store
                .set_local_pty(bid.clone(), Some(LocalPty::Live { home: home.clone() }));
        }
    }
}
