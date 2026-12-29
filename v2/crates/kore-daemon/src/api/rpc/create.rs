use kore_proto::model::PaneSize;
use kore_proto::object_model::{is_terminal_block, parse_payload, validate_panel_config, Access,
    BlockId, Empty, ErrorCode, MethodSpec, NewBlockRequest, NewLayerRequest, NewSplitRequest,
    NewWindowRequest, ObjectModelStore, OwnMode, RpcError, SessionCreateRequest, SessionId,
    StoreChange, UndoCloseResponse};
use kore_pty::CreateBlockOpts;
use serde_json::{json, Value};
use crate::api::schema::{TUNNEL_CREATOR, TUNNEL_LISTEN_FLAVOR};
use crate::auth::AuthContext;
use crate::object_ops::{mint_block_id, mint_session_id, mint_window_id, now_ms, op_new_block,
    op_new_layer, op_new_split, op_new_window, op_session_create, op_undo_restore_block,
    op_undo_restore_session, op_undo_restore_window, prepare_layout_blocks, validate_entity_label,
    validate_flavor, validate_new_layer_target, validate_new_split_anchor, PreparedBlock};
use crate::runtime_state::{RemoteBlockRoute, UndoItem};
use crate::server::DaemonState;
use super::remote::{ResolvedTargetHost, cleanup_killed_ptys, cleanup_remote_spawned,
    is_loopback_bind_host, mark_live_ptys, register_remote_routes, resolve_target_host_for_create,
    spawn_remote_block_on_peer};
use super::{RpcIdempotencyCache, RpcOrigin, check_session_and_attach, to_json};

