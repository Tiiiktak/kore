//! Unified v2.1 RPC dispatcher serving `/ws` `RequestFrame`, `POST /api/v2/call/:method`,
//! and read-only REST aliases (`GET /api/v2/{sessions,sessions/:id/view,sessions/:id/blocks,clients,help,status}`)
//! (`PROTOCOL_V2.md` §Errors and CLI exit codes, §Kore surface).
//!
//! Enforces the exact 6-step validation order centrally before any method runs:
//! 1. Method / block-method existence (`method_not_found`) + surface check.
//! 2. `MethodSpec::access` (`Access::allows`) + Share Link allowlist & scope (`refused`).
//! 3. Strict payload deserialization via `parse_payload` (`bad_request`, never 422).
//! 4. Session existence check (`session_not_found`).
//! 5. `MethodSpec::attach` attachment check (`conflict` or `bad_request`).
//! 6. Execution + 15s idempotency cache for create methods, holding `ModelStore::store_lock`
//!    across state mutations/reads, Control Lane event publication, and WS response enqueueing
//!    (Ordering Rule 2).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{Extension, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use kore_proto::model::{mode_bits, BlockStatus, PaneSize};
use kore_proto::object_model::{
    canonical_terminal_name, is_terminal_creator, method as lookup_method, parse_payload,
    resolve_block_host, Attach, AttachAllRequest, AttachedSession, BlockApi, BlockCloseRequest,
    BlockCreator, BlockCreatorListResponse, BlockEntity, BlockEventRequest, BlockId, BlockListing,
    BlockMethodRequest, BlockMethodSpec, BlockOwnersResponse, BlockRequest, BlockView,
    BootstrapRequest, BootstrapResponse, CallerKind, ClientId, ClientInspectRequest,
    ClientInspectResponse, ClientListRequest, ClientPerformRequest, ClientPerformResponse,
    ClientPerformRequestedPayload, ClientPerformedPayload, ClientReplyRequest,
    ClientSetLabelRequest, CloseWindowRequest, ConfigReloadResponse, ConfigStatus,
    DataConnectRequest, DescribeBlockResponse, DisownBlockRequest, Empty, ErrorCode, Event, Flavor,
    FloatBlockRequest, FocusDirectionRequest, FocusHistoryReverseRequest,
    FocusHistoryReverseResponse, FocusPlace, FocusWindowRequest, HostCandidate, HostId,
    HostsChangedPayload, HostsPutRequest, HostsRemoveRequest, InputDedupKey, InputEvent,
    InputVerdict, KeymapChangedPayload, LayerRequest, ListBlocksResponse, ListClientsResponse,
    Listener, LocalPty, MethodSpec, MoveBlockRequest, MoveWindowRequest, NamedBlockMethodRequest,
    NewBlockRequest, NewLayerRequest, NewSplitRequest, NewWindowRequest, ObjectModelStore,
    OwnBlockRequest, OwnMode, Placement, PrincipalIdentity, ResizeLayerRequest, ResizePaneRequest,
    RestackLayerRequest, RpcError, ServerStatus, ServerStopRequest, ServerVersion, ServerWhoami,
    SessionAttachResponse, SessionCreateRequest, SessionDestroyRequest, SessionId,
    SessionListResponse, SessionMoveRequest, SessionRequest, SessionSetLabelRequest,
    SessionSummary, SetBlockLabelRequest, SetLayerStateRequest, SetWindowLabelRequest,
    SizeChangedPayload, StoreChange, Surface, SwapBlocksRequest, TargetCompleteRequest,
    TargetResolveRequest, TerminalBlobReadArgs, TerminalCaptureArgs, TerminalFormatArgs,
    TerminalFormatResult, TerminalProcessResult, TerminalPwdResult, TerminalRenameArgs,
    TerminalResizeArgs, TerminalSendKeyArgs, TerminalSetEphemeralArgs, TerminalSizeResult,
    TerminalTitleResult, TerminalWakeResult, TerminalWriteArgs, TerminalWriteResult,
    TransferWindowRequest, UndoCloseResponse, WrapRequest, ZoomBlockRequest,
    BOOTSTRAP_DATA_TICKET_KINDS_MAX, CLIENT_LABEL_MAX_BYTES, FORMAT_MAX_BYTES,
    IDEMPOTENCY_KEY_MAX_BYTES, IDEMPOTENCY_TTL_SECS, KORE_API_MIN_REVISION, KORE_API_REVISION,
    MAX_MESSAGE_BYTES, METHODS, SHARE_TERMINAL_METHODS, TERMINAL_CREATOR, TERMINAL_EVENTS,
    TERMINAL_METHODS, TERMINAL_SHELL_FLAVOR,
};
use kore_proto::APP_VERSION;
use kore_pty::CreateBlockOpts;
use serde_json::{json, Value};

use crate::api::TokenQ;
use crate::auth::{authenticate_request, AuthContext, UdsPeerCred};
use crate::event_bus::unix_secs_to_rfc3339;
use crate::identity::mint_uuid_v7_string;
use crate::object_ops::{
    mint_block_id, mint_session_id, mint_window_id, now_ms, op_block_close, op_close_layer,
    op_close_window, op_detach_block, op_float_block, op_focus_block, op_focus_direction,
    op_focus_step_pane, op_focus_step_window, op_focus_window, op_move_block, op_move_window,
    op_new_block, op_new_layer, op_new_split, op_new_window, op_resize_layer, op_resize_pane,
    op_restack_layer, op_session_create, op_session_destroy, op_session_move,
    op_session_set_label, op_set_block_label, op_set_layer_state, op_set_window_label,
    op_swap_blocks, op_transfer_window, op_undo_restore_block, op_undo_restore_session,
    op_undo_restore_window, op_zoom_block, prepare_layout_blocks, validate_entity_label,
    validate_flavor, validate_new_layer_target, validate_new_split_anchor, PreparedBlock,
};
use crate::runtime_state::UndoItem;
use crate::server::{DaemonState, IsLocalUds};
use crate::target::{complete_targets, resolve_targets};

/// Short-lived (15s) idempotency cache for the 5 v2.1 create methods
/// (`session.create`, `session.new_window`, `session.new_split`,
/// `session.new_block`, `session.new_layer`).
#[derive(Default, Clone)]
pub struct RpcIdempotencyCache {
    entries: Arc<Mutex<HashMap<(PrincipalIdentity, String, String), (Instant, Value)>>>,
}

impl RpcIdempotencyCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn validate_key(key: &str) -> Result<(), RpcError> {
        if key.is_empty()
            || key.len() > IDEMPOTENCY_KEY_MAX_BYTES
            || key.chars().any(char::is_control)
        {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                format!("idempotency_key must be 1..={IDEMPOTENCY_KEY_MAX_BYTES} bytes with no control characters"),
            ));
        }
        Ok(())
    }

    pub fn get(&self, principal: &PrincipalIdentity, method: &str, key: &str) -> Option<Value> {
        let ttl = Duration::from_secs(IDEMPOTENCY_TTL_SECS);
        let now = Instant::now();
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|_, (ts, _)| now.duration_since(*ts) <= ttl);
        g.get(&(principal.clone(), method.to_string(), key.to_string()))
            .map(|(_, v)| v.clone())
    }

    pub fn insert(&self, principal: &PrincipalIdentity, method: &str, key: &str, value: Value) {
        let ttl = Duration::from_secs(IDEMPOTENCY_TTL_SECS);
        let now = Instant::now();
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|_, (ts, _)| now.duration_since(*ts) <= ttl);
        if g.len() >= 1024 {
            if let Some(oldest) = g
                .iter()
                .min_by_key(|(_, (ts, _))| *ts)
                .map(|(k, _)| k.clone())
            {
                g.remove(&oldest);
            }
        }
        g.insert(
            (principal.clone(), method.to_string(), key.to_string()),
            (now, value),
        );
    }
}

/// Transport origin of an RPC call.
#[derive(Debug, Clone)]
pub enum RpcOrigin {
    /// Over `/ws` on a registered control connection.
    Ws {
        client_id: ClientId,
        conn_id: u64,
        dedup_key: InputDedupKey,
        request_id: String,
    },
    /// Over HTTP `POST /api/v2/call/:method` or a read-only `GET` alias
    /// (transient `kind: cli` `attach_all` principal).
    Rest,
}

impl RpcOrigin {
    pub fn is_rest(&self) -> bool {
        matches!(self, RpcOrigin::Rest)
    }

    pub fn ws_client_id(&self) -> Option<&ClientId> {
        match self {
            RpcOrigin::Ws { client_id, .. } => Some(client_id),
            RpcOrigin::Rest => None,
        }
    }

    fn send_ws_response(&self, st: &DaemonState, outcome: Result<Value, RpcError>) {
        if let RpcOrigin::Ws {
            client_id,
            conn_id,
            request_id,
            ..
        } = self
        {
            st.event_bus
                .send_response(client_id, *conn_id, request_id.clone(), outcome);
        }
    }
}

/// Resolved target of a method call (either a registry method or a named `<creator>.<method>`).
enum ResolvedMethod {
    Control(&'static MethodSpec),
    NamedTerminal { method_name: &'static str },
}

fn resolve_method(raw: &str) -> Result<ResolvedMethod, RpcError> {
    if let Some(spec) = lookup_method(raw) {
        return Ok(ResolvedMethod::Control(spec));
    }
    if let Some((creator, m)) = raw.rsplit_once('.') {
        if is_terminal_creator(creator) {
            if let Some(&canonical) = TERMINAL_METHODS.iter().find(|&&tm| tm == m) {
                return Ok(ResolvedMethod::NamedTerminal {
                    method_name: canonical,
                });
            }
        }
    }
    Err(RpcError::new(
        ErrorCode::MethodNotFound,
        format!("unknown method {raw:?}"),
    ))
}

/// Routes for `POST /api/v2/call/:method` and the 6 v2.1 read-only REST aliases.
pub fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/api/v2/call/:method", post(api_rpc_call))
        .route("/api/v2/sessions", get(api_alias_sessions))
        .route("/api/v2/sessions/:session_id/view", get(api_alias_session_view))
        .route(
            "/api/v2/sessions/:session_id/blocks",
            get(api_alias_session_blocks),
        )
        .route("/api/v2/clients", get(api_alias_clients))
        .route("/api/v2/help", get(api_alias_help))
        .route("/api/v2/status", get(api_alias_status))
}

fn rpc_http_response(outcome: Result<Value, RpcError>) -> Response {
    match outcome {
        Ok(val) => (StatusCode::OK, Json(val)).into_response(),
        Err(err) => {
            let status =
                StatusCode::from_u16(err.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            (status, Json(json!({ "error": err }))).into_response()
        }
    }
}

async fn api_rpc_call(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    peer_cred: Option<Extension<Option<UdsPeerCred>>>,
    AxumPath(method): AxumPath<String>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    body: Bytes,
) -> Response {
    let cred = peer_cred.and_then(|e| e.0);
    let auth = match authenticate_request(&st, &headers, is_uds, cred, q.token.as_deref()) {
        Ok(a) => a,
        Err(e) => return rpc_http_response(Err(e)),
    };
    let payload = if body.is_empty() {
        None
    } else {
        match serde_json::from_slice::<Value>(&body) {
            Ok(v) => Some(v),
            Err(e) => {
                // Contract: REST never answers 422 on parse failure; always 400 bad_request.
                return rpc_http_response(Err(RpcError::new(
                    ErrorCode::BadRequest,
                    e.to_string(),
                )));
            }
        }
    };
    let res = dispatch_rpc(&st, &auth, &RpcOrigin::Rest, &method, payload.as_ref()).await;
    rpc_http_response(res)
}

async fn api_alias_sessions(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    peer_cred: Option<Extension<Option<UdsPeerCred>>>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> Response {
    let cred = peer_cred.and_then(|e| e.0);
    let auth = match authenticate_request(&st, &headers, is_uds, cred, q.token.as_deref()) {
        Ok(a) => a,
        Err(e) => return rpc_http_response(Err(e)),
    };
    rpc_http_response(dispatch_rpc(&st, &auth, &RpcOrigin::Rest, "session.list", None).await)
}

async fn api_alias_session_view(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    peer_cred: Option<Extension<Option<UdsPeerCred>>>,
    AxumPath(session_id): AxumPath<String>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> Response {
    let cred = peer_cred.and_then(|e| e.0);
    let auth = match authenticate_request(&st, &headers, is_uds, cred, q.token.as_deref()) {
        Ok(a) => a,
        Err(e) => return rpc_http_response(Err(e)),
    };
    let payload = json!({ "session_id": session_id });
    rpc_http_response(
        dispatch_rpc(
            &st,
            &auth,
            &RpcOrigin::Rest,
            "session.view",
            Some(&payload),
        )
        .await,
    )
}

async fn api_alias_session_blocks(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    peer_cred: Option<Extension<Option<UdsPeerCred>>>,
    AxumPath(session_id): AxumPath<String>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> Response {
    let cred = peer_cred.and_then(|e| e.0);
    let auth = match authenticate_request(&st, &headers, is_uds, cred, q.token.as_deref()) {
        Ok(a) => a,
        Err(e) => return rpc_http_response(Err(e)),
    };
    let payload = json!({ "session_id": session_id });
    rpc_http_response(
        dispatch_rpc(
            &st,
            &auth,
            &RpcOrigin::Rest,
            "session.list_blocks",
            Some(&payload),
        )
        .await,
    )
}

async fn api_alias_clients(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    peer_cred: Option<Extension<Option<UdsPeerCred>>>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> Response {
    let cred = peer_cred.and_then(|e| e.0);
    let auth = match authenticate_request(&st, &headers, is_uds, cred, q.token.as_deref()) {
        Ok(a) => a,
        Err(e) => return rpc_http_response(Err(e)),
    };
    rpc_http_response(dispatch_rpc(&st, &auth, &RpcOrigin::Rest, "client.list", None).await)
}

async fn api_alias_help(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    peer_cred: Option<Extension<Option<UdsPeerCred>>>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> Response {
    let cred = peer_cred.and_then(|e| e.0);
    let auth = match authenticate_request(&st, &headers, is_uds, cred, q.token.as_deref()) {
        Ok(a) => a,
        Err(e) => return rpc_http_response(Err(e)),
    };
    rpc_http_response(dispatch_rpc(&st, &auth, &RpcOrigin::Rest, "help.all", None).await)
}

async fn api_alias_status(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    peer_cred: Option<Extension<Option<UdsPeerCred>>>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> Response {
    let cred = peer_cred.and_then(|e| e.0);
    let auth = match authenticate_request(&st, &headers, is_uds, cred, q.token.as_deref()) {
        Ok(a) => a,
        Err(e) => return rpc_http_response(Err(e)),
    };
    rpc_http_response(dispatch_rpc(&st, &auth, &RpcOrigin::Rest, "server.status", None).await)
}

/// Dispatch one `/ws` `RequestFrame` and atomically queue its `ResponseFrame`
/// on the connection's Control Lane under `ModelStore::store_lock` (Ordering Rule 2).
#[allow(clippy::too_many_arguments)]
pub async fn dispatch_ws_request(
    st: &DaemonState,
    auth: &AuthContext,
    client_id: &ClientId,
    conn_id: u64,
    dedup_key: &InputDedupKey,
    request_id: String,
    method: &str,
    payload: Option<&Value>,
) {
    let origin = RpcOrigin::Ws {
        client_id: client_id.clone(),
        conn_id,
        dedup_key: dedup_key.clone(),
        request_id,
    };
    let _ = dispatch_rpc(st, auth, &origin, method, payload).await;
}

/// Look up whether a method is ordered (Ordering Rule 6). Unknown methods return `false`.
pub fn is_ordered_method(name: &str) -> bool {
    lookup_method(name).is_some_and(|m| m.ordered)
}

fn check_share_scope_fields(
    auth: &AuthContext,
    session_id: Option<&SessionId>,
    block_id: Option<&BlockId>,
) -> Result<(), RpcError> {
    if auth.caller != CallerKind::Share {
        return Ok(());
    }
    let Some(ref share) = auth.share_scope else {
        return Err(RpcError::new(
            ErrorCode::Refused,
            "share principal has no valid scope",
        ));
    };
    if let Some(sid) = session_id {
        if sid != &share.session_id {
            return Err(RpcError::new(
                ErrorCode::Refused,
                "share link is restricted to its shared session",
            ));
        }
    }
    if let Some(bid) = block_id {
        if bid != &share.block_id {
            return Err(RpcError::new(
                ErrorCode::Refused,
                "share link is restricted to its shared block",
            ));
        }
    }
    Ok(())
}

fn check_session_and_attach(
    st: &DaemonState,
    store: &ObjectModelStore,
    origin: &RpcOrigin,
    method_name: &str,
    attach: Attach,
    session_id: Option<&SessionId>,
) -> Result<(), RpcError> {
    if let Some(sid) = session_id {
        if !store.sessions.iter().any(|s| &s.session_id == sid) {
            return Err(RpcError::new(
                ErrorCode::SessionNotFound,
                format!("no session {sid}"),
            ));
        }
    }
    match origin {
        RpcOrigin::Rest => {
            if attach == Attach::Joined {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    format!("{method_name} requires a joined WebSocket connection"),
                ));
            }
            Ok(())
        }
        RpcOrigin::Ws { client_id, .. } => {
            let (has_scope, is_joined) = st.event_bus.attachment_state(client_id, session_id);
            match attach {
                Attach::None => Ok(()),
                Attach::Any => {
                    if has_scope || is_joined {
                        Ok(())
                    } else {
                        Err(RpcError::new(
                            ErrorCode::Conflict,
                            format!("{method_name}: client is not attached to session"),
                        ))
                    }
                }
                Attach::IfGiven => {
                    if session_id.is_none() || has_scope || is_joined {
                        Ok(())
                    } else {
                        Err(RpcError::new(
                            ErrorCode::Conflict,
                            format!("{method_name}: client is not attached to session"),
                        ))
                    }
                }
                Attach::Joined => {
                    if is_joined {
                        Ok(())
                    } else {
                        let code = if method_name == "data.connect" {
                            ErrorCode::Conflict
                        } else {
                            ErrorCode::BadRequest
                        };
                        Err(RpcError::new(
                            code,
                            format!("{method_name}: client must join session with session.attach"),
                        ))
                    }
                }
            }
        }
    }
}

fn is_ws_attached_to_session(
    st: &DaemonState,
    origin: &RpcOrigin,
    session_id: &SessionId,
) -> bool {
    let Some(cid) = origin.ws_client_id() else {
        return false;
    };
    let (has_scope, is_joined) = st.event_bus.attachment_state(cid, Some(session_id));
    has_scope || is_joined
}

fn host_candidates(st: &DaemonState) -> Vec<HostCandidate> {
    let mut out = vec![HostCandidate {
        node_id: st.identity.node_id.clone(),
        label: Some(st.label.clone()),
        endpoints: if st.bind_port > 0 {
            vec![format!("{}:{}", st.self_ip, st.bind_port)]
        } else {
            Vec::new()
        },
        host_id: Some(st.identity.host_id.clone()),
        legacy_alias: Some(st.identity.legacy_host_name.clone()),
    }];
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

fn resolve_target_host_for_create(st: &DaemonState, host: Option<&str>) -> Result<(), RpcError> {
    let Some(q) = host else {
        return Ok(());
    };
    let candidates = host_candidates(st);
    let resolved = resolve_block_host(q, &candidates)?;
    if resolved != st.identity.node_id {
        return Err(RpcError::new(
            ErrorCode::HostUnreachable,
            format!("remote node {} is not reachable", resolved.0),
        ));
    }
    Ok(())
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

async fn spawn_local_ptys(
    st: &DaemonState,
    session_id: &SessionId,
    prepared: &[PreparedBlock],
) -> Result<Vec<BlockId>, RpcError> {
    let mut spawned: Vec<BlockId> = Vec::with_capacity(prepared.len());
    for pb in prepared {
        let opts = parse_pty_opts_from_prepared(st, session_id, pb);
        if let Err(e) = st.pty.create_block(opts).await {
            for bid in spawned {
                let _ = st.pty.kill_block(bid.as_str());
                st.model_store.set_local_pty(bid, None);
            }
            return Err(RpcError::new(
                ErrorCode::Internal,
                format!("spawn terminal block failed: {e}"),
            ));
        }
        spawned.push(pb.block_id.clone());
    }
    Ok(spawned)
}

fn cleanup_killed_ptys(st: &DaemonState, block_ids: &[BlockId]) {
    for bid in block_ids {
        let _ = st.pty.kill_block(bid.as_str());
        st.model_store.set_local_pty(bid.clone(), None);
        st.input_dedup
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .purge_block(bid.as_str());
    }
}

fn mark_live_ptys(st: &DaemonState, block_ids: &[BlockId]) {
    let home = Some(st.identity.node_id.clone());
    for bid in block_ids {
        st.model_store
            .set_local_pty(bid.clone(), Some(LocalPty::Live { home: home.clone() }));
    }
}

fn build_server_status(
    st: &DaemonState,
    store: &ObjectModelStore,
    foreign_count: u64,
) -> ServerStatus {
    let mut listeners = Vec::new();
    let sock = st
        .model_store
        .path()
        .parent()
        .map(|p| p.join("daemon.sock"))
        .unwrap_or_else(|| std::path::PathBuf::from("daemon.sock"));
    listeners.push(Listener {
        endpoint: format!("unix://{}", sock.display()),
        transport: "unix".into(),
        addresses: vec![sock.display().to_string()],
        admission: Some("peer_uid".into()),
        primary: Some(true),
    });
    if st.bind_port > 0 {
        listeners.push(Listener {
            endpoint: format!("http://{}:{}", st.self_ip, st.bind_port),
            transport: "tcp".into(),
            addresses: vec![format!("{}:{}", st.self_ip, st.bind_port)],
            admission: Some("bearer_token".into()),
            primary: Some(false),
        });
    }
    ServerStatus {
        pid: std::process::id() as i64,
        instance_id: st.identity.node_id.0.clone(),
        host_id: st.identity.host_id.clone(),
        started_at: unix_secs_to_rfc3339(st.started_epoch),
        exit_empty: false,
        session_count: store.sessions.len() as u64,
        config: ConfigStatus {
            generation: st.runtime.config_generation(),
            hash: st.hosts_store.hash(),
        },
        api_revision: Some(KORE_API_REVISION),
        api_min_revision: Some(KORE_API_MIN_REVISION),
        listeners,
        tailscale: None,
        pairing: None,
        version: Some(APP_VERSION.to_string()),
        boot_id: Some(st.boot_id.clone()),
        node_id: Some(st.identity.node_id.clone()),
        foreign_blocks: (foreign_count > 0).then_some(foreign_count),
    }
}

fn build_session_view(
    st: &DaemonState,
    store: &ObjectModelStore,
    session_id: &SessionId,
) -> Result<kore_proto::object_model::SessionView, RpcError> {
    let sess = store
        .sessions
        .iter()
        .find(|s| &s.session_id == session_id)
        .ok_or_else(|| {
            RpcError::new(ErrorCode::SessionNotFound, format!("no session {session_id}"))
        })?;
    let view = sess.view(&|bid| {
        if let Some(b) = store.block(bid) {
            block_entity_to_view(st, store, b)
        } else {
            BlockView {
                block_id: bid.clone(),
                ..BlockView::default()
            }
        }
    });
    Ok(view)
}

fn block_entity_to_view(
    st: &DaemonState,
    store: &ObjectModelStore,
    b: &BlockEntity,
) -> BlockView {
    let is_local = store.is_local(b);
    BlockView {
        block_id: b.block_id.clone(),
        label: b.label.clone(),
        creator_name: b.creator_name.clone(),
        flavor: b.flavor.clone(),
        host_id: b.host_id.clone(),
        owner: st.runtime.block_owner(&b.block_id),
        reachable: if is_local { None } else { Some(true) },
        node_id: if is_local { None } else { b.node_id.clone() },
    }
}

fn block_entity_to_listing(
    st: &DaemonState,
    store: &ObjectModelStore,
    b: &BlockEntity,
) -> BlockListing {
    let is_local = store.is_local(b);
    let sess = store.sessions.iter().find(|s| s.session_id == b.session_id);
    let window_id = sess
        .and_then(|s| s.window_of(&b.block_id))
        .map(|w| w.window_id.clone());
    let placement = if window_id.is_some() {
        Placement::Placed
    } else {
        Placement::Detached
    };
    BlockListing {
        block_id: b.block_id.clone(),
        label: b.label.clone(),
        creator_name: b.creator_name.clone(),
        flavor: b.flavor.clone(),
        host_id: b.host_id.clone(),
        placement,
        window_id,
        owner: st.runtime.block_owner(&b.block_id),
        reachable: if is_local { None } else { Some(true) },
        node_id: if is_local { None } else { b.node_id.clone() },
    }
}

fn terminal_block_api() -> BlockApi {
    let mut methods = BTreeMap::new();
    for &m in TERMINAL_METHODS {
        methods.insert(m.to_string(), BlockMethodSpec::default());
    }
    let mut events = BTreeMap::new();
    for e in TERMINAL_EVENTS {
        if e.supported {
            events.insert(e.name.to_string(), json!({}));
        }
    }
    BlockApi { methods, events }
}

fn kore_terminal_creator(host_id: HostId) -> BlockCreator {
    BlockCreator {
        name: TERMINAL_CREATOR.to_string(),
        title: "Terminal".to_string(),
        description: "Interactive PTY terminal powered by libghostty-vt".to_string(),
        flavors: vec![Flavor {
            name: "shell".to_string(),
            flavor: TERMINAL_SHELL_FLAVOR.to_string(),
            title: "Shell".to_string(),
            description: "Interactive login shell or command PTY".to_string(),
            options_schema: Some(json!({
                "type": "object",
                "properties": {
                    "cwd": { "type": "string" },
                    "command": { "type": "array", "items": { "type": "string" } },
                    "env": { "type": "object", "additionalProperties": { "type": "string" } },
                    "exit": { "type": "string", "enum": ["close", "keep_open"] }
                }
            })),
        }],
        api: terminal_block_api(),
        host_id,
        features: vec!["pty".into(), "scrollback".into(), "osc7501".into(), "osc7577".into()],
    }
}

fn build_help_all() -> Value {
    let methods: serde_json::Map<String, Value> = METHODS
        .iter()
        .map(|m| {
            (
                m.name.to_string(),
                json!({
                    "ordered": m.ordered,
                    "surface": match m.surface {
                        Surface::Both => "both",
                        Surface::WsOnly => "ws_only",
                    },
                }),
            )
        })
        .collect();
    let term_methods: serde_json::Map<String, Value> = TERMINAL_METHODS
        .iter()
        .map(|&name| (name.to_string(), json!({})))
        .collect();
    let term_events: serde_json::Map<String, Value> = TERMINAL_EVENTS
        .iter()
        .filter(|e| e.supported)
        .map(|e| (e.name.to_string(), json!({})))
        .collect();
    json!({
        "methods": methods,
        "block_types": {
            TERMINAL_CREATOR: {
                "methods": term_methods,
                "events": term_events,
            }
        }
    })
}

fn encode_block_input_event(ev: &InputEvent) -> Result<Vec<u8>, RpcError> {
    if !InputEvent::CLIENT_TYPES.contains(&ev.kind.as_str()) {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            format!("unknown block.event type {:?}", ev.kind),
        ));
    }
    match ev.kind.as_str() {
        "paste" => {
            let text = ev
                .payload
                .as_ref()
                .and_then(|p| p.get("text"))
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    RpcError::new(ErrorCode::BadRequest, "paste event requires payload.text")
                })?;
            Ok(text.as_bytes().to_vec())
        }
        "key" => {
            let Some(p) = ev.payload.as_ref().and_then(Value::as_object) else {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "key event requires payload object",
                ));
            };
            if let Some(data) = p.get("data").and_then(Value::as_str) {
                return Ok(data.as_bytes().to_vec());
            }
            if let Some(text) = p.get("text").and_then(Value::as_str) {
                return Ok(text.as_bytes().to_vec());
            }
            let key = p.get("key").and_then(Value::as_str).ok_or_else(|| {
                RpcError::new(ErrorCode::BadRequest, "key event requires key, text, or data")
            })?;
            let bytes = match key {
                "Enter" | "Return" => b"\r".to_vec(),
                "Tab" => b"\t".to_vec(),
                "Escape" | "Esc" => b"\x1b".to_vec(),
                "Backspace" => b"\x7f".to_vec(),
                "Up" | "ArrowUp" => b"\x1b[A".to_vec(),
                "Down" | "ArrowDown" => b"\x1b[B".to_vec(),
                "Right" | "ArrowRight" => b"\x1b[C".to_vec(),
                "Left" | "ArrowLeft" => b"\x1b[D".to_vec(),
                other => other.as_bytes().to_vec(),
            };
            Ok(bytes)
        }
        "focus" => {
            let action = ev
                .payload
                .as_ref()
                .and_then(|p| p.get("action"))
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    RpcError::new(ErrorCode::BadRequest, "focus event requires payload.action")
                })?;
            match action {
                "in" => Ok(b"\x1b[I".to_vec()),
                "out" => Ok(b"\x1b[O".to_vec()),
                _ => Err(RpcError::new(
                    ErrorCode::BadRequest,
                    format!("invalid focus action {action:?}"),
                )),
            }
        }
        "mouse" | "wheel" => {
            if let Some(p) = ev.payload.as_ref() {
                if !p.is_object() {
                    return Err(RpcError::new(
                        ErrorCode::BadRequest,
                        format!("{} event payload must be an object", ev.kind),
                    ));
                }
            }
            Ok(Vec::new())
        }
        _ => unreachable!(),
    }
}