async fn spawn_prepared_blocks(
    st: &DaemonState,
    auth: &AuthContext,
    session_id: &SessionId,
    prepared: &mut [PreparedBlock],
    targets: &[ResolvedTargetHost],
) -> Result<(Vec<BlockId>, Vec<(BlockId, RemoteBlockRoute)>), RpcError> {
    let mut local_spawned: Vec<BlockId> = Vec::new();
    let mut remote_spawned: Vec<(BlockId, RemoteBlockRoute)> = Vec::new();
    let rollback_all = |st: &DaemonState, local: &[BlockId], remote: &[(BlockId, RemoteBlockRoute)]| {
        for bid in local {
            let _ = st.pty.kill_block(bid.as_str());
            st.data_tickets.close_tunnel_listener(bid.as_str());
            st.input_queues.purge_block(bid.as_str());
            st.model_store.set_local_pty(bid.clone(), None);
        }
        cleanup_remote_spawned(st, remote);
    };
    for (pb, target) in prepared.iter_mut().zip(targets.iter()) {
        // Enforce Access::Owner on privileged tunnel listeners BEFORE branching on Local vs Remote
        // to prevent confused-deputy escalation through federated peers (whose RPC uses peer.token).
        if pb.creator_name == TUNNEL_CREATOR && pb.flavor == TUNNEL_LISTEN_FLAVOR {
            if pb
                .options
                .as_ref()
                .and_then(|o| o.get("listen_unix"))
                .and_then(Value::as_str)
                .is_some()
                && !Access::Owner.allows(auth.caller)
            {
                rollback_all(st, &local_spawned, &remote_spawned);
                return Err(RpcError::new(
                    ErrorCode::Refused,
                    "unix tunnel listener requires owner access",
                ));
            }
            let host = pb
                .options
                .as_ref()
                .and_then(|o| o.get("listen_host"))
                .and_then(Value::as_str)
                .unwrap_or("127.0.0.1");
            if !is_loopback_bind_host(host) && !Access::Owner.allows(auth.caller) {
                rollback_all(st, &local_spawned, &remote_spawned);
                return Err(RpcError::new(
                    ErrorCode::Refused,
                    "non-loopback tunnel listener requires owner access",
                ));
            }
        }
        match target {
            ResolvedTargetHost::Local => {
                if !is_terminal_block(&pb.creator_name, &pb.flavor) {
                    if pb.creator_name == TUNNEL_CREATOR && pb.flavor == TUNNEL_LISTEN_FLAVOR {
                        let listen_res = if let Some(sock) = pb
                            .options
                            .as_ref()
                            .and_then(|o| o.get("listen_unix"))
                            .and_then(Value::as_str)
                        {
                            match crate::data_stream::expand_server_socket_path(sock)
                                .and_then(|p| {
                                    crate::data_stream::validate_tunnel_unix_path(
                                        &st.runtime_dir,
                                        &p,
                                    )
                                }) {
                                Ok(_) => st
                                    .data_tickets
                                    .start_unix_tunnel_listener(
                                        &st.runtime_dir,
                                        pb.block_id.as_str(),
                                        sock,
                                    )
                                    .await
                                    .map_err(|e| RpcError::new(ErrorCode::Internal, e)),
                                Err(e) => Err(RpcError::new(ErrorCode::Refused, e)),
                            }
                        } else {
                            let host = pb
                                .options
                                .as_ref()
                                .and_then(|o| o.get("listen_host"))
                                .and_then(Value::as_str)
                                .unwrap_or("127.0.0.1");
                            let port = pb
                                .options
                                .as_ref()
                                .and_then(|o| o.get("listen_port"))
                                .and_then(Value::as_u64)
                                .unwrap_or(0) as u16;
                            st.data_tickets
                                .start_tcp_tunnel_listener(pb.block_id.as_str(), host, port)
                                .await
                                .map_err(|e| RpcError::new(ErrorCode::Internal, e))
                        };
                        match listen_res {
                            Ok(bound) => {
                                let opts = pb
                                    .options
                                    .get_or_insert_with(|| Value::Object(serde_json::Map::new()));
                                if let Some(obj) = opts.as_object_mut() {
                                    obj.insert("listen".into(), json!(bound));
                                }
                                // Track started listener so any subsequent rollback closes it.
                                local_spawned.push(pb.block_id.clone());
                            }
                            Err(e) => {
                                rollback_all(st, &local_spawned, &remote_spawned);
                                return Err(e);
                            }
                        }
                    }
                    // Virtual / non-PTY panels (`file`, `browser`, `kore.panel.*`, tunnels)
                    // NEVER spawn a shell PTY!
                    continue;
                }
                let opts = parse_pty_opts_from_prepared(st, session_id, pb);
                if let Err(e) = st.pty.create_block(opts).await {
                    rollback_all(st, &local_spawned, &remote_spawned);
                    return Err(RpcError::new(
                        ErrorCode::Internal,
                        format!("spawn terminal block failed: {e}"),
                    ));
                }
                local_spawned.push(pb.block_id.clone());
            }
            ResolvedTargetHost::Remote(peer) => {
                match spawn_remote_block_on_peer(st, peer, pb).await {
                    Ok(route) => {
                        remote_spawned.push((pb.block_id.clone(), route));
                    }
                    Err(e) => {
                        rollback_all(st, &local_spawned, &remote_spawned);
                        return Err(e);
                    }
                }
            }
        }
    }
    Ok((local_spawned, remote_spawned))
}