fn parse_reply_error_code(code: &str) -> ErrorCode {
    match code {
        "bad_request" => ErrorCode::BadRequest,
        "not_supported" => ErrorCode::NotSupported,
        "revision_too_low" => ErrorCode::RevisionTooLow,
        "unauthorized" => ErrorCode::Unauthorized,
        "refused" => ErrorCode::Refused,
        "not_found" => ErrorCode::NotFound,
        "method_not_found" => ErrorCode::MethodNotFound,
        "session_not_found" => ErrorCode::SessionNotFound,
        "conflict" => ErrorCode::Conflict,
        "client_unavailable" => ErrorCode::ClientUnavailable,
        "too_large" => ErrorCode::TooLarge,
        "host_unreachable" => ErrorCode::HostUnreachable,
        "timeout" => ErrorCode::Timeout,
        _ => ErrorCode::Internal,
    }
}

fn to_json<T: serde::Serialize>(v: T) -> Result<Value, RpcError> {
    serde_json::to_value(v).map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
}

/// Dispatch one RPC call over either `/ws` (`RpcOrigin::Ws`) or HTTP (`RpcOrigin::Rest`).
///
/// For `RpcOrigin::Ws`, this function ALSO enqueues the `ResponseFrame` onto the
/// connection's Control Lane under `ModelStore::store_lock` (Ordering Rule 2).
pub async fn dispatch_rpc(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    method: &str,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    // Step 1: Method existence
    let resolved = match resolve_method(method) {
        Ok(r) => r,
        Err(e) => {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };

    match resolved {
        ResolvedMethod::NamedTerminal { method_name } => {
            handle_named_terminal_rpc(st, auth, origin, method, method_name, payload).await
        }
        ResolvedMethod::Control(spec) => {
            // Step 2: Access & surface checks (BEFORE payload parse!)
            if !spec.access.allows(auth.caller) {
                let err = RpcError::new(
                    ErrorCode::Refused,
                    format!("caller not allowed to call {}", spec.name),
                );
                st.model_store
                    .read_locked(|_| origin.send_ws_response(st, Err(err.clone())));
                return Err(err);
            }
            if origin.is_rest() && spec.surface == Surface::WsOnly {
                let err = RpcError::new(
                    ErrorCode::BadRequest,
                    format!("{} is only callable over /ws", spec.name),
                );
                return Err(err);
            }
            if auth.caller == CallerKind::Share && spec.name == "block.method" {
                if let Some(m) = payload
                    .and_then(|v| v.get("method"))
                    .and_then(Value::as_str)
                {
                    if !SHARE_TERMINAL_METHODS.contains(&m) {
                        let err = RpcError::new(
                            ErrorCode::Refused,
                            format!("share link may not call block method {m:?}"),
                        );
                        st.model_store
                            .read_locked(|_| origin.send_ws_response(st, Err(err.clone())));
                        return Err(err);
                    }
                }
            }

            dispatch_control_method(st, auth, origin, spec, payload).await
        }
    }
}

fn encode_named_key(key: &str) -> Result<Vec<u8>, RpcError> {
    if key.is_empty() {
        return Err(RpcError::new(ErrorCode::BadRequest, "empty key name"));
    }
    if let Some(rest) = key.strip_prefix("C-").or_else(|| key.strip_prefix("Ctrl-")) {
        let mut chars = rest.chars();
        if let (Some(ch), None) = (chars.next(), chars.next()) {
            let b = match ch {
                'a'..='z' => (ch as u8) - b'a' + 1,
                'A'..='Z' => (ch as u8) - b'A' + 1,
                '@' | ' ' => 0x00,
                '[' => 0x1b,
                '\\' => 0x1c,
                ']' => 0x1d,
                '^' => 0x1e,
                '_' => 0x1f,
                '?' => 0x7f,
                _ => {
                    return Err(RpcError::new(
                        ErrorCode::BadRequest,
                        format!("unsupported control key {key:?}"),
                    ));
                }
            };
            return Ok(vec![b]);
        }
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            format!("invalid control key {key:?}"),
        ));
    }
    if let Some(rest) = key.strip_prefix("M-").or_else(|| key.strip_prefix("Alt-")) {
        if rest.len() == 1 && rest.is_ascii() {
            return Ok(vec![0x1b, rest.as_bytes()[0]]);
        }
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            format!("invalid meta key {key:?}"),
        ));
    }
    let bytes = match key {
        "Enter" | "Return" | "CR" => b"\r".to_vec(),
        "Tab" => b"\t".to_vec(),
        "BTab" | "S-Tab" => b"\x1b[Z".to_vec(),
        "Esc" | "Escape" => b"\x1b".to_vec(),
        "BSpace" | "Backspace" => b"\x7f".to_vec(),
        "Space" => b" ".to_vec(),
        "Up" | "ArrowUp" => b"\x1b[A".to_vec(),
        "Down" | "ArrowDown" => b"\x1b[B".to_vec(),
        "Right" | "ArrowRight" => b"\x1b[C".to_vec(),
        "Left" | "ArrowLeft" => b"\x1b[D".to_vec(),
        "Home" => b"\x1b[H".to_vec(),
        "End" => b"\x1b[F".to_vec(),
        "PgUp" | "PageUp" | "PPage" => b"\x1b[5~".to_vec(),
        "PgDn" | "PageDown" | "NPage" => b"\x1b[6~".to_vec(),
        "Delete" | "Del" | "DC" => b"\x1b[3~".to_vec(),
        "Insert" | "IC" => b"\x1b[2~".to_vec(),
        other if other.chars().count() == 1 => other.as_bytes().to_vec(),
        other => {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                format!("unknown key name {other:?}"),
            ));
        }
    };
    Ok(bytes)
}

fn format_extras_bitmask(args: &TerminalFormatArgs) -> u32 {
    let mut bits = 0u32;
    if args.extra_palette.unwrap_or(false) { bits |= 1 << 0; }
    if args.extra_modes.unwrap_or(false) { bits |= 1 << 1; }
    if args.extra_scrolling_region.unwrap_or(false) { bits |= 1 << 2; }
    if args.extra_tabstops.unwrap_or(false) { bits |= 1 << 3; }
    if args.extra_pwd.unwrap_or(false) { bits |= 1 << 4; }
    if args.extra_keyboard.unwrap_or(false) { bits |= 1 << 5; }
    if args.extra_cursor.unwrap_or(false) { bits |= 1 << 6; }
    if args.extra_style.unwrap_or(false) { bits |= 1 << 7; }
    if args.extra_hyperlink.unwrap_or(false) { bits |= 1 << 8; }
    if args.extra_protection.unwrap_or(false) { bits |= 1 << 9; }
    if args.extra_kitty_keyboard.unwrap_or(false) { bits |= 1 << 10; }
    if args.extra_charsets.unwrap_or(false) { bits |= 1 << 11; }
    bits
}

fn slice_utf8_prefix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn finalize_format_result(
    st: &DaemonState,
    content: String,
    max_bytes: Option<u64>,
) -> Result<TerminalFormatResult, RpcError> {
    let total = content.len() as u64;
    match max_bytes {
        Some(mb) if mb > 0 => {
            let cap = mb.min(FORMAT_MAX_BYTES) as usize;
            if content.len() <= cap {
                Ok(TerminalFormatResult {
                    content,
                    eof: Some(true),
                    id: None,
                    total: (total > 0).then_some(total),
                })
            } else {
                let first = slice_utf8_prefix(&content, cap).to_string();
                let id = st
                    .format_blobs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(content);
                Ok(TerminalFormatResult {
                    content: first,
                    eof: Some(false),
                    id: Some(id),
                    total: Some(total),
                })
            }
        }
        _ => {
            if content.len() > MAX_MESSAGE_BYTES {
                return Err(RpcError::new(
                    ErrorCode::TooLarge,
                    format!(
                        "formatted terminal output ({} bytes) exceeds max message size ({MAX_MESSAGE_BYTES}); pass max_bytes",
                        content.len()
                    ),
                ));
            }
            Ok(TerminalFormatResult {
                content,
                eof: None,
                id: None,
                total: None,
            })
        }
    }
}

async fn handle_named_terminal_rpc(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    raw_method: &str,
    method_name: &'static str,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    if !kore_proto::object_model::Access::Share.allows(auth.caller) {
        let err = RpcError::new(ErrorCode::Refused, "caller not permitted");
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, Err(err.clone())));
        return Err(err);
    }
    if auth.caller == CallerKind::Share && !SHARE_TERMINAL_METHODS.contains(&method_name) {
        let err = RpcError::new(
            ErrorCode::Refused,
            format!("share link may not call {TERMINAL_CREATOR}.{method_name}"),
        );
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, Err(err.clone())));
        return Err(err);
    }
    let req: NamedBlockMethodRequest = match parse_payload(payload) {
        Ok(r) => r,
        Err(e) => {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };
    handle_terminal_method(
        st,
        auth,
        origin,
        raw_method,
        method_name,
        req.session_id,
        req.block_id,
        req.args,
        req.client_seq,
    )
    .await
}

async fn handle_block_method_rpc(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    spec: &'static MethodSpec,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let req: BlockMethodRequest = match parse_payload(payload) {
        Ok(r) => r,
        Err(e) => {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };
    let canon = canonical_terminal_name(&req.method);
    let m_short = canon.rsplit_once('.').map_or(canon.as_ref(), |(_, m)| m);
    if auth.caller == CallerKind::Share && !SHARE_TERMINAL_METHODS.contains(&m_short) {
        let err = RpcError::new(
            ErrorCode::Refused,
            format!("share link may not call block method {:?}", req.method),
        );
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, Err(err.clone())));
        return Err(err);
    }
    let Some(&method_name) = TERMINAL_METHODS.iter().find(|&&tm| tm == m_short) else {
        let err = RpcError::new(
            ErrorCode::MethodNotFound,
            format!("unknown block method {:?}", req.method),
        );
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, Err(err.clone())));
        return Err(err);
    };
    handle_terminal_method(
        st,
        auth,
        origin,
        spec.name,
        method_name,
        req.session_id,
        req.block_id,
        req.args,
        req.client_seq,
    )
    .await
}

/// Unified M4 `kore.terminal.*` / `com.superlogical.terminal.*` / `block.method` dispatcher.
#[allow(clippy::too_many_arguments)]
async fn handle_terminal_method(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    raw_method: &str,
    method_name: &'static str,
    session_id: SessionId,
    block_id: BlockId,
    args: Option<Value>,
    client_seq: Option<u64>,
) -> Result<Value, RpcError> {
    if client_seq.is_some() && !matches!(method_name, "write" | "send_key") {
        let err = RpcError::new(
            ErrorCode::BadRequest,
            "client_seq is only supported on kore.terminal.write and kore.terminal.send_key",
        );
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, Err(err.clone())));
        return Err(err);
    }

    let pre = st.model_store.read_locked(|store| {
        check_share_scope_fields(auth, Some(&session_id), Some(&block_id))?;
        check_session_and_attach(st, store, origin, raw_method, Attach::Any, Some(&session_id))?;
        let Some(blk) = store
            .block(&block_id)
            .filter(|b| b.session_id == session_id)
        else {
            return Err(RpcError::new(
                ErrorCode::NotFound,
                format!("no block {block_id} in session {session_id}"),
            ));
        };
        if !is_terminal_creator(&blk.creator_name) {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                format!("block {block_id} is not a terminal block"),
            ));
        }
        Ok((store.is_local(blk), blk.last_exit.clone()))
    });

    let (is_local, last_exit) = match pre {
        Ok(v) => v,
        Err(e) => {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };

    if !is_local {
        let err = RpcError::new(ErrorCode::HostUnreachable, "remote block host unreachable");
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, Err(err.clone())));
        return Err(err);
    }

    // Store-mutating terminal methods (`set_ephemeral`, `rename`) emit their WS
    // response atomically inside `mutate_and_commit` (Ordering Rule 2).
    if method_name == "set_ephemeral" {
        let parsed: TerminalSetEphemeralArgs = match parse_payload(args.as_ref()) {
            Ok(v) => v,
            Err(e) => {
                st.model_store
                    .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
                return Err(e);
            }
        };
        if let Err(e) = st.pty.set_ephemeral(block_id.as_str(), parsed.ephemeral) {
            let err = RpcError::new(ErrorCode::NotFound, e.to_string());
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(err.clone())));
            return Err(err);
        }
        return st
            .model_store
            .mutate_and_commit(
                StoreChange::Unrevisioned,
                |store| {
                    let Some(blk) = store
                        .blocks
                        .iter_mut()
                        .find(|b| b.block_id == block_id && b.session_id == session_id)
                    else {
                        return Err(RpcError::new(
                            ErrorCode::NotFound,
                            format!("no block {block_id} in session {session_id}"),
                        ));
                    };
                    let mut map = blk
                        .options
                        .take()
                        .and_then(|v| v.as_object().cloned())
                        .unwrap_or_default();
                    if parsed.ephemeral {
                        map.insert("ephemeral".into(), json!(true));
                    } else {
                        map.remove("ephemeral");
                    }
                    blk.options = (!map.is_empty()).then_some(Value::Object(map));
                    Ok(())
                },
                |_store, _| {
                    origin.send_ws_response(st, Ok(json!({})));
                },
                |err| origin.send_ws_response(st, Err(err.clone())),
            )
            .map(|_| json!({}));
    }

    if method_name == "rename" {
        let parsed: TerminalRenameArgs = match parse_payload(args.as_ref()) {
            Ok(v) => v,
            Err(e) => {
                st.model_store
                    .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
                return Err(e);
            }
        };
        let is_detached_hint = st.model_store.read_locked(|store| {
            store
                .sessions
                .iter()
                .find(|s| s.session_id == session_id)
                .is_some_and(|s| s.detached_block_ids.contains(&block_id))
        });
        let change = if is_detached_hint {
            StoreChange::Unrevisioned
        } else {
            StoreChange::Revision
        };
        let res = st.model_store.mutate_and_commit(
            change,
            |store| {
                let (op, _is_detached) = op_set_block_label(
                    store,
                    &SetBlockLabelRequest {
                        session_id: session_id.clone(),
                        block_id: block_id.clone(),
                        label: Some(parsed.label.clone()),
                    },
                )?;
                let new_label = store
                    .block(&block_id)
                    .map(|b| b.label.clone())
                    .unwrap_or_default();
                Ok((op, new_label))
            },
            |_store, (op, new_label)| {
                let _ = st
                    .pty
                    .set_block_title(block_id.as_str(), new_label.clone(), "rename".into());
                st.event_bus.publish_batch(op.events.clone());
                let resp = json!({
                    "block_id": block_id,
                    "label": new_label,
                    "revision": op.value.revision,
                });
                origin.send_ws_response(st, Ok(resp));
            },
            |err| origin.send_ws_response(st, Err(err.clone())),
        );
        if let Ok((op, new_label)) = res {
            if let Ok(ev_payload) = serde_json::to_value(TerminalTitleResult {
                title: new_label.clone(),
                owner: None,
            }) {
                st.publish_terminal_block_event(block_id.as_str(), "title_changed", ev_payload);
            }
            return Ok(json!({
                "block_id": block_id,
                "label": new_label,
                "revision": op.value.revision,
            }));
        }
        return res.map(|_| json!({}));
    }

    let is_exited = last_exit.is_some();
    let outcome: Result<Value, RpcError> = match method_name {
        "write" => (|| {
            let parsed: TerminalWriteArgs = parse_payload(args.as_ref())?;
            write_terminal_bytes_deduped(
                st,
                origin,
                &block_id,
                is_exited,
                parsed.data.into_bytes(),
                client_seq,
            )
        })(),
        "send_key" => (|| {
            let parsed: TerminalSendKeyArgs = parse_payload(args.as_ref())?;
            let mut key_list = Vec::new();
            if let Some(k) = parsed.key {
                key_list.push(k);
            }
            key_list.extend(parsed.keys);
            if key_list.is_empty() {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "send_key requires key or non-empty keys",
                ));
            }
            let mut bytes = Vec::new();
            for k in &key_list {
                bytes.extend_from_slice(&encode_named_key(k)?);
            }
            write_terminal_bytes_deduped(st, origin, &block_id, is_exited, bytes, client_seq)
        })(),
        "resize" => (|| {
            let parsed: TerminalResizeArgs = parse_payload(args.as_ref())?;
            if parsed.columns == 0 || parsed.rows == 0 {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "columns and rows must be > 0",
                ));
            }
            let cols = u16::try_from(parsed.columns).unwrap_or(u16::MAX);
            let rows = u16::try_from(parsed.rows).unwrap_or(u16::MAX);
            let cell_w = parsed.cell_width_px.unwrap_or(0);
            let cell_h = parsed.cell_height_px.unwrap_or(0);
            let pixel_w = u16::try_from(u32::from(cols).saturating_mul(cell_w)).unwrap_or(u16::MAX);
            let pixel_h = u16::try_from(u32::from(rows).saturating_mul(cell_h)).unwrap_or(u16::MAX);
            let req_size = PaneSize::clamped(cols, rows, pixel_w, pixel_h);

            let current_owner = st.runtime.block_owner(&block_id);
            let caller_cid = origin.ws_client_id().cloned();
            let may_apply = current_owner.is_none() || current_owner == caller_cid;

            let effective = if may_apply {
                let (changed, sz) = st
                    .pty
                    .apply_v2_1_resize(block_id.as_str(), req_size)
                    .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
                if changed {
                    let eff_cw = if sz.cols > 0 { u32::from(sz.pixel_w / sz.cols) } else { 0 };
                    let eff_ch = if sz.rows > 0 { u32::from(sz.pixel_h / sz.rows) } else { 0 };
                    if let Ok(ev_payload) = serde_json::to_value(SizeChangedPayload {
                        columns: u32::from(sz.cols),
                        rows: u32::from(sz.rows),
                        cell_width_px: eff_cw,
                        cell_height_px: eff_ch,
                        owner: caller_cid,
                        principal: Some(auth.principal.clone()),
                    }) {
                        st.publish_terminal_block_event(
                            block_id.as_str(),
                            "size_changed",
                            ev_payload,
                        );
                    }
                }
                sz
            } else {
                st.pty
                    .terminal_size(block_id.as_str())
                    .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?
            };
            let eff_cw = if effective.cols > 0 {
                u32::from(effective.pixel_w / effective.cols)
            } else {
                0
            };
            let eff_ch = if effective.rows > 0 {
                u32::from(effective.pixel_h / effective.rows)
            } else {
                0
            };
            to_json(TerminalSizeResult {
                columns: u32::from(effective.cols),
                rows: u32::from(effective.rows),
                cell_width_px: eff_cw,
                cell_height_px: eff_ch,
                owner: current_owner,
                desired: Vec::new(),
            })
        })(),
        "size" => (|| {
            let _: Empty = parse_payload(args.as_ref())?;
            let sz = st
                .pty
                .terminal_size(block_id.as_str())
                .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
            let eff_cw = if sz.cols > 0 { u32::from(sz.pixel_w / sz.cols) } else { 0 };
            let eff_ch = if sz.rows > 0 { u32::from(sz.pixel_h / sz.rows) } else { 0 };
            to_json(TerminalSizeResult {
                columns: u32::from(sz.cols),
                rows: u32::from(sz.rows),
                cell_width_px: eff_cw,
                cell_height_px: eff_ch,
                owner: st.runtime.block_owner(&block_id),
                desired: Vec::new(),
            })
        })(),
        "format" => (|| {
            let parsed: TerminalFormatArgs = parse_payload(args.as_ref())?;
            let fmt = parsed.format.as_deref().unwrap_or("text");
            if !matches!(fmt, "text" | "vt" | "html") {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    format!("unsupported format {fmt:?}; expected text, vt, or html"),
                ));
            }
            let trim = parsed.trim.unwrap_or(true);
            let unwrap = parsed.unwrap.unwrap_or(false);
            let extras = if fmt == "vt" {
                format_extras_bitmask(&parsed)
            } else {
                0
            };
            let content = st
                .pty
                .format_terminal(block_id.as_str(), fmt, trim, unwrap, extras)
                .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
            to_json(finalize_format_result(st, content, parsed.max_bytes)?)
        })(),
        "capture" => (|| {
            let parsed: TerminalCaptureArgs = parse_payload(args.as_ref())?;
            let content = if parsed.format.is_none()
                && (parsed.lines.is_some() || parsed.ansi.is_some() || parsed.screen.is_some())
            {
                st.pty
                    .capture(
                        block_id.as_str(),
                        parsed.lines.unwrap_or(200),
                        parsed.ansi.unwrap_or(false),
                        parsed.screen.unwrap_or(false),
                    )
                    .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?
            } else {
                let fmt = parsed.format.as_deref().unwrap_or("text");
                if !matches!(fmt, "text" | "vt" | "html") {
                    return Err(RpcError::new(
                        ErrorCode::BadRequest,
                        format!("unsupported format {fmt:?}; expected text, vt, or html"),
                    ));
                }
                st.pty
                    .format_terminal(
                        block_id.as_str(),
                        fmt,
                        parsed.trim.unwrap_or(true),
                        parsed.unwrap.unwrap_or(false),
                        0,
                    )
                    .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?
            };
            to_json(finalize_format_result(st, content, parsed.max_bytes)?)
        })(),
        "blob_read" => (|| {
            let parsed: TerminalBlobReadArgs = parse_payload(args.as_ref())?;
            let cap = parsed
                .max_bytes
                .filter(|&n| n > 0)
                .unwrap_or(FORMAT_MAX_BYTES)
                .min(FORMAT_MAX_BYTES) as usize;
            let blobs = st.format_blobs.lock().unwrap_or_else(|e| e.into_inner());
            let Some(full) = blobs.get(parsed.id) else {
                return Err(RpcError::new(
                    ErrorCode::NotFound,
                    format!("unknown blob id {}", parsed.id),
                ));
            };
            let total = full.len() as u64;
            let mut start = (parsed.offset as usize).min(full.len());
            while start < full.len() && !full.is_char_boundary(start) {
                start += 1;
            }
            let chunk = slice_utf8_prefix(&full[start..], cap);
            let eof = start + chunk.len() >= full.len();
            to_json(TerminalFormatResult {
                content: chunk.to_string(),
                eof: Some(eof),
                id: Some(parsed.id),
                total: (total > 0).then_some(total),
            })
        })(),
        "process" => match parse_payload::<Empty>(args.as_ref()) {
            Err(e) => Err(e),
            Ok(_) => match st.pty.terminal_process_snapshot(block_id.as_str()) {
                Err(e) => Err(RpcError::new(ErrorCode::NotFound, e.to_string())),
                Ok((status, pid_opt, fg_pgid)) => {
                    let (foreground, child, ancestors) =
                        if status == BlockStatus::Running && pid_opt.is_some() {
                            let pid = pid_opt.unwrap();
                            tokio::task::spawn_blocking(move || {
                                kore_pty::binder::probe_terminal_process(pid, fg_pgid)
                            })
                            .await
                            .unwrap_or((None, None, Vec::new()))
                        } else {
                            (None, None, Vec::new())
                        };
                    let effective_exit = last_exit.or_else(|| {
                        (status == BlockStatus::Exited).then(|| {
                            let code = st
                                .pty
                                .get_block(block_id.as_str())
                                .and_then(|b| b.exit_code)
                                .unwrap_or(-1);
                            kore_proto::object_model::LastExit {
                                exit_code: code,
                                error: None,
                            }
                        })
                    });
                    to_json(TerminalProcessResult {
                        foreground,
                        child,
                        ancestors,
                        home: std::env::var("HOME").ok(),
                        last_exit: effective_exit,
                    })
                }
            },
        },
        "program_status" => (|| {
            let _: Empty = parse_payload(args.as_ref())?;
            let Some(status) = st.pty.program_status(block_id.as_str()) else {
                return Err(RpcError::new(
                    ErrorCode::NotFound,
                    format!("block not found: {block_id}"),
                ));
            };
            Ok(json!({
                "records": status.rex_records(),
                "activity": status.activity,
                "focused_record_id": status.focused_record_id,
            }))
        })(),
        "program_resume_records" => (|| {
            let _: Empty = parse_payload(args.as_ref())?;
            let Some(records) = st.pty.program_resume_records(block_id.as_str()) else {
                return Err(RpcError::new(
                    ErrorCode::NotFound,
                    format!("block not found: {block_id}"),
                ));
            };
            let rex_records: Vec<Value> = records.iter().rev().map(|r| r.to_rex_json()).collect();
            Ok(json!({ "records": rex_records }))
        })(),
        "title" => (|| {
            let _: Empty = parse_payload(args.as_ref())?;
            let title = st
                .pty
                .terminal_title(block_id.as_str())
                .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
            to_json(TerminalTitleResult { title, owner: None })
        })(),
        "pwd" => (|| {
            let _: Empty = parse_payload(args.as_ref())?;
            let pwd = st
                .pty
                .terminal_pwd(block_id.as_str())
                .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
            to_json(TerminalPwdResult {
                pwd: (!pwd.is_empty()).then_some(pwd),
                owner: None,
            })
        })(),
        "modes" => (|| {
            let _: Empty = parse_payload(args.as_ref())?;
            let bits = st
                .pty
                .terminal_modes(block_id.as_str())
                .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
            Ok(json!({
                "mode_bits": bits,
                "alt_screen": (bits & mode_bits::ALT_SCREEN) != 0,
                "cursor_visible": (bits & mode_bits::CURSOR_VISIBLE) != 0,
                "mouse_any": (bits & mode_bits::MOUSE_ANY) != 0,
                "bracketed_paste": (bits & mode_bits::BRACKETED_PASTE) != 0,
                "app_cursor_keys": (bits & mode_bits::APP_CURSOR_KEYS) != 0,
                "focus_events": (bits & mode_bits::FOCUS_EVENTS) != 0,
                "sync_output": (bits & mode_bits::SYNC_OUTPUT) != 0,
                "canonical_echo": (bits & mode_bits::CANONICAL_ECHO) != 0,
                "mouse_sgr": (bits & mode_bits::MOUSE_SGR) != 0,
                "auto_wrap": (bits & mode_bits::AUTO_WRAP) != 0,
                "kitty_keyboard": (bits & mode_bits::KITTY_KEYBOARD) != 0,
            }))
        })(),
        "wake" => match parse_payload::<Empty>(args.as_ref()) {
            Err(e) => Err(e),
            Ok(_) => match st.pty.terminal_process_snapshot(block_id.as_str()) {
                Err(e) => Err(RpcError::new(ErrorCode::NotFound, e.to_string())),
                Ok((BlockStatus::Running, _, _)) => {
                    to_json(TerminalWakeResult { woken: false })
                }
                Ok(_) => match st.pty.wake_block(block_id.as_str()).await {
                    Ok(_) => {
                        st.model_store.set_local_pty(
                            block_id.clone(),
                            Some(LocalPty::Live {
                                home: Some(st.identity.node_id.clone()),
                            }),
                        );
                        to_json(TerminalWakeResult { woken: true })
                    }
                    Err(e) => Err(RpcError::new(ErrorCode::Internal, e.to_string())),
                },
            },
        },
        "clear" => (|| {
            let _: Empty = parse_payload(args.as_ref())?;
            st.pty
                .clear_terminal(block_id.as_str())
                .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
            Ok(json!({}))
        })(),
        "reset" => (|| {
            let _: Empty = parse_payload(args.as_ref())?;
            st.pty
                .reset_terminal(block_id.as_str())
                .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
            Ok(json!({}))
        })(),
        other => Err(RpcError::new(
            ErrorCode::NotSupported,
            format!("{TERMINAL_CREATOR}.{other} is not implemented yet"),
        )),
    };

    st.model_store
        .read_locked(|_| origin.send_ws_response(st, outcome.clone()));
    outcome
}