fn parse_pty_opts_from_prepared(
    st: &DaemonState,
    session_id: &SessionId,
    pb: &PreparedBlock,
) -> CreateBlockOpts {
    let mut cwd = None;
    let mut command = None;
    let mut env = Vec::new();
    let mut size = None;
    let mut ephemeral = false;
    let mut agent_profile = None;
    if let Some(Value::Object(map)) = pb.options.as_ref() {
        if let Some(c) = map.get("cwd").and_then(Value::as_str) {
            if !c.trim().is_empty() {
                cwd = Some(c.to_string());
            }
        }
        if let Some(arr) = map.get("command").and_then(Value::as_array) {
            let cmd: Vec<String> = arr
                .iter()
                .filter_map(|v| v.as_str().map(ToString::to_string))
                .collect();
            if !cmd.is_empty() {
                command = Some(cmd);
            }
        } else if let Some(s) = map.get("command").and_then(Value::as_str) {
            if !s.trim().is_empty() {
                command = Some(vec!["/bin/sh".into(), "-lc".into(), s.to_string()]);
            }
        }
        if let Some(Value::Object(em)) = map.get("env") {
            for (k, v) in em {
                if let Some(sv) = v.as_str() {
                    env.push((k.clone(), sv.to_string()));
                }
            }
        }
        if let Some(a) = map
            .get("agent")
            .or_else(|| map.get("provider"))
            .and_then(Value::as_str)
        {
            if !a.trim().is_empty() {
                agent_profile = Some(a.trim().to_string());
            }
        }
        if let Some(ep) = map.get("ephemeral").and_then(Value::as_bool) {
            ephemeral = ep;
        }
        let cols = map.get("cols").and_then(Value::as_u64).and_then(|n| u16::try_from(n).ok());
        let rows = map.get("rows").and_then(Value::as_u64).and_then(|n| u16::try_from(n).ok());
        if let (Some(c), Some(r)) = (cols, rows) {
            if c > 0 && r > 0 {
                size = Some(PaneSize::clamped(c, r, 0, 0));
            }
        }
    }
    CreateBlockOpts {
        block_id: Some(pb.block_id.0.clone()),
        home_node_id: Some(st.identity.node_id.0.clone()),
        name: Some(pb.label.clone()),
        session_id: Some(session_id.0.clone()),
        window_id: pb.window_id.as_ref().map(|w| w.0.clone()),
        agent_profile,
        cwd,
        command,
        size,
        env,
        ephemeral,
    }
}

pub(super) fn run_revision_op<T, F>(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    f: F,
) -> Result<Value, RpcError>
where
    T: serde::Serialize,
    F: FnOnce(&mut ObjectModelStore) -> Result<crate::object_ops::OpOutput<T>, RpcError>,
{
    st.model_store
        .mutate_and_commit(
            StoreChange::Revision,
            f,
            |_store, op| {
                if let Some(ref place) = op.focus_push {
                    st.runtime.push_focus(&auth.identity, place.clone());
                }
                st.event_bus.publish_batch(op.events.clone());
                origin.send_ws_response(st, to_json(&op.value));
            },
            |err| origin.send_ws_response(st, Err(err.clone())),
        )
        .and_then(|op| to_json(op.value))
}

// ---------------------------------------------------------------------------
// PTY-spawning create methods
// ---------------------------------------------------------------------------

pub(super) async fn handle_session_create(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let req: SessionCreateRequest = match parse_payload(payload) {
        Ok(r) => r,
        Err(e) => {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };
    if let Some(ref k) = req.idempotency_key {
        if let Err(e) = RpcIdempotencyCache::validate_key(k) {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
        if let Some(cached) = st.rpc_idempotency.get(&auth.identity, "session.create", k) {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Ok(cached.clone())));
            return Ok(cached);
        }
    }

    // Validate label, hosts, layouts, and limits before spawning any PTY.
    let pre = (|| -> Result<
        (
            SessionId,
            Vec<(Option<String>, Vec<PreparedBlock>, Vec<ResolvedTargetHost>)>,
        ),
        RpcError,
    > {
        if let Some(ref l) = req.label {
            validate_entity_label(l)?;
        }
        let mut prepared_windows = Vec::with_capacity(req.initial_windows.len());
        let mut total_blocks = 0usize;
        for w in &req.initial_windows {
            if let Some(ref wl) = w.window_label {
                validate_entity_label(wl)?;
            }
            let mut targets = Vec::new();
            for b in w.layout.blocks() {
                targets.push(resolve_target_host_for_create(st, b.host.as_deref())?);
            }
            let mut pbs = prepare_layout_blocks(&w.layout, &st.identity.host_id, &st.identity.node_id)?;
            let pre_wid = mint_window_id();
            for pb in &mut pbs {
                pb.window_id = Some(pre_wid.clone());
            }
            total_blocks += pbs.len();
            prepared_windows.push((w.window_label.clone(), pbs, targets));
        }
        let held = st.runtime.held_block_count();
        st.model_store.read_locked(|store| {
            st.limits.check_sessions(store.sessions.len())?;
            st.limits.check_windows(0, req.initial_windows.len())?;
            st.limits.check_blocks(store.blocks.len() + held, total_blocks)?;
            for (_, pbs, _) in &prepared_windows {
                if st.limits.max_panes != 0 && pbs.len() > st.limits.max_panes as usize {
                    return Err(RpcError::new(
                        ErrorCode::Conflict,
                        format!(
                            "limit reached: initial window would have {} panes, more than maximum of {}",
                            pbs.len(),
                            st.limits.max_panes
                        ),
                    ));
                }
            }
            Ok(())
        })?;
        Ok((mint_session_id(), prepared_windows))
    })();

    let (session_id, mut prepared_windows) = match pre {
        Ok(v) => v,
        Err(e) => {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };

    // Spawn all initial PTYs (local or federated remote) outside `store_lock`.
    let mut local_spawned = Vec::new();
    let mut remote_spawned = Vec::new();
    for (_, pbs, targets) in &mut prepared_windows {
        match spawn_prepared_blocks(st, auth, &session_id, pbs, targets).await {
            Ok((loc, rem)) => {
                local_spawned.extend(loc);
                remote_spawned.extend(rem);
            }
            Err(e) => {
                cleanup_killed_ptys(st, &local_spawned);
                cleanup_remote_spawned(st, &remote_spawned);
                st.model_store
                    .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
                return Err(e);
            }
        }
    }
    let prepared_for_store: Vec<(Option<String>, Vec<PreparedBlock>)> = prepared_windows
        .into_iter()
        .map(|(wl, pbs, _)| (wl, pbs))
        .collect();

    let res = st.model_store.mutate_and_commit(
        StoreChange::Unrevisioned,
        |store| {
            let held = st.runtime.held_block_count();
            op_session_create(
                store,
                &st.limits,
                held,
                &req,
                session_id.clone(),
                prepared_for_store,
            )
        },
        |_store, op| {
            register_remote_routes(st, &remote_spawned);
            let val = to_json(&op.value);
            if let (Some(ref k), Ok(ref v)) = (req.idempotency_key.as_ref(), &val) {
                st.rpc_idempotency
                    .insert(&auth.identity, "session.create", k, v.clone());
            }
            st.event_bus.publish_batch(op.events.clone());
            origin.send_ws_response(st, val);
        },
        |err| origin.send_ws_response(st, Err(err.clone())),
    );

    match res {
        Ok(op) => {
            mark_live_ptys(st, &local_spawned);
            to_json(op.value)
        }
        Err(e) => {
            cleanup_killed_ptys(st, &local_spawned);
            cleanup_remote_spawned(st, &remote_spawned);
            Err(e)
        }
    }
}

pub(super) async fn handle_new_window(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    spec: &'static MethodSpec,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let pre = (|| -> Result<(NewWindowRequest, Vec<PreparedBlock>, Vec<ResolvedTargetHost>), RpcError> {
        let req: NewWindowRequest = parse_payload(payload)?;
        if let Some(ref k) = req.idempotency_key {
            RpcIdempotencyCache::validate_key(k)?;
        }
        let layout = req.resolved_layout().ok_or_else(|| {
            RpcError::new(ErrorCode::BadRequest, "session.new_window requires layout")
        })?;
        if let Some(ref wl) = req.window_label {
            validate_entity_label(wl)?;
        }
        let mut targets = Vec::new();
        for b in layout.blocks() {
            targets.push(resolve_target_host_for_create(st, b.host.as_deref())?);
        }
        let mut prepared = prepare_layout_blocks(&layout, &st.identity.host_id, &st.identity.node_id)?;
        let pre_wid = mint_window_id();
        for pb in &mut prepared {
            pb.window_id = Some(pre_wid.clone());
        }
        let held = st.runtime.held_block_count();
        st.model_store.read_locked(|store| {
            check_session_and_attach(st, store, origin, spec.name, spec.attach, Some(&req.session_id))?;
            if let Some(ref k) = req.idempotency_key {
                if st.rpc_idempotency.get(&auth.identity, spec.name, k).is_some() {
                    return Ok(());
                }
            }
            let sess = store
                .sessions
                .iter()
                .find(|s| s.session_id == req.session_id)
                .unwrap();
            st.limits.check_windows(sess.windows.len(), 1)?;
            st.limits.check_blocks(store.blocks.len() + held, prepared.len())?;
            if st.limits.max_panes != 0 && prepared.len() > st.limits.max_panes as usize {
                return Err(RpcError::new(
                    ErrorCode::Conflict,
                    format!(
                        "limit reached: window would have {} panes, more than maximum of {}",
                        prepared.len(),
                        st.limits.max_panes
                    ),
                ));
            }
            Ok(())
        })?;
        Ok((req, prepared, targets))
    })();

    let (req, mut prepared, targets) = match pre {
        Ok(v) => v,
        Err(e) => {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };

    if let Some(ref k) = req.idempotency_key {
        if let Some(cached) = st.rpc_idempotency.get(&auth.identity, spec.name, k) {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Ok(cached.clone())));
            return Ok(cached);
        }
    }

    let (spawned, remote_spawned) =
        match spawn_prepared_blocks(st, auth, &req.session_id, &mut prepared, &targets).await {
            Ok(s) => s,
            Err(e) => {
                st.model_store
                    .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
                return Err(e);
            }
        };

    let res = st.model_store.mutate_and_commit(
        StoreChange::SyncRevision,
        |store| {
            check_session_and_attach(st, store, origin, spec.name, spec.attach, Some(&req.session_id))?;
            let held = st.runtime.held_block_count();
            op_new_window(store, &st.limits, held, &req, prepared)
        },
        |_store, op| {
            register_remote_routes(st, &remote_spawned);
            if let Some(ref place) = op.focus_push {
                st.runtime.push_focus(&auth.identity, place.clone());
            }
            let val = to_json(&op.value);
            if let (Some(ref k), Ok(ref v)) = (req.idempotency_key.as_ref(), &val) {
                st.rpc_idempotency
                    .insert(&auth.identity, spec.name, k, v.clone());
            }
            st.event_bus.publish_batch(op.events.clone());
            origin.send_ws_response(st, val);
        },
        |err| origin.send_ws_response(st, Err(err.clone())),
    );

    match res {
        Ok(op) => {
            mark_live_ptys(st, &spawned);
            to_json(op.value)
        }
        Err(e) => {
            cleanup_killed_ptys(st, &spawned);
            cleanup_remote_spawned(st, &remote_spawned);
            Err(e)
        }
    }
}