fn write_terminal_bytes_deduped(
    st: &DaemonState,
    origin: &RpcOrigin,
    block_id: &BlockId,
    is_exited: bool,
    bytes: Vec<u8>,
    client_seq: Option<u64>,
) -> Result<Value, RpcError> {
    let dedup_seq = match (origin, client_seq) {
        (RpcOrigin::Ws { dedup_key, .. }, Some(seq)) if seq > 0 => Some((dedup_key.clone(), seq)),
        _ => None,
    };

    if let Some((ref key, seq)) = dedup_seq {
        let verdict = st
            .input_dedup
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reserve(key, block_id.as_str(), seq);
        match verdict {
            InputVerdict::Duplicate => {
                return to_json(TerminalWriteResult { bytes_written: 0 });
            }
            InputVerdict::InFlight => {
                return Err(RpcError::new(ErrorCode::Conflict, "in_flight"));
            }
            InputVerdict::Write => {}
        }
    }

    let len = bytes.len() as u64;
    let write_res = if is_exited || bytes.is_empty() {
        Ok(0u64)
    } else {
        st.pty
            .write_input(block_id.as_str(), Bytes::from(bytes))
            .map(|_| len)
            .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
    };

    if let Some((ref key, seq)) = dedup_seq {
        let mut cache = st.input_dedup.lock().unwrap_or_else(|e| e.into_inner());
        if write_res.is_ok() {
            cache.commit(key, block_id.as_str(), seq);
        } else {
            cache.rollback(key, block_id.as_str(), seq);
        }
    }

    write_res.and_then(|bytes_written| to_json(TerminalWriteResult { bytes_written }))
}

async fn dispatch_control_method(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    spec: &'static MethodSpec,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let name = spec.name;

    // -----------------------------------------------------------------------
    // A. Async / PTY-spawning methods (must NOT hold `store_lock` across I/O)
    // -----------------------------------------------------------------------
    match name {
        "session.create" => return handle_session_create(st, auth, origin, payload).await,
        "session.new_window" => return handle_new_window(st, auth, origin, spec, payload).await,
        "session.new_split" => return handle_new_split(st, auth, origin, spec, payload).await,
        "session.new_layer" => return handle_new_layer(st, auth, origin, spec, payload).await,
        "session.new_block" => return handle_new_block(st, auth, origin, spec, payload).await,
        "client.perform" => return handle_client_perform(st, auth, origin, payload).await,
        "block.event" => return handle_block_event(st, auth, origin, spec, payload).await,
        "block.method" => return handle_block_method_rpc(st, auth, origin, spec, payload).await,
        _ => {}
    }

    // -----------------------------------------------------------------------
    // B. Synchronous mutating methods (atomic under `ModelStore::mutate_and_commit`)
    // -----------------------------------------------------------------------
    match name {
        "session.destroy" => {
            let mut kill_after = Vec::new();
            let res = st.model_store.mutate_and_commit(
                StoreChange::Unrevisioned,
                |store| {
                    let req: SessionDestroyRequest = parse_payload(payload)?;
                    check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                    let allow_undo = req.undoable.unwrap_or(false)
                        && is_ws_attached_to_session(st, origin, &req.session_id);
                    let (op, held) = op_session_destroy(store, &req.session_id, allow_undo)?;
                    Ok((req.session_id, op, held))
                },
                |_store, (sid, op, held)| {
                    st.event_bus.detach_all_from_session(sid);
                    if let Some(h) = held.clone() {
                        if let Some(cid) = origin.ws_client_id() {
                            let extra_kills =
                                st.runtime.release_holds_for_destroyed_session(sid, Some(cid));
                            kill_after.extend(extra_kills);
                            st.runtime.push_undo(cid, UndoItem::Session(h));
                        }
                    } else {
                        let extra_kills =
                            st.runtime.release_holds_for_destroyed_session(sid, None);
                        kill_after.extend(extra_kills);
                        st.runtime.forget_blocks(&op.kill_blocks);
                        kill_after.extend(op.kill_blocks.clone());
                    }
                    st.event_bus.publish_batch(op.events.clone());
                    origin.send_ws_response(st, Ok(json!({})));
                },
                |err| origin.send_ws_response(st, Err(err.clone())),
            );
            cleanup_killed_ptys(st, &kill_after);
            return res.map(|_| json!({}));
        }

        "session.move" => {
            return st
                .model_store
                .mutate_and_commit(
                    StoreChange::Unrevisioned,
                    |store| {
                        let req: SessionMoveRequest = parse_payload(payload)?;
                        check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                        op_session_move(store, &req)
                    },
                    |_store, op| {
                        st.event_bus.publish_batch(op.events.clone());
                        origin.send_ws_response(st, Ok(json!({})));
                    },
                    |err| origin.send_ws_response(st, Err(err.clone())),
                )
                .map(|_| json!({}));
        }

        "session.set_label" => {
            return st
                .model_store
                .mutate_and_commit(
                    StoreChange::Revision,
                    |store| {
                        let req: SessionSetLabelRequest = parse_payload(payload)?;
                        check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                        op_session_set_label(store, &req)
                    },
                    |_store, op| {
                        st.event_bus.publish_batch(op.events.clone());
                        origin.send_ws_response(st, to_json(op.value));
                    },
                    |err| origin.send_ws_response(st, Err(err.clone())),
                )
                .and_then(|op| to_json(op.value));
        }

        "session.close_window" => {
            let mut kill_after = Vec::new();
            let res = st.model_store.mutate_and_commit(
                StoreChange::SyncRevision,
                |store| {
                    let req: CloseWindowRequest = parse_payload(payload)?;
                    check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                    let allow_undo = req.undoable.unwrap_or(false)
                        && is_ws_attached_to_session(st, origin, &req.session_id);
                    op_close_window(store, &req, allow_undo)
                },
                |_store, (op, held)| {
                    if let Some(h) = held.clone() {
                        if let Some(cid) = origin.ws_client_id() {
                            let bids: Vec<BlockId> = h.blocks.iter().map(|b| b.block_id.clone()).collect();
                            st.runtime.forget_blocks(&bids);
                            st.runtime.push_undo(cid, UndoItem::Window(h));
                        }
                    } else {
                        st.runtime.forget_blocks(&op.kill_blocks);
                        kill_after.extend(op.kill_blocks.clone());
                    }
                    if let Some(ref place) = op.focus_push {
                        st.runtime.push_focus(&auth.identity, place.clone());
                    }
                    st.event_bus.publish_batch(op.events.clone());
                    origin.send_ws_response(st, to_json(op.value));
                },
                |err| origin.send_ws_response(st, Err(err.clone())),
            );
            cleanup_killed_ptys(st, &kill_after);
            return res.and_then(|(op, _)| to_json(op.value));
        }

        "session.focus_window" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: FocusWindowRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_focus_window(store, &req)
            });
        }
        "session.focus_next_window" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: WrapRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_focus_step_window(store, &req, true)
            });
        }
        "session.focus_previous_window" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: WrapRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_focus_step_window(store, &req, false)
            });
        }
        "session.move_window" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: MoveWindowRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_move_window(store, &req)
            });
        }
        "session.set_window_label" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: SetWindowLabelRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_set_window_label(store, &req)
            });
        }
        "session.transfer_window" => {
            return st
                .model_store
                .mutate_and_commit(
                    StoreChange::SyncRevision,
                    |store| {
                        let req: TransferWindowRequest = parse_payload(payload)?;
                        check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                        check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.to_session_id))?;
                        op_transfer_window(store, &st.limits, &req)
                    },
                    |_store, (op, moved_blocks)| {
                        st.runtime.forget_blocks(moved_blocks);
                        if let Some(ref place) = op.focus_push {
                            st.runtime.push_focus(&auth.identity, place.clone());
                        }
                        st.event_bus.publish_batch(op.events.clone());
                        origin.send_ws_response(st, to_json(op.value));
                    },
                    |err| origin.send_ws_response(st, Err(err.clone())),
                )
                .and_then(|(op, _)| to_json(op.value));
        }

        "session.detach_block" => {
            return st
                .model_store
                .mutate_and_commit(
                    StoreChange::SyncRevision,
                    |store| {
                        let req: BlockRequest = parse_payload(payload)?;
                        check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                        op_detach_block(store, &req.session_id, &req.block_id)
                    },
                    |_store, op| {
                        if let Some(ref place) = op.focus_push {
                            st.runtime.push_focus(&auth.identity, place.clone());
                        }
                        st.event_bus.publish_batch(op.events.clone());
                        origin.send_ws_response(st, to_json(op.value));
                    },
                    |err| origin.send_ws_response(st, Err(err.clone())),
                )
                .and_then(|op| to_json(op.value));
        }

        "session.move_block" => {
            // Check whether block is detached so detached->placed gets SyncRevision.
            let was_detached = st.model_store.read_locked(|store| {
                payload
                    .and_then(|v| serde_json::from_value::<MoveBlockRequest>(v.clone()).ok())
                    .and_then(|req| {
                        store
                            .sessions
                            .iter()
                            .find(|s| s.session_id == req.session_id)
                            .map(|s| s.detached_block_ids.contains(&req.block_id))
                    })
                    .unwrap_or(false)
            });
            let change = if was_detached {
                StoreChange::SyncRevision
            } else {
                StoreChange::Revision
            };
            return st
                .model_store
                .mutate_and_commit(
                    change,
                    |store| {
                        let req: MoveBlockRequest = parse_payload(payload)?;
                        check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                        let (op, _) = op_move_block(store, &st.limits, &req)?;
                        Ok(op)
                    },
                    |_store, op| {
                        if let Some(ref place) = op.focus_push {
                            st.runtime.push_focus(&auth.identity, place.clone());
                        }
                        st.event_bus.publish_batch(op.events.clone());
                        origin.send_ws_response(st, to_json(&op.value));
                    },
                    |err| origin.send_ws_response(st, Err(err.clone())),
                )
                .and_then(|op| to_json(op.value));
        }

        "session.swap_blocks" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: SwapBlocksRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_swap_blocks(store, &req)
            });
        }
        "session.resize_pane" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: ResizePaneRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_resize_pane(store, &req)
            });
        }
        "session.zoom_block" => {
            return st
                .model_store
                .mutate_and_commit(
                    StoreChange::Revision,
                    |store| {
                        let req: ZoomBlockRequest = parse_payload(payload)?;
                        check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                        op_zoom_block(store, &req)
                    },
                    |_store, op| {
                        if let Some(ref place) = op.focus_push {
                            st.runtime.push_focus(&auth.identity, place.clone());
                        }
                        st.event_bus.publish_batch(op.events.clone());
                        origin.send_ws_response(st, to_json(&op.value));
                    },
                    |err| origin.send_ws_response(st, Err(err.clone())),
                )
                .and_then(|op| to_json(op.value));
        }

        "session.set_block_label" => {
            let is_detached_hint = st.model_store.read_locked(|store| {
                payload
                    .and_then(|v| serde_json::from_value::<SetBlockLabelRequest>(v.clone()).ok())
                    .and_then(|req| {
                        store
                            .sessions
                            .iter()
                            .find(|s| s.session_id == req.session_id)
                            .map(|s| s.detached_block_ids.contains(&req.block_id))
                    })
                    .unwrap_or(false)
            });
            let change = if is_detached_hint {
                StoreChange::Unrevisioned
            } else {
                StoreChange::Revision
            };
            return st
                .model_store
                .mutate_and_commit(
                    change,
                    |store| {
                        let req: SetBlockLabelRequest = parse_payload(payload)?;
                        check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                        let (op, _) = op_set_block_label(store, &req)?;
                        Ok(op)
                    },
                    |_store, op| {
                        st.event_bus.publish_batch(op.events.clone());
                        origin.send_ws_response(st, to_json(op.value));
                    },
                    |err| origin.send_ws_response(st, Err(err.clone())),
                )
                .and_then(|op| to_json(op.value));
        }

        "session.focus_block" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: BlockRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_focus_block(store, &req.session_id, &req.block_id)
            });
        }
        "session.focus_next_pane" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: WrapRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_focus_step_pane(store, &req, true)
            });
        }
        "session.focus_previous_pane" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: WrapRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_focus_step_pane(store, &req, false)
            });
        }
        "session.focus_direction" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: FocusDirectionRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_focus_direction(store, &req)
            });
        }

        "focus_history.reverse" => {
            return st
                .model_store
                .mutate_and_commit(
                    StoreChange::Revision,
                    |store| {
                        let req: FocusHistoryReverseRequest = parse_payload(payload)?;
                        check_session_and_attach(
                            st,
                            store,
                            origin,
                            name,
                            spec.attach,
                            req.session_id.as_ref(),
                        )?;
                        let current_sid = req.session_id.clone().or_else(|| {
                            st.runtime
                                .current_focus_place(&auth.identity)
                                .map(|p| p.session_id)
                        });
                        let current_block = current_sid.as_ref().and_then(|sid| {
                            let s = store.sessions.iter().find(|s| &s.session_id == sid)?;
                            let aid = s.active_window_id.as_ref()?;
                            let w = s.windows.iter().find(|w| &w.window_id == aid)?;
                            w.focused_block_id.clone()
                        });
                        let entry = st.runtime.reverse_focus(
                            &auth.identity,
                            &req,
                            current_block.as_ref(),
                            |bid| {
                                let b = store.block(bid)?;
                                let s = store.sessions.iter().find(|s| s.session_id == b.session_id)?;
                                let w = s.window_of(bid)?;
                                Some(FocusPlace {
                                    session_id: s.session_id.clone(),
                                    window_id: w.window_id.clone(),
                                    block_id: bid.clone(),
                                })
                            },
                        );
                        let Some(entry) = entry else {
                            return Ok((
                                FocusHistoryReverseResponse {
                                    reversed: false,
                                    ..Default::default()
                                },
                                Vec::new(),
                            ));
                        };
                        let op = op_focus_block(store, &entry.place.session_id, &entry.place.block_id)?;
                        Ok((
                            FocusHistoryReverseResponse {
                                reversed: true,
                                block_id: Some(entry.place.block_id),
                                window_id: Some(entry.place.window_id),
                                session_id: Some(entry.place.session_id),
                                cursor: Some(entry.seq),
                            },
                            op.events,
                        ))
                    },
                    |_store, (resp, events)| {
                        // `focus_history.reverse` moves focus WITHOUT pushing to FocusHistory!
                        st.event_bus.publish_batch(events.clone());
                        origin.send_ws_response(st, to_json(resp));
                    },
                    |err| origin.send_ws_response(st, Err(err.clone())),
                )
                .and_then(|(resp, _)| to_json(resp));
        }

        "session.float_block" => {
            return st
                .model_store
                .mutate_and_commit(
                    StoreChange::Revision,
                    |store| {
                        let req: FloatBlockRequest = parse_payload(payload)?;
                        check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                        op_float_block(store, &req)
                    },
                    |_store, op| {
                        st.event_bus.publish_batch(op.events.clone());
                        origin.send_ws_response(st, to_json(&op.value));
                    },
                    |err| origin.send_ws_response(st, Err(err.clone())),
                )
                .and_then(|op| to_json(op.value));
        }

        "session.close_layer" => {
            let mut kill_after = Vec::new();
            let res = st.model_store.mutate_and_commit(
                StoreChange::SyncRevision,
                |store| {
                    let req: LayerRequest = parse_payload(payload)?;
                    check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                    op_close_layer(store, &req)
                },
                |_store, op| {
                    st.runtime.forget_blocks(&op.kill_blocks);
                    kill_after.extend(op.kill_blocks.clone());
                    if let Some(ref place) = op.focus_push {
                        st.runtime.push_focus(&auth.identity, place.clone());
                    }
                    st.event_bus.publish_batch(op.events.clone());
                    origin.send_ws_response(st, to_json(op.value));
                },
                |err| origin.send_ws_response(st, Err(err.clone())),
            );
            cleanup_killed_ptys(st, &kill_after);
            return res.and_then(|op| to_json(op.value));
        }

        "session.raise_layer" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: RestackLayerRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_restack_layer(store, &req, true)
            });
        }
        "session.lower_layer" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: RestackLayerRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_restack_layer(store, &req, false)
            });
        }
        "session.resize_layer" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: ResizeLayerRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_resize_layer(store, &req)
            });
        }
        "session.set_layer_state" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: SetLayerStateRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_set_layer_state(store, &req)
            });
        }

        "block.close" => {
            let mut kill_after = Vec::new();
            let res = st.model_store.mutate_and_commit(
                StoreChange::SyncRevision,
                |store| {
                    let req: BlockCloseRequest = parse_payload(payload)?;
                    check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                    let allow_undo = req.undoable.unwrap_or(false)
                        && is_ws_attached_to_session(st, origin, &req.session_id);
                    op_block_close(store, &req, allow_undo)
                },
                |_store, (op, held, _was_detached)| {
                    if let Some(h) = held.clone() {
                        if let Some(cid) = origin.ws_client_id() {
                            st.runtime.forget_blocks(std::slice::from_ref(&h.block.block_id));
                            st.runtime.push_undo(cid, UndoItem::Block(h));
                        }
                    } else {
                        st.runtime.forget_blocks(&op.kill_blocks);
                        kill_after.extend(op.kill_blocks.clone());
                    }
                    if let Some(ref place) = op.focus_push {
                        st.runtime.push_focus(&auth.identity, place.clone());
                    }
                    st.event_bus.publish_batch(op.events.clone());
                    origin.send_ws_response(st, to_json(&op.value));
                },
                |err| origin.send_ws_response(st, Err(err.clone())),
            );
            cleanup_killed_ptys(st, &kill_after);
            return res.and_then(|(op, _, _)| to_json(op.value));
        }

        "client.undo_close" => {
            return handle_undo_close(st, auth, origin, payload);
        }

        _ => {}
    }

    // -----------------------------------------------------------------------
    // C. Read-only / Runtime-only / Hosts / Server methods (under `read_locked`)
    // -----------------------------------------------------------------------
    let mut kill_after = Vec::new();
    let foreign_count = st.model_store.foreign_blocks().len() as u64;
    let res = st.model_store.read_locked(|store| {
        let out = dispatch_readonly_or_runtime(
            st,
            store,
            foreign_count,
            auth,
            origin,
            spec,
            payload,
            &mut kill_after,
        );
        origin.send_ws_response(st, out.clone());
        out
    });
    cleanup_killed_ptys(st, &kill_after);
    res
}

fn run_revision_op<T, F>(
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

async fn handle_session_create(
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
    let pre = (|| -> Result<(SessionId, Vec<(Option<String>, Vec<PreparedBlock>)>), RpcError> {
        if let Some(ref l) = req.label {
            validate_entity_label(l)?;
        }
        let mut prepared_windows = Vec::with_capacity(req.initial_windows.len());
        let mut total_blocks = 0usize;
        for w in &req.initial_windows {
            if let Some(ref wl) = w.window_label {
                validate_entity_label(wl)?;
            }
            for b in w.layout.blocks() {
                resolve_target_host_for_create(st, b.host.as_deref())?;
            }
            let mut pbs = prepare_layout_blocks(&w.layout, &st.identity.host_id, &st.identity.node_id)?;
            let pre_wid = mint_window_id();
            for pb in &mut pbs {
                pb.window_id = Some(pre_wid.clone());
            }
            total_blocks += pbs.len();
            prepared_windows.push((w.window_label.clone(), pbs));
        }
        let held = st.runtime.held_block_count();
        st.model_store.read_locked(|store| {
            st.limits.check_sessions(store.sessions.len())?;
            st.limits.check_windows(0, req.initial_windows.len())?;
            st.limits.check_blocks(store.blocks.len() + held, total_blocks)?;
            for (_, pbs) in &prepared_windows {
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

    let (session_id, prepared_windows) = match pre {
        Ok(v) => v,
        Err(e) => {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };

    // Spawn all initial PTYs outside `store_lock`.
    let all_prepared: Vec<PreparedBlock> = prepared_windows
        .iter()
        .flat_map(|(_, pbs)| pbs.iter().cloned())
        .collect();
    let spawned = match spawn_local_ptys(st, &session_id, &all_prepared).await {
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
            let held = st.runtime.held_block_count();
            op_session_create(
                store,
                &st.limits,
                held,
                &req,
                session_id.clone(),
                prepared_windows,
            )
        },
        |_store, op| {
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
            mark_live_ptys(st, &spawned);
            to_json(op.value)
        }
        Err(e) => {
            cleanup_killed_ptys(st, &spawned);
            Err(e)
        }
    }
}

async fn handle_new_window(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    spec: &'static MethodSpec,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let pre = (|| -> Result<(NewWindowRequest, Vec<PreparedBlock>), RpcError> {
        let req: NewWindowRequest = parse_payload(payload)?;
        if let Some(ref k) = req.idempotency_key {
            RpcIdempotencyCache::validate_key(k)?;
        }
        let layout = req.layout.as_ref().ok_or_else(|| {
            RpcError::new(ErrorCode::BadRequest, "session.new_window requires layout")
        })?;
        if let Some(ref wl) = req.window_label {
            validate_entity_label(wl)?;
        }
        for b in layout.blocks() {
            resolve_target_host_for_create(st, b.host.as_deref())?;
        }
        let mut prepared = prepare_layout_blocks(layout, &st.identity.host_id, &st.identity.node_id)?;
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
        Ok((req, prepared))
    })();

    let (req, prepared) = match pre {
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

    let spawned = match spawn_local_ptys(st, &req.session_id, &prepared).await {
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
            Err(e)
        }
    }
}

async fn handle_new_split(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    spec: &'static MethodSpec,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let pre = (|| -> Result<(NewSplitRequest, Vec<PreparedBlock>), RpcError> {
        let req: NewSplitRequest = parse_payload(payload)?;
        if let Some(ref k) = req.idempotency_key {
            RpcIdempotencyCache::validate_key(k)?;
        }
        for b in req.layout.blocks() {
            resolve_target_host_for_create(st, b.host.as_deref())?;
        }
        let mut prepared = prepare_layout_blocks(&req.layout, &st.identity.host_id, &st.identity.node_id)?;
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
        Ok((req, prepared))
    })();

    let (req, prepared) = match pre {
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

    let spawned = match spawn_local_ptys(st, &req.session_id, &prepared).await {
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
            Err(e)
        }
    }
}

async fn handle_new_layer(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    spec: &'static MethodSpec,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let pre = (|| -> Result<(NewLayerRequest, Vec<PreparedBlock>), RpcError> {
        let req: NewLayerRequest = parse_payload(payload)?;
        if let Some(ref k) = req.idempotency_key {
            RpcIdempotencyCache::validate_key(k)?;
        }
        for b in req.layout.blocks() {
            resolve_target_host_for_create(st, b.host.as_deref())?;
        }
        let mut prepared = prepare_layout_blocks(&req.layout, &st.identity.host_id, &st.identity.node_id)?;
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
        Ok((req, prepared))
    })();

    let (req, prepared) = match pre {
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

    let spawned = match spawn_local_ptys(st, &req.session_id, &prepared).await {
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
            Err(e)
        }
    }
}