pub(super) async fn handle_new_split(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    spec: &'static MethodSpec,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let pre = (|| -> Result<(NewSplitRequest, Vec<PreparedBlock>, Vec<ResolvedTargetHost>), RpcError> {
        let req: NewSplitRequest = parse_payload(payload)?;
        if let Some(ref k) = req.idempotency_key {
            RpcIdempotencyCache::validate_key(k)?;
        }
        let layout = req.resolved_layout().ok_or_else(|| {
            RpcError::new(ErrorCode::BadRequest, "session.new_split requires layout")
        })?;
        let mut targets = Vec::new();
        for b in layout.blocks() {
            targets.push(resolve_target_host_for_create(st, b.host.as_deref())?);
        }
        let mut prepared = prepare_layout_blocks(&layout, &st.identity.host_id, &st.identity.node_id)?;
        let held = st.runtime.held_block_count();
        let target_wid = st.model_store.read_locked(|store| {
            check_session_and_attach(st, store, origin, spec.name, spec.attach, Some(&req.session_id))?;
            if let Some(ref k) = req.idempotency_key {
                if st.rpc_idempotency.get(&auth.identity, spec.name, k).is_some() {
                    return Ok(None);
                }
            }
            let (twid, _, _) =
                validate_new_split_anchor(store, &st.limits, held, &req, prepared.len())?;
            Ok(Some(twid))
        })?;
        if let Some(twid) = target_wid {
            for pb in &mut prepared {
                pb.window_id = Some(twid.clone());
            }
        }
        Ok((req, prepared, targets))
    })();

    let (req, mut prepared, targets) = match pre {
        Ok(v) => v,
        Err(e) => {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };

    if let Some(ref k) = req.idempotency_key {
        if let Some(cached) = st.rpc_idempotency.get(&auth.identity, spec.name, k) {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Ok(cached.clone())));
            return Ok(cached);
        }
    }

    let (spawned, remote_spawned) =
        match spawn_prepared_blocks(st, auth, &req.session_id, &mut prepared, &targets).await {
            Ok(s) => s,
            Err(e) => {
                st.model_store
                    .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
                return Err(e);
            }
        };

    let res = st.model_store.mutate_and_commit(
        StoreChange::SyncRevision,
        |store| {
            check_session_and_attach(st, store, origin, spec.name, spec.attach, Some(&req.session_id))?;
            let held = st.runtime.held_block_count();
            op_new_split(store, &st.limits, held, &req, prepared)
        },
        |_store, op| {
            register_remote_routes(st, &remote_spawned);
            if let Some(ref place) = op.focus_push {
                st.runtime.push_focus(&auth.identity, place.clone());
            }
            let val = to_json(&op.value);
            if let (Some(ref k), Ok(ref v)) = (req.idempotency_key.as_ref(), &val) {
                st.rpc_idempotency
                    .insert(&auth.identity, spec.name, k, v.clone());
            }
            st.event_bus.publish_batch(op.events.clone());
            origin.send_ws_response(st, val);
        },
        |err| origin.send_ws_response(st, Err(err.clone())),
    );

    match res {
        Ok(op) => {
            mark_live_ptys(st, &spawned);
            to_json(op.value)
        }
        Err(e) => {
            cleanup_killed_ptys(st, &spawned);
            cleanup_remote_spawned(st, &remote_spawned);
            Err(e)
        }
    }
}