async fn handle_new_block(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    spec: &'static MethodSpec,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let pre = (|| -> Result<(NewBlockRequest, PreparedBlock), RpcError> {
        let req: NewBlockRequest = parse_payload(payload)?;
        if let Some(ref k) = req.idempotency_key {
            RpcIdempotencyCache::validate_key(k)?;
        }
        resolve_target_host_for_create(st, req.host.as_deref())?;
        let (creator_name, flavor, default_short) = validate_flavor(&req.flavor)?;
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
        Ok((req, prepared))
    })();

    let (req, prepared) = match pre {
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

    let spawned = match spawn_local_ptys(st, &req.session_id, std::slice::from_ref(&prepared)).await {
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
            Err(e)
        }
    }
}

// ---------------------------------------------------------------------------
// Undo Close (`client.undo_close`)
// ---------------------------------------------------------------------------

fn handle_undo_close(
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

// ---------------------------------------------------------------------------
// Async `client.perform`
// ---------------------------------------------------------------------------

async fn handle_client_perform(
    st: &DaemonState,
    _auth: &AuthContext,
    origin: &RpcOrigin,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let req: ClientPerformRequest = match parse_payload(payload) {
        Ok(r) => r,
        Err(e) => {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };
    if req.action.trim().is_empty() {
        let err = RpcError::new(ErrorCode::BadRequest, "action must not be empty");
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, Err(err.clone())));
        return Err(err);
    }

    // Verify target client exists and is connected
    let target_check = match st.event_bus.inspect_client(&req.client_id) {
        None => Err(RpcError::new(
            ErrorCode::NotFound,
            format!("no client {}", req.client_id),
        )),
        Some(_) if !st.event_bus.is_client_connected(&req.client_id) => Err(RpcError::new(
            ErrorCode::ClientUnavailable,
            format!("client {} is disconnected", req.client_id),
        )),
        Some(_) => Ok(()),
    };
    if let Err(e) = target_check {
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
        return Err(e);
    }

    let timeout_ms = req.effective_timeout_ms();
    let call_id = format!("call:{}", mint_uuid_v7_string());
    let requested_by = origin
        .ws_client_id()
        .cloned()
        .unwrap_or_else(|| ClientId::new("client:rest"));
    let rx = st
        .runtime
        .register_perform(call_id.clone(), req.client_id.clone());

    st.event_bus.publish(
        Event::ClientPerformRequested(ClientPerformRequestedPayload {
            call_id: call_id.clone(),
            action: req.action.clone(),
            args: req.args.clone(),
            origin: req.origin.clone(),
            session_id: req.session_id.clone(),
            block_id: req.block_id.clone(),
            requested_by: requested_by.clone(),
            timeout_ms: timeout_ms.min(u32::MAX as u64) as u32,
        }),
        Some(&req.client_id),
        Some(call_id.clone()),
    );

    let outcome: Result<Value, RpcError> =
        match tokio::time::timeout(Duration::from_millis(timeout_ms), rx).await {
            Ok(Ok(Ok(result))) => {
                st.event_bus.publish(
                    Event::ClientPerformed(ClientPerformedPayload {
                        client_id: req.client_id.clone(),
                        requested_by,
                        action: req.action,
                        error: None,
                    }),
                    None,
                    None,
                );
                to_json(ClientPerformResponse {
                    performed_by: req.client_id,
                    result,
                })
            }
            Ok(Ok(Err(err))) => {
                st.event_bus.publish(
                    Event::ClientPerformed(ClientPerformedPayload {
                        client_id: req.client_id.clone(),
                        requested_by,
                        action: req.action,
                        error: Some(err.code),
                    }),
                    None,
                    None,
                );
                Err(err)
            }
            Ok(Err(_closed)) => {
                st.event_bus.mark_call_ended(&req.client_id, &call_id);
                let err = RpcError::new(
                    ErrorCode::ClientUnavailable,
                    format!("client {} became unavailable", req.client_id),
                );
                st.event_bus.publish(
                    Event::ClientPerformed(ClientPerformedPayload {
                        client_id: req.client_id.clone(),
                        requested_by,
                        action: req.action,
                        error: Some(err.code),
                    }),
                    None,
                    None,
                );
                Err(err)
            }
            Err(_elapsed) => {
                st.runtime.cancel_perform(&call_id);
                st.event_bus.mark_call_ended(&req.client_id, &call_id);
                let err = RpcError::new(
                    ErrorCode::Timeout,
                    format!("client.perform timed out after {timeout_ms}ms"),
                );
                st.event_bus.publish(
                    Event::ClientPerformed(ClientPerformedPayload {
                        client_id: req.client_id.clone(),
                        requested_by,
                        action: req.action,
                        error: Some(err.code),
                    }),
                    None,
                    None,
                );
                Err(err)
            }
        };

    st.model_store
        .read_locked(|_| origin.send_ws_response(st, outcome.clone()));
    outcome
}

// ---------------------------------------------------------------------------
// `block.event` with shared `InputDedupKey` & `keep_open` discard
// ---------------------------------------------------------------------------

async fn handle_block_event(
    st: &DaemonState,
    _auth: &AuthContext,
    origin: &RpcOrigin,
    spec: &'static MethodSpec,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let pre = st.model_store.read_locked(|store| {
        let req: BlockEventRequest = parse_payload(payload)?;
        check_session_and_attach(st, store, origin, spec.name, spec.attach, Some(&req.session_id))?;
        let Some(blk) = store
            .block(&req.block_id)
            .filter(|b| b.session_id == req.session_id)
        else {
            return Err(RpcError::new(
                ErrorCode::NotFound,
                format!("no block {} in session {}", req.block_id, req.session_id),
            ));
        };
        let is_local = store.is_local(blk);
        let is_exited = blk.last_exit.is_some();
        let bytes = encode_block_input_event(&req.event)?;
        Ok((req, is_local, is_exited, bytes))
    });

    let (req, is_local, is_exited, bytes) = match pre {
        Ok(v) => v,
        Err(e) => {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };

    if !is_local {
        let err = RpcError::new(ErrorCode::HostUnreachable, "remote block host unreachable");
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, Err(err.clone())));
        return Err(err);
    }

    // Deduplicate on WS when `client_seq` is present; REST ignores `client_seq` per spec.
    let dedup_seq = match (origin, req.client_seq) {
        (RpcOrigin::Ws { dedup_key, .. }, Some(seq)) if seq > 0 => Some((dedup_key.clone(), seq)),
        _ => None,
    };

    if let Some((ref key, seq)) = dedup_seq {
        let verdict = st
            .input_dedup
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reserve(key, req.block_id.as_str(), seq);
        match verdict {
            InputVerdict::Duplicate => {
                let ok = Ok(json!({}));
                st.model_store
                    .read_locked(|_| origin.send_ws_response(st, ok.clone()));
                return ok;
            }
            InputVerdict::InFlight => {
                let err = RpcError::new(ErrorCode::Conflict, "in_flight");
                st.model_store
                    .read_locked(|_| origin.send_ws_response(st, Err(err.clone())));
                return Err(err);
            }
            InputVerdict::Write => {}
        }
    }

    // Exited `keep_open` block accepts and silently discards input (Q13).
    let write_res = if is_exited || bytes.is_empty() {
        Ok(())
    } else {
        st.pty
            .write_input(req.block_id.as_str(), Bytes::from(bytes))
            .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
    };

    if let Some((ref key, seq)) = dedup_seq {
        let mut cache = st.input_dedup.lock().unwrap_or_else(|e| e.into_inner());
        if write_res.is_ok() {
            cache.commit(key, req.block_id.as_str(), seq);
        } else {
            cache.rollback(key, req.block_id.as_str(), seq);
        }
    }

    let outcome = write_res.map(|_| json!({}));
    st.model_store
        .read_locked(|_| origin.send_ws_response(st, outcome.clone()));
    outcome
}