pub(super) async fn handle_new_layer(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    spec: &'static MethodSpec,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let pre = (|| -> Result<(NewLayerRequest, Vec<PreparedBlock>, Vec<ResolvedTargetHost>), RpcError> {
        let req: NewLayerRequest = parse_payload(payload)?;
        if let Some(ref k) = req.idempotency_key {
            RpcIdempotencyCache::validate_key(k)?;
        }
        let layout = req.resolved_layout().ok_or_else(|| {
            RpcError::new(ErrorCode::BadRequest, "session.new_layer requires layout")
        })?;
        let mut targets = Vec::new();
        for b in layout.blocks() {
            targets.push(resolve_target_host_for_create(st, b.host.as_deref())?);
        }
        let mut prepared = prepare_layout_blocks(&layout, &st.identity.host_id, &st.identity.node_id)?;
        let held = st.runtime.held_block_count();
        let target_wid = st.model_store.read_locked(|store| {
            check_session_and_attach(st, store, origin, spec.name, spec.attach, Some(&req.session_id))?;
            if let Some(ref k) = req.idempotency_key {
                if st.rpc_idempotency.get(&auth.identity, spec.name, k).is_some() {
                    return Ok(None);
                }
            }
            let (widx, _) =
                validate_new_layer_target(store, &st.limits, held, &req, prepared.len())?;
            let wid = store
                .sessions
                .iter()
                .find(|s| s.session_id == req.session_id)
                .and_then(|s| s.windows.get(widx))
                .map(|w| w.window_id.clone());
            Ok(wid)
        })?;
        if let Some(twid) = target_wid {
            for pb in &mut prepared {
                pb.window_id = Some(twid.clone());
            }
        }
        Ok((req, prepared, targets))
    })();

    let (req, mut prepared, targets) = match pre {
        Ok(v) => v,
        Err(e) => {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };

    if let Some(ref k) = req.idempotency_key {
        if let Some(cached) = st.rpc_idempotency.get(&auth.identity, spec.name, k) {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Ok(cached.clone())));
            return Ok(cached);
        }
    }

    let (spawned, remote_spawned) =
        match spawn_prepared_blocks(st, auth, &req.session_id, &mut prepared, &targets).await {
            Ok(s) => s,
            Err(e) => {
                st.model_store
                    .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
                return Err(e);
            }
        };

    let res = st.model_store.mutate_and_commit(
        StoreChange::SyncRevision,
        |store| {
            check_session_and_attach(st, store, origin, spec.name, spec.attach, Some(&req.session_id))?;
            let held = st.runtime.held_block_count();
            op_new_layer(store, &st.limits, held, &req, prepared)
        },
        |_store, op| {
            register_remote_routes(st, &remote_spawned);
            if let Some(ref place) = op.focus_push {
                st.runtime.push_focus(&auth.identity, place.clone());
            }
            let val = to_json(&op.value);
            if let (Some(ref k), Ok(ref v)) = (req.idempotency_key.as_ref(), &val) {
                st.rpc_idempotency
                    .insert(&auth.identity, spec.name, k, v.clone());
            }
            st.event_bus.publish_batch(op.events.clone());
            origin.send_ws_response(st, val);
        },
        |err| origin.send_ws_response(st, Err(err.clone())),
    );

    match res {
        Ok(op) => {
            mark_live_ptys(st, &spawned);
            to_json(op.value)
        }
        Err(e) => {
            cleanup_killed_ptys(st, &spawned);
            cleanup_remote_spawned(st, &remote_spawned);
            Err(e)
        }
    }
}