// ---------------------------------------------------------------------------
// Read-only / Runtime-only / Hosts / Server dispatch (under `read_locked`)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn dispatch_readonly_or_runtime(
    st: &DaemonState,
    store: &ObjectModelStore,
    foreign_count: u64,
    auth: &AuthContext,
    origin: &RpcOrigin,
    spec: &'static MethodSpec,
    payload: Option<&Value>,
    kill_after: &mut Vec<BlockId>,
) -> Result<Value, RpcError> {
    let name = spec.name;
    match name {
        "server.status" => {
            let _: Empty = parse_payload(payload)?;
            to_json(build_server_status(st, store, foreign_count))
        }
        "server.version" => {
            let _: Empty = parse_payload(payload)?;
            let platform = format!("{}_{}", std::env::consts::OS, std::env::consts::ARCH);
            to_json(ServerVersion {
                rex_version: APP_VERSION.to_string(),
                platform,
                dirty: false,
                commit: None,
                built_at: None,
                api_revision: Some(KORE_API_REVISION),
                api_min_revision: Some(KORE_API_MIN_REVISION),
            })
        }
        "server.whoami" => {
            let _: Empty = parse_payload(payload)?;
            to_json(ServerWhoami {
                principal: auth.principal.clone(),
                account: None,
            })
        }
        "server.config_reload" => {
            let _: Empty = parse_payload(payload)?;
            let gen = st.runtime.bump_config_generation();
            let (diagnostics, hash, hosts_changed) = st.hosts_store.reload_from_disk();
            let mut events = vec![Event::KeymapChanged(KeymapChangedPayload {
                generation: gen,
                hash: hash.clone(),
            })];
            if hosts_changed {
                events.push(Event::HostsChanged(HostsChangedPayload { hash }));
            }
            st.event_bus.publish_batch(events);
            to_json(ConfigReloadResponse {
                generation: gen,
                diagnostics,
            })
        }
        "server.stop" => {
            let req: ServerStopRequest = parse_payload(payload)?;
            if req.if_idle.unwrap_or(false)
                && (!store.sessions.is_empty()
                    || !store.blocks.is_empty()
                    || st.runtime.held_block_count() > 0)
            {
                return Err(RpcError::new(
                    ErrorCode::Conflict,
                    "server is busy; cannot stop with if_idle=true",
                ));
            }
            st.shutdown_notify.notify_one();
            Ok(json!({}))
        }
        "hosts.list" => {
            let _: Empty = parse_payload(payload)?;
            to_json(st.hosts_store.list()?)
        }
        "hosts.put" => {
            let req: HostsPutRequest = parse_payload(payload)?;
            let (resp, changed) = st.hosts_store.put(req.host)?;
            if changed {
                st.event_bus.publish(
                    Event::HostsChanged(HostsChangedPayload {
                        hash: resp.hash.clone(),
                    }),
                    None,
                    None,
                );
            }
            to_json(resp)
        }
        "hosts.remove" => {
            let req: HostsRemoveRequest = parse_payload(payload)?;
            let (resp, changed) = st.hosts_store.remove(req.id.as_ref())?;
            if changed {
                st.event_bus.publish(
                    Event::HostsChanged(HostsChangedPayload {
                        hash: resp.hash.clone(),
                    }),
                    None,
                    None,
                );
            }
            to_json(resp)
        }
        "help.all" => {
            let _: Empty = parse_payload(payload)?;
            Ok(build_help_all())
        }
        "block_creator.list" => {
            let _: Empty = parse_payload(payload)?;
            to_json(BlockCreatorListResponse {
                creators: vec![kore_terminal_creator(st.identity.host_id.clone())],
            })
        }

        // Sessions & Attachment
        "session.list" => {
            let _: Empty = parse_payload(payload)?;
            let sessions: Vec<SessionSummary> = store
                .sessions
                .iter()
                .filter(|s| {
                    auth.share_scope
                        .as_ref()
                        .is_none_or(|sh| sh.session_id == s.session_id)
                })
                .map(|s| SessionSummary {
                    session_id: s.session_id.clone(),
                    label: s.label.clone(),
                })
                .collect();
            to_json(SessionListResponse { sessions })
        }
        "session.view" => {
            let req: SessionRequest = parse_payload(payload)?;
            check_share_scope_fields(auth, Some(&req.session_id), None)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            to_json(build_session_view(st, store, &req.session_id)?)
        }
        "session.list_blocks" => {
            let req: SessionRequest = parse_payload(payload)?;
            check_share_scope_fields(auth, Some(&req.session_id), None)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            let mut blocks: Vec<BlockListing> = store
                .blocks
                .iter()
                .filter(|b| b.session_id == req.session_id)
                .filter(|b| {
                    auth.share_scope
                        .as_ref()
                        .is_none_or(|sh| sh.block_id == b.block_id)
                })
                .map(|b| block_entity_to_listing(st, store, b))
                .collect();
            blocks.sort_by(|a, b| a.block_id.cmp(&b.block_id));
            to_json(ListBlocksResponse { blocks })
        }
        "session.describe_block" => {
            let req: BlockRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            let Some(b) = store
                .block(&req.block_id)
                .filter(|b| b.session_id == req.session_id)
            else {
                return Err(RpcError::new(
                    ErrorCode::NotFound,
                    format!("no block {} in session {}", req.block_id, req.session_id),
                ));
            };
            let api = is_terminal_creator(&b.creator_name).then(terminal_block_api);
            to_json(DescribeBlockResponse {
                block: block_entity_to_listing(st, store, b),
                api,
            })
        }
        "session.list_clients" => {
            let req: SessionRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            let clients = st.event_bus.list_session_clients(&req.session_id);
            to_json(ListClientsResponse { clients })
        }
        "session.help" => {
            let req: SessionRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            let mut doc = build_help_all();
            if let Value::Object(ref mut map) = doc {
                map.insert(
                    "http".into(),
                    json!({ "base": "/api/v2/call", "session_id": req.session_id }),
                );
            }
            Ok(doc)
        }
        "session.attach" => {
            let req: SessionRequest = parse_payload(payload)?;
            check_share_scope_fields(auth, Some(&req.session_id), None)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            let Some(client_id) = origin.ws_client_id() else {
                return Err(RpcError::new(ErrorCode::BadRequest, "ws only"));
            };
            st.event_bus.join_session(client_id, &req.session_id);
            let view = build_session_view(st, store, &req.session_id)?;
            to_json(SessionAttachResponse {
                client_id: client_id.clone(),
                view,
            })
        }
        "session.attach_all" => {
            let req: AttachAllRequest = parse_payload(payload)?;
            let Some(client_id) = origin.ws_client_id() else {
                return Err(RpcError::new(ErrorCode::BadRequest, "ws only"));
            };
            st.event_bus.set_event_scope(client_id, req.event_scope);
            let sessions: Vec<SessionSummary> = store
                .sessions
                .iter()
                .map(|s| SessionSummary {
                    session_id: s.session_id.clone(),
                    label: s.label.clone(),
                })
                .collect();
            to_json(SessionListResponse { sessions })
        }
        "session.bootstrap" => {
            let req: BootstrapRequest = parse_payload(payload)?;
            if req.data_tickets.len() > BOOTSTRAP_DATA_TICKET_KINDS_MAX {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    format!(
                        "at most {BOOTSTRAP_DATA_TICKET_KINDS_MAX} data_tickets entries allowed"
                    ),
                ));
            }
            if let Some(ref share) = auth.share_scope {
                req.check_share(&share.session_id)?;
            }
            let Some(client_id) = origin.ws_client_id() else {
                return Err(RpcError::new(ErrorCode::BadRequest, "ws only"));
            };
            st.event_bus.set_event_scope(client_id, req.event_scope);
            let visible_sessions: Vec<SessionSummary> = store
                .sessions
                .iter()
                .filter(|s| {
                    auth.share_scope
                        .as_ref()
                        .is_none_or(|sh| sh.session_id == s.session_id)
                })
                .map(|s| SessionSummary {
                    session_id: s.session_id.clone(),
                    label: s.label.clone(),
                })
                .collect();

            let (selected_session, attached_sessions) = match &req.attach_session_ids {
                Some(explicit_ids) => {
                    let mut attached = Vec::new();
                    for sid in explicit_ids {
                        if let Some(sess) = store.sessions.iter().find(|s| &s.session_id == sid) {
                            st.event_bus.join_session(client_id, sid);
                            let view = build_session_view(st, store, sid)?;
                            attached.push(AttachedSession {
                                session: SessionSummary {
                                    session_id: sess.session_id.clone(),
                                    label: sess.label.clone(),
                                },
                                view,
                            });
                        }
                    }
                    (None, Some(attached))
                }
                None => {
                    let pick = req
                        .preferred_session_id
                        .as_ref()
                        .and_then(|pid| visible_sessions.iter().find(|s| &s.session_id == pid))
                        .or_else(|| visible_sessions.first())
                        .cloned();
                    let sel = if let Some(summary) = pick {
                        st.event_bus.join_session(client_id, &summary.session_id);
                        let view = build_session_view(st, store, &summary.session_id)?;
                        Some(AttachedSession {
                            session: summary,
                            view,
                        })
                    } else {
                        None
                    };
                    (sel, None)
                }
            };

            to_json(BootstrapResponse {
                client_id: client_id.clone(),
                server_status: build_server_status(st, store, foreign_count),
                attach_all: SessionListResponse {
                    sessions: visible_sessions,
                },
                selected_session,
                attached_sessions,
                data_tickets: Vec::new(),
            })
        }
        "session.detach" => {
            let req: SessionRequest = parse_payload(payload)?;
            check_share_scope_fields(auth, Some(&req.session_id), None)?;
            let Some(client_id) = origin.ws_client_id() else {
                return Err(RpcError::new(ErrorCode::BadRequest, "ws only"));
            };
            if st.event_bus.leave_session(client_id, &req.session_id) {
                // Pass owned blocks in this session on and free caller's undo holds there.
                let sess_blocks: Vec<BlockId> = store
                    .blocks
                    .iter()
                    .filter(|b| b.session_id == req.session_id)
                    .map(|b| b.block_id.clone())
                    .collect();
                let (_, owner_events) = st.runtime.disown_blocks(
                    &req.session_id,
                    client_id,
                    &sess_blocks,
                    "disconnect",
                    |c| st.event_bus.is_client_connected(c),
                );
                let (hold_kills, hold_events) = st
                    .runtime
                    .release_client_session_holds(client_id, &req.session_id);
                kill_after.extend(hold_kills);
                let mut all = owner_events;
                all.extend(hold_events);
                if !all.is_empty() {
                    st.event_bus.publish_batch(all);
                }
            }
            Ok(json!({}))
        }

        // Ownership
        "session.own_block" => {
            let req: OwnBlockRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            let Some(client_id) = origin.ws_client_id() else {
                return Err(RpcError::new(ErrorCode::BadRequest, "ws only"));
            };
            let target_ids: Vec<BlockId> = if req.block_ids.is_empty() {
                store
                    .blocks
                    .iter()
                    .filter(|b| b.session_id == req.session_id)
                    .map(|b| b.block_id.clone())
                    .collect()
            } else {
                for bid in &req.block_ids {
                    if !store
                        .block(bid)
                        .is_some_and(|b| b.session_id == req.session_id)
                    {
                        return Err(RpcError::new(
                            ErrorCode::BadRequest,
                            format!("unknown block {bid} in session {}", req.session_id),
                        ));
                    }
                }
                req.block_ids
            };
            let mode = req.mode.unwrap_or(OwnMode::Take);
            let reason = match mode {
                OwnMode::Take => "take",
                OwnMode::Request => "request",
            };
            let (blocks, events) =
                st.runtime
                    .own_blocks(&req.session_id, client_id, &target_ids, mode, reason);
            if !events.is_empty() {
                st.event_bus.publish_batch(events);
            }
            to_json(BlockOwnersResponse { blocks })
        }
        "session.disown_block" => {
            let req: DisownBlockRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            let Some(client_id) = origin.ws_client_id() else {
                return Err(RpcError::new(ErrorCode::BadRequest, "ws only"));
            };
            let target_ids: Vec<BlockId> = if req.block_ids.is_empty() {
                store
                    .blocks
                    .iter()
                    .filter(|b| b.session_id == req.session_id)
                    .map(|b| b.block_id.clone())
                    .collect()
            } else {
                for bid in &req.block_ids {
                    if !store
                        .block(bid)
                        .is_some_and(|b| b.session_id == req.session_id)
                    {
                        return Err(RpcError::new(
                            ErrorCode::BadRequest,
                            format!("unknown block {bid} in session {}", req.session_id),
                        ));
                    }
                }
                req.block_ids
            };
            let (blocks, events) = st.runtime.disown_blocks(
                &req.session_id,
                client_id,
                &target_ids,
                "disown",
                |c| st.event_bus.is_client_connected(c),
            );
            if !events.is_empty() {
                st.event_bus.publish_batch(events);
            }
            to_json(BlockOwnersResponse { blocks })
        }

        // Clients & Reply
        "client.list" => {
            let req: ClientListRequest = parse_payload(payload)?;
            let clients = st
                .event_bus
                .list_clients(&req.kinds, req.session_id.as_ref());
            to_json(ListClientsResponse { clients })
        }
        "client.inspect" => {
            let req: ClientInspectRequest = parse_payload(payload)?;
            let Some(client) = st.event_bus.inspect_client(&req.client_id) else {
                return Err(RpcError::new(
                    ErrorCode::NotFound,
                    format!("no client {}", req.client_id),
                ));
            };
            to_json(ClientInspectResponse {
                client,
                actions: Vec::new(),
            })
        }
        "client.set_label" => {
            let req: ClientSetLabelRequest = parse_payload(payload)?;
            if req.label.len() > CLIENT_LABEL_MAX_BYTES || req.label.chars().any(char::is_control) {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    format!(
                        "client label must be <= {CLIENT_LABEL_MAX_BYTES} bytes with no control characters"
                    ),
                ));
            }
            let Some(client_id) = origin.ws_client_id() else {
                return Err(RpcError::new(ErrorCode::BadRequest, "ws only"));
            };
            st.event_bus.set_client_label(client_id, req.label);
            Ok(json!({}))
        }
        "client.reply" => {
            let req: ClientReplyRequest = parse_payload(payload)?;
            if req.result.is_some() == req.error.is_some() {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "client.reply requires exactly one of result or error",
                ));
            }
            let Some(client_id) = origin.ws_client_id() else {
                return Err(RpcError::new(ErrorCode::BadRequest, "ws only"));
            };
            let outcome = if let Some(err) = req.error {
                Err(RpcError::new(parse_reply_error_code(&err.code), err.message))
            } else {
                Ok(req.result)
            };
            st.runtime
                .complete_perform(&req.call_id, client_id, outcome)?;
            Ok(json!({}))
        }
        "client.keymap" | "client.action" | "client.key" | "client.set_script" => {
            if name == "client.key" {
                let sid = payload
                    .and_then(|v| v.get("session_id"))
                    .and_then(Value::as_str)
                    .map(SessionId::new);
                check_session_and_attach(st, store, origin, name, spec.attach, sid.as_ref())?;
            }
            Err(RpcError::new(
                ErrorCode::NotSupported,
                format!("{name} is not supported yet (Lua scripting deferred)"),
            ))
        }

        // Target Resolution & Completion
        "target.resolve" => {
            let req: TargetResolveRequest = parse_payload(payload)?;
            let clients = st.event_bus.list_clients(&[], None);
            to_json(resolve_targets(store, &clients, &req)?)
        }
        "target.complete" => {
            let req: TargetCompleteRequest = parse_payload(payload)?;
            let clients = st.event_bus.list_clients(&[], None);
            to_json(complete_targets(store, &clients, &req)?)
        }

        // M5 stub (`data.connect` data tickets)
        "data.connect" => {
            let req: DataConnectRequest = parse_payload(payload)?;
            check_share_scope_fields(auth, Some(&req.session_id), Some(&req.block_id))?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(
                ErrorCode::NotSupported,
                "data.connect lands in v2.1 M5",
            ))
        }
        other => Err(RpcError::new(
            ErrorCode::MethodNotFound,
            format!("unhandled method {other:?}"),
        )),
    }
}