pub(super) async fn handle_new_block(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    spec: &'static MethodSpec,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let pre = (|| -> Result<(NewBlockRequest, PreparedBlock, ResolvedTargetHost), RpcError> {
        let req: NewBlockRequest = parse_payload(payload)?;
        if let Some(ref k) = req.idempotency_key {
            RpcIdempotencyCache::validate_key(k)?;
        }
        let target = resolve_target_host_for_create(st, req.host.as_deref())?;
        let (creator_name, flavor, default_short) = validate_flavor(&req.flavor)?;
        let panel_config = validate_panel_config(req.panel_config.as_ref())
            .map_err(|msg| RpcError::new(ErrorCode::BadRequest, msg))?;
        let label = match req.label.as_deref() {
            Some(l) => {
                let clean = validate_entity_label(l)?;
                if clean.is_empty() {
                    default_short
                } else {
                    clean
                }
            }
            None => default_short,
        };
        let prepared = PreparedBlock {
            block_id: mint_block_id(),
            label,
            creator_name,
            flavor,
            host_id: st.identity.host_id.clone(),
            node_id: st.identity.node_id.clone(),
            window_id: None,
            options: req.options.clone(),
            panel_config,
            created_at_ms: now_ms(),
        };
        let held = st.runtime.held_block_count();
        st.model_store.read_locked(|store| {
            check_session_and_attach(st, store, origin, spec.name, spec.attach, Some(&req.session_id))?;
            if let Some(ref k) = req.idempotency_key {
                if st.rpc_idempotency.get(&auth.identity, spec.name, k).is_some() {
                    return Ok(());
                }
            }
            st.limits.check_blocks(store.blocks.len() + held, 1)?;
            Ok(())
        })?;
        Ok((req, prepared, target))
    })();

    let (req, mut prepared, target) = match pre {
        Ok(v) => v,
        Err(e) => {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };

    if let Some(ref k) = req.idempotency_key {
        if let Some(cached) = st.rpc_idempotency.get(&auth.identity, spec.name, k) {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Ok(cached.clone())));
            return Ok(cached);
        }
    }

    let (spawned, remote_spawned) = match spawn_prepared_blocks(
        st,
        auth,
        &req.session_id,
        std::slice::from_mut(&mut prepared),
        std::slice::from_ref(&target),
    )
    .await
    {
        Ok(s) => s,
        Err(e) => {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };

    let res = st.model_store.mutate_and_commit(
        StoreChange::Unrevisioned,
        |store| {
            check_session_and_attach(st, store, origin, spec.name, spec.attach, Some(&req.session_id))?;
            let held = st.runtime.held_block_count();
            op_new_block(store, &st.limits, held, &req.session_id, prepared)
        },
        |_store, op| {
            register_remote_routes(st, &remote_spawned);
            let mut events = op.events.clone();
            // Rex: an attached (joined) caller becomes owner of the new detached block.
            if let Some(cid) = origin.ws_client_id() {
                let (_, is_joined) = st.event_bus.attachment_state(cid, Some(&req.session_id));
                if is_joined {
                    let (_, owner_ev) = st.runtime.own_blocks(
                        &req.session_id,
                        cid,
                        std::slice::from_ref(&op.value.block_id),
                        OwnMode::Take,
                        "create",
                    );
                    st.event_bus.record_owned_block(cid, op.value.block_id.clone());
                    events.extend(owner_ev);
                }
            }
            let val = to_json(&op.value);
            if let (Some(ref k), Ok(ref v)) = (req.idempotency_key.as_ref(), &val) {
                st.rpc_idempotency
                    .insert(&auth.identity, spec.name, k, v.clone());
            }
            st.event_bus.publish_batch(events);
            origin.send_ws_response(st, val);
        },
        |err| origin.send_ws_response(st, Err(err.clone())),
    );

    match res {
        Ok(op) => {
            mark_live_ptys(st, &spawned);
            to_json(op.value)
        }
        Err(e) => {
            cleanup_killed_ptys(st, &spawned);
            cleanup_remote_spawned(st, &remote_spawned);
            Err(e)
        }
    }
}

// ---------------------------------------------------------------------------
// Undo Close (`client.undo_close`)
// ---------------------------------------------------------------------------

pub(super) fn handle_undo_close(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    if let Err(e) = parse_payload::<Empty>(payload) {
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
        return Err(e);
    }
    let Some(client_id) = origin.ws_client_id() else {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            "client.undo_close is ws only",
        ));
    };

    let (popped, expired_kills, expired_events) = st.runtime.pop_undo(client_id);
    if !expired_events.is_empty() {
        st.event_bus.publish_batch(expired_events);
    }
    cleanup_killed_ptys(st, &expired_kills);

    let Some(item) = popped else {
        let err = RpcError::new(ErrorCode::NotFound, "nothing to undo");
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, Err(err.clone())));
        return Err(err);
    };

    let item_for_rollback = item.clone();
    let change = match item {
        UndoItem::Session(_) => StoreChange::Unrevisioned,
        UndoItem::Block(_) | UndoItem::Window(_) => StoreChange::SyncRevision,
    };

    let res = st.model_store.mutate_and_commit(
        change,
        |store| match item {
            UndoItem::Block(held) => {
                let op = op_undo_restore_block(store, &st.limits, held)?;
                let (sid, wid, bid) = op.value;
                Ok((
                    UndoCloseResponse {
                        session_id: Some(sid.clone()),
                        window_id: Some(wid),
                        block_id: Some(bid.clone()),
                    },
                    op.events,
                    op.focus_push,
                    Some((sid, vec![bid])),
                ))
            }
            UndoItem::Window(held) => {
                let op = op_undo_restore_window(store, &st.limits, held)?;
                let (sid, wid, bids) = op.value;
                Ok((
                    UndoCloseResponse {
                        session_id: Some(sid.clone()),
                        window_id: Some(wid),
                        block_id: None,
                    },
                    op.events,
                    op.focus_push,
                    Some((sid, bids)),
                ))
            }
            UndoItem::Session(held) => {
                let op = op_undo_restore_session(store, &st.limits, held)?;
                Ok((
                    UndoCloseResponse {
                        session_id: Some(op.value),
                        window_id: None,
                        block_id: None,
                    },
                    op.events,
                    op.focus_push,
                    None,
                ))
            }
        },
        |_store, (resp, events, focus_push, own_target)| {
            let mut all_events = events.clone();
            if let Some((sid, bids)) = own_target {
                let (_, owner_ev) =
                    st.runtime
                        .own_blocks(sid, client_id, bids, OwnMode::Take, "undo");
                for bid in bids {
                    st.event_bus.record_owned_block(client_id, bid.clone());
                }
                all_events.extend(owner_ev);
            }
            if let Some(ref place) = focus_push {
                st.runtime.push_focus(&auth.identity, place.clone());
            }
            st.event_bus.publish_batch(all_events);
            origin.send_ws_response(st, to_json(resp));
        },
        |err| {
            // Put the item back if restore failed (e.g. session was destroyed or limit hit).
            st.runtime.push_undo(client_id, item_for_rollback);
            origin.send_ws_response(st, Err(err.clone()));
        },
    );

    res.and_then(|(resp, _, _, _)| to_json(resp))
}
