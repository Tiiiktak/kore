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
    canonical_terminal_name, is_terminal_block, is_terminal_creator, method as lookup_method,
    parse_payload, resolve_block_host, validate_panel_config, Access, Attach, AttachAllRequest,
    AttachedSession, BlockCloseRequest, BlockCreatorListResponse, BlockEntity, BlockEventRequest,
    BlockId, BlockListing, BlockMethodRequest, BlockOwnersResponse, BlockRequest, BlockView,
    BootstrapRequest, BootstrapResponse, CallerKind, ClientActionInfo, ClientId,
    ClientInspectRequest, ClientInspectResponse, ClientListRequest, ClientPerformRequest,
    ClientPerformRequestedPayload, ClientPerformResponse, ClientPerformedPayload,
    ClientReplyRequest, ClientSetLabelRequest, CloseWindowRequest, ConfigReloadResponse,
    ConfigStatus, DataConnectRequest, DataConnectResponse, DataTicket, DescribeBlockResponse,
    DisownBlockRequest, Empty, ErrorCode, Event, FloatBlockRequest, FocusDirectionRequest,
    FocusHistoryReverseRequest, FocusHistoryReverseResponse, FocusPlace, FocusWindowRequest,
    HostCandidate, HostId, HostsChangedPayload, HostsPutRequest, HostsRemoveRequest,
    InputDedupKey, InputEvent, InputVerdict, KeymapChangedPayload, LayerRequest,
    ListBlocksResponse, ListClientsResponse, Listener, LocalPty, MethodSpec, MoveBlockRequest,
    MoveWindowRequest, NamedBlockMethodRequest, NewBlockRequest, NewLayerRequest, NewSplitRequest,
    NewWindowRequest, NodeId, ObjectModelStore, OwnBlockRequest, OwnMode, Placement,
    PrincipalIdentity, ResizeLayerRequest, ResizePaneRequest, RestackLayerRequest, RpcError,
    ServerStatus, ServerStopRequest, ServerVersion, ServerWhoami, SessionAttachResponse,
    SessionCreateRequest, SessionDestroyRequest, SessionId, SessionListResponse,
    SessionMoveRequest, SessionRequest, SessionSetLabelRequest, SessionSummary,
    SetBlockConfigRequest, SetBlockLabelRequest, SetLayerStateRequest, SetWindowLabelRequest,
    SizeChangedPayload, StoreChange, Surface, SwapBlocksRequest, TargetCompleteRequest,
    TargetResolveRequest, TerminalBlobReadArgs, TerminalCaptureArgs, TerminalFormatArgs,
    TerminalFormatResult, TerminalProcessResult, TerminalPwdResult, TerminalRenameArgs,
    TerminalResizeArgs, TerminalSendKeyArgs, TerminalSetEphemeralArgs, TerminalSizeResult,
    TerminalTitleResult, TerminalWakeResult, TerminalWriteArgs, TerminalWriteResult,
    TransferWindowRequest, UndoCloseResponse, WrapRequest, ZoomBlockRequest,
    BOOTSTRAP_DATA_TICKET_KINDS_MAX, BROWSER_CREATOR, CLIENT_LABEL_MAX_BYTES, FILE_CREATOR,
    FORMAT_MAX_BYTES, IDEMPOTENCY_KEY_MAX_BYTES, IDEMPOTENCY_TTL_SECS, KORE_API_MIN_REVISION,
    KORE_API_REVISION, MAX_MESSAGE_BYTES, SHARE_TERMINAL_METHODS, TERMINAL_CREATOR,
    TERMINAL_METHODS,
};
use kore_proto::{
    platform_string, rfc3339_from_unix, APP_VERSION, BUILD_COMMIT, BUILD_DIRTY, BUILD_TIME,
};
use kore_pty::CreateBlockOpts;
use serde_json::{json, Value};

use crate::api::net::default_daemon_addrs;
use crate::api::schema::{
    all_block_creators, browser_block_creator, build_help_all, file_block_creator,
    server_block_action_infos, terminal_block_api, tunnel_block_creator, TUNNEL_CREATOR,
    TUNNEL_LISTEN_FLAVOR,
};
use crate::api::TokenQ;
use crate::auth::{authenticate_request, AuthContext, UdsPeerCred};
use crate::data_stream::{DataTicketKind, DATA_SUBPROTOCOL_BYTES_V1};
use crate::event_bus::{rfc3339_now, unix_secs_to_rfc3339};
use crate::identity::mint_uuid_v7_string;
use crate::keymap::KeyLayer;
use crate::object_ops::{
    mint_block_id, mint_session_id, mint_window_id, now_ms, op_block_close, op_close_layer,
    op_close_window, op_detach_block, op_float_block, op_focus_block, op_focus_direction,
    op_focus_step_pane, op_focus_step_window, op_focus_window, op_move_block, op_move_window,
    op_new_block, op_new_layer, op_new_split, op_new_window, op_resize_layer, op_resize_pane,
    op_restack_layer, op_session_create, op_session_destroy, op_session_move,
    op_session_set_label, op_set_block_config, op_set_block_label, op_set_layer_state,
    op_set_window_label,
    op_swap_blocks, op_transfer_window, op_undo_restore_block, op_undo_restore_session,
    op_undo_restore_window, op_zoom_block, prepare_layout_blocks, validate_entity_label,
    validate_flavor, validate_new_layer_target, validate_new_split_anchor, PreparedBlock,
};
use crate::runtime_state::{RemoteBlockRoute, UndoItem};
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
        confirm_token: Option<String>,
    },
    /// Over HTTP `POST /api/v2/call/:method` or a read-only `GET` alias
    /// (transient `kind: cli` `attach_all` principal).
    Rest,
    /// Over HTTP with an explicit `X-Kore-Confirm: <token>` 2FA header.
    RestConfirmed(String),
}

impl RpcOrigin {
    pub fn is_rest(&self) -> bool {
        matches!(self, RpcOrigin::Rest | RpcOrigin::RestConfirmed(_))
    }

    pub fn confirm_token(&self) -> Option<&str> {
        match self {
            RpcOrigin::RestConfirmed(tok) => Some(tok.as_str()),
            RpcOrigin::Ws { confirm_token, .. } => confirm_token.as_deref(),
            RpcOrigin::Rest => None,
        }
    }

    pub fn ws_client_id(&self) -> Option<&ClientId> {
        match self {
            RpcOrigin::Ws { client_id, .. } => Some(client_id),
            RpcOrigin::Rest | RpcOrigin::RestConfirmed(_) => None,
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
    remote: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
    AxumPath(method): AxumPath<String>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
    body: Bytes,
) -> Response {
    let cred = peer_cred.and_then(|e| e.0);
    let peer_pid = cred.as_ref().and_then(|c| c.pid);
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
    if matches!(
        method.as_str(),
        "session.destroy"
            | "session.close_window"
            | "session.close_layer"
            | "block.close"
            | "server.stop"
    ) {
        let remote_addr = remote
            .map(|c| c.0.to_string())
            .unwrap_or_else(|| if is_uds.0 { "uds".into() } else { "unknown".into() });
        let ua = headers
            .get("user-agent")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let xff = headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let peer_cmd = peer_pid.and_then(|pid| {
            std::fs::read(format!("/proc/{pid}/cmdline"))
                .ok()
                .map(|raw| {
                    raw.split(|&b| b == 0)
                        .filter(|s| !s.is_empty())
                        .map(|s| String::from_utf8_lossy(s).into_owned())
                        .collect::<Vec<_>>()
                        .join(" ")
                })
        });
        tracing::warn!(
            method = %method,
            remote_addr = %remote_addr,
            is_uds = is_uds.0,
            peer_pid = ?peer_pid,
            peer_cmd = ?peer_cmd,
            principal = ?auth.principal,
            user_agent = %ua,
            x_forwarded_for = %xff,
            payload = ?payload,
            "audit destructive REST RPC"
        );
    }
    let confirm_hdr = headers
        .get("x-kore-confirm")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    // Universal Invariant I4: transparent Hub -> Peer RPC proxy via `X-Kore-Node`
    // header or `?node_ip=` query parameter (using Hub's stored peer token).
    let node_hdr = headers
        .get("x-kore-node")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| q.node_ip.as_deref().map(str::trim).filter(|s| !s.is_empty()));
    if let Some(node_q) = node_hdr {
        // Security (Confused-Deputy Prevention): Hub->Peer proxying authenticates to the
        // peer using Hub's Owner `peer.token`, so ONLY Owner callers may proxy RPCs across
        // cluster nodes (Share links and PairedClients are strictly denied).
        if !Access::Owner.allows(auth.caller) {
            return rpc_http_response(Err(RpcError::new(
                ErrorCode::Refused,
                "cross-node RPC proxying requires owner credentials",
            )));
        }
        match st.cluster.resolve_peer(
            node_q,
            &st.self_ip,
            &st.label,
            &st.identity.host_id.0,
            &st.identity.node_id.0,
        ) {
            crate::cluster::PeerMatch::Local => {}
            crate::cluster::PeerMatch::Remote(peer) => {
                let (code, val) = st
                    .cluster
                    .proxy_rpc(&peer, &method, payload.as_ref(), confirm_hdr.as_deref())
                    .await;
                return (code, Json(val)).into_response();
            }
            crate::cluster::PeerMatch::NotFound => {
                return rpc_http_response(Err(RpcError::new(
                    ErrorCode::NotFound,
                    format!("unknown remote node: {node_q}"),
                )));
            }
            crate::cluster::PeerMatch::Ambiguous(cands) => {
                return rpc_http_response(Err(RpcError::new(
                    ErrorCode::BadRequest,
                    format!("ambiguous remote node {node_q:?}; matches: {}", cands.join(", ")),
                )));
            }
        }
    }
    let origin = match confirm_hdr {
        Some(tok) => RpcOrigin::RestConfirmed(tok),
        None => RpcOrigin::Rest,
    };
    let res = dispatch_rpc(&st, &auth, &origin, &method, payload.as_ref()).await;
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
    // Allow WS clients (e.g. Web Workbench) to supply an optional `confirm_token`
    // field on destructive RPC payloads without breaking `deny_unknown_fields` parsers.
    let (confirm_token, cleaned_owned): (Option<String>, Option<Value>) = match payload {
        Some(Value::Object(map)) if map.contains_key("confirm_token") => {
            let mut cloned = map.clone();
            let tok = cloned
                .remove("confirm_token")
                .and_then(|v| v.as_str().map(str::trim).map(ToString::to_string))
                .filter(|s| !s.is_empty());
            (tok, Some(Value::Object(cloned)))
        }
        _ => (None, None),
    };
    let effective_payload = cleaned_owned.as_ref().or(payload);
    let origin = RpcOrigin::Ws {
        client_id: client_id.clone(),
        conn_id,
        dedup_key: dedup_key.clone(),
        request_id,
        confirm_token,
    };
    let _ = dispatch_rpc(st, auth, &origin, method, effective_payload).await;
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
        RpcOrigin::Rest | RpcOrigin::RestConfirmed(_) => {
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

#[derive(Debug, Clone)]
struct RemotePeerTarget {
    base_url: String,
    token: String,
    node_ip: String,
    host_id: Option<HostId>,
    node_id: Option<NodeId>,
}

#[derive(Debug, Clone)]
enum ResolvedTargetHost {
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

fn resolve_target_host_for_create(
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

async fn forward_rpc_to_peer(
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

async fn spawn_remote_block_on_peer(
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

fn is_loopback_bind_host(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "" | "127.0.0.1" | "::1" | "localhost"
    )
}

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

fn register_remote_routes(st: &DaemonState, routes: &[(BlockId, RemoteBlockRoute)]) {
    for (bid, route) in routes {
        st.runtime.register_remote_block(bid.clone(), route.clone());
    }
}

fn resolve_remote_route_for_block(st: &DaemonState, blk: &BlockEntity) -> Option<RemoteBlockRoute> {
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

fn cleanup_remote_spawned(st: &DaemonState, routes: &[(BlockId, RemoteBlockRoute)]) {
    for (_, route) in routes {
        let st_c = st.clone();
        let route_c = route.clone();
        tokio::spawn(async move {
            close_remote_block_on_peer(&st_c, &route_c).await;
        });
    }
}

fn cleanup_killed_ptys(st: &DaemonState, block_ids: &[BlockId]) {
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

fn mark_live_ptys(st: &DaemonState, block_ids: &[BlockId]) {
    let home = Some(st.identity.node_id.clone());
    for bid in block_ids {
        // Skip non-PTY blocks (e.g. local tunnel listeners tracked in local_spawned for rollback).
        if st.pty.get_block(bid.as_str()).is_some() {
            st.model_store
                .set_local_pty(bid.clone(), Some(LocalPty::Live { home: home.clone() }));
        }
    }
}

fn build_server_status(
    st: &DaemonState,
    store: &ObjectModelStore,
    foreign_count: u64,
    is_share: bool,
) -> ServerStatus {
    let mut listeners = Vec::new();
    if !is_share {
        let sock = st.runtime_dir.join("daemon.sock");
        listeners.push(Listener {
            endpoint: format!("unix://{}", sock.display()),
            transport: "unix".into(),
            addresses: vec![sock.display().to_string()],
            admission: Some("peer_uid".into()),
            primary: Some(true),
        });
        if st.bind_port > 0 {
            let scheme = if st.tls_enabled { "https" } else { "http" };
            listeners.push(Listener {
                endpoint: format!("{scheme}://{}:{}", st.self_ip, st.bind_port),
                transport: if st.tls_enabled { "tls".into() } else { "tcp".into() },
                addresses: vec![format!("{}:{}", st.self_ip, st.bind_port)],
                admission: Some("bearer_token".into()),
                primary: Some(false),
            });
        }
    }
    ServerStatus {
        pid: if is_share { 0 } else { std::process::id() as i64 },
        instance_id: st.identity.node_id.0.clone(),
        host_id: st.identity.host_id.clone(),
        started_at: unix_secs_to_rfc3339(st.started_epoch),
        exit_empty: false,
        session_count: if is_share { 1 } else { store.sessions.len() as u64 },
        config: ConfigStatus {
            generation: st.runtime.config_generation(),
            hash: st.hosts_store.hash(),
        },
        api_revision: Some(KORE_API_REVISION),
        api_min_revision: Some(KORE_API_MIN_REVISION),
        listeners,
        tailscale: None,
        pairing: if is_share { None } else { Some(st.pairing.status_json()) },
        version: Some(APP_VERSION.to_string()),
        boot_id: Some(st.boot_id.clone()),
        node_id: Some(st.identity.node_id.clone()),
        foreign_blocks: if is_share { None } else { (foreign_count > 0).then_some(foreign_count) },
    }
}

fn build_session_view(
    st: &DaemonState,
    store: &ObjectModelStore,
    session_id: &SessionId,
    share_scope: Option<&crate::auth::OwnedShareScope>,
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
            let mut bv = block_entity_to_view(st, store, b);
            if let Some(sh) = share_scope {
                if &sh.block_id != bid {
                    bv.panel_config = None;
                }
            }
            bv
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
        panel_config: b.panel_config.clone(),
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
        panel_config: b.panel_config.clone(),
    }
}

fn parse_mod_flags(p: &serde_json::Map<String, Value>) -> (bool, bool, bool, bool) {
    let mut shift = p.get("shift").and_then(Value::as_bool).unwrap_or(false);
    let mut alt = p.get("alt").and_then(Value::as_bool).unwrap_or(false);
    let mut ctrl = p.get("ctrl").and_then(Value::as_bool).unwrap_or(false);
    let mut meta = p
        .get("meta")
        .or_else(|| p.get("super"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut apply_mod = |part: &str| match part.trim().to_ascii_lowercase().as_str() {
        "shift" => shift = true,
        "alt" | "opt" | "option" => alt = true,
        "ctrl" | "control" => ctrl = true,
        "super" | "meta" | "cmd" | "command" => meta = true,
        _ => {}
    };
    if let Some(mods) = p.get("mods").and_then(Value::as_str) {
        for part in mods.split('+') {
            apply_mod(part);
        }
    } else if let Some(mods) = p.get("mods").and_then(Value::as_array) {
        for part in mods.iter().filter_map(Value::as_str) {
            apply_mod(part);
        }
    }
    (shift, alt, ctrl, meta)
}

fn encode_key_with_mods(
    p: &serde_json::Map<String, Value>,
    vt_mode_bits: u32,
) -> Result<Vec<u8>, RpcError> {
    if let Some(data) = p.get("data").and_then(Value::as_str) {
        return Ok(data.as_bytes().to_vec());
    }
    let (shift, alt, ctrl, meta) = parse_mod_flags(p);
    let has_mod = shift || alt || ctrl || meta;
    let app_cursor = (vt_mode_bits & mode_bits::APP_CURSOR_KEYS) != 0;
    let xterm_mod = 1u8
        + u8::from(shift)
        + if alt { 2 } else { 0 }
        + if ctrl { 4 } else { 0 }
        + if meta { 8 } else { 0 };

    // If no non-shift modifiers and literal text is provided, prefer text directly.
    if !ctrl && !alt && !meta {
        if let Some(text) = p.get("text").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            return Ok(text.as_bytes().to_vec());
        }
    }

    let raw_key = p.get("key").and_then(Value::as_str).unwrap_or("");
    let text_fallback = p.get("text").and_then(Value::as_str).unwrap_or("");
    if raw_key.is_empty() && text_fallback.is_empty() {
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            "key event requires key, text, or data",
        ));
    }

    let norm = raw_key.to_ascii_lowercase();
    let csi_letter = |ch: char| -> Vec<u8> {
        if has_mod {
            format!("\x1b[1;{xterm_mod}{ch}").into_bytes()
        } else if app_cursor && matches!(ch, 'A' | 'B' | 'C' | 'D' | 'H' | 'F') {
            format!("\x1bO{ch}").into_bytes()
        } else {
            format!("\x1b[{ch}").into_bytes()
        }
    };
    let csi_tilde = |num: u8| -> Vec<u8> {
        if has_mod {
            format!("\x1b[{num};{xterm_mod}~").into_bytes()
        } else {
            format!("\x1b[{num}~").into_bytes()
        }
    };

    let bytes = match norm.as_str() {
        "enter" | "return" | "numpad_enter" => {
            if alt { b"\x1b\r".to_vec() } else { b"\r".to_vec() }
        }
        "tab" => {
            if shift { b"\x1b[Z".to_vec() } else if alt { b"\x1b\t".to_vec() } else { b"\t".to_vec() }
        }
        "escape" | "esc" => b"\x1b".to_vec(),
        "backspace" | "numpad_backspace" => {
            if alt { b"\x1b\x7f".to_vec() } else if ctrl { b"\x08".to_vec() } else { b"\x7f".to_vec() }
        }
        "space" => {
            if ctrl { vec![0x00] } else if alt { b"\x1b ".to_vec() } else { b" ".to_vec() }
        }
        "up" | "arrowup" | "arrow_up" => csi_letter('A'),
        "down" | "arrowdown" | "arrow_down" => csi_letter('B'),
        "right" | "arrowright" | "arrow_right" => csi_letter('C'),
        "left" | "arrowleft" | "arrow_left" => csi_letter('D'),
        "home" => csi_letter('H'),
        "end" => csi_letter('F'),
        "insert" => csi_tilde(2),
        "delete" => csi_tilde(3),
        "pageup" | "page_up" => csi_tilde(5),
        "pagedown" | "page_down" => csi_tilde(6),
        "f1" => if has_mod { format!("\x1b[1;{xterm_mod}P").into_bytes() } else { b"\x1bOP".to_vec() },
        "f2" => if has_mod { format!("\x1b[1;{xterm_mod}Q").into_bytes() } else { b"\x1bOQ".to_vec() },
        "f3" => if has_mod { format!("\x1b[1;{xterm_mod}R").into_bytes() } else { b"\x1bOR".to_vec() },
        "f4" => if has_mod { format!("\x1b[1;{xterm_mod}S").into_bytes() } else { b"\x1bOS".to_vec() },
        "f5" => csi_tilde(15),
        "f6" => csi_tilde(17),
        "f7" => csi_tilde(18),
        "f8" => csi_tilde(19),
        "f9" => csi_tilde(20),
        "f10" => csi_tilde(21),
        "f11" => csi_tilde(23),
        "f12" => csi_tilde(24),
        _ => {
            // Map W3C `key_a`..`key_z` / `digit_0`..`digit_9` / single char
            let ch_opt: Option<char> = if let Some(rest) = norm.strip_prefix("key_") {
                rest.chars().next().filter(|_| rest.len() == 1)
            } else if let Some(rest) = norm.strip_prefix("digit_") {
                rest.chars().next().filter(|_| rest.len() == 1)
            } else if !text_fallback.is_empty() && text_fallback.chars().count() == 1 {
                text_fallback.chars().next()
            } else if raw_key.chars().count() == 1 {
                raw_key.chars().next()
            } else {
                None
            };
            if let Some(ch) = ch_opt {
                if ctrl {
                    let c_byte = match ch {
                        'a'..='z' => (ch as u8) - b'a' + 1,
                        'A'..='Z' => (ch as u8) - b'A' + 1,
                        '@' | ' ' | '2' => 0x00,
                        '[' | '3' => 0x1b,
                        '\\' | '4' => 0x1c,
                        ']' | '5' => 0x1d,
                        '^' | '6' => 0x1e,
                        '_' | '7' | '/' => 0x1f,
                        '?' | '8' => 0x7f,
                        other => other as u8,
                    };
                    if alt { vec![0x1b, c_byte] } else { vec![c_byte] }
                } else {
                    let effective = if shift && ch.is_ascii_lowercase() {
                        ch.to_ascii_uppercase()
                    } else {
                        ch
                    };
                    let mut out = Vec::new();
                    if alt {
                        out.push(0x1b);
                    }
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(effective.encode_utf8(&mut buf).as_bytes());
                    out
                }
            } else if !text_fallback.is_empty() {
                text_fallback.as_bytes().to_vec()
            } else {
                raw_key.as_bytes().to_vec()
            }
        }
    };
    Ok(bytes)
}

fn encode_mouse_bytes(cb: u8, col_1based: u32, row_1based: u32, release: bool, use_sgr: bool) -> Vec<u8> {
    let cx = col_1based.max(1);
    let cy = row_1based.max(1);
    if use_sgr {
        let suffix = if release { 'm' } else { 'M' };
        format!("\x1b[<{cb};{cx};{cy}{suffix}").into_bytes()
    } else if cx <= 223 && cy <= 223 {
        let b = if release { (cb & !0x03) | 3 } else { cb };
        vec![0x1b, b'[', b'M', b.saturating_add(32), (cx as u8).saturating_add(32), (cy as u8).saturating_add(32)]
    } else {
        let suffix = if release { 'm' } else { 'M' };
        format!("\x1b[<{cb};{cx};{cy}{suffix}").into_bytes()
    }
}

fn encode_block_input_event(ev: &InputEvent, vt_mode_bits: u32) -> Result<Vec<u8>, RpcError> {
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
            if (vt_mode_bits & mode_bits::BRACKETED_PASTE) != 0 {
                let mut out = Vec::with_capacity(text.len() + 12);
                out.extend_from_slice(b"\x1b[200~");
                out.extend_from_slice(text.as_bytes());
                out.extend_from_slice(b"\x1b[201~");
                Ok(out)
            } else {
                Ok(text.as_bytes().to_vec())
            }
        }
        "key" => {
            let Some(p) = ev.payload.as_ref().and_then(Value::as_object) else {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "key event requires payload object",
                ));
            };
            if p.get("action").and_then(Value::as_str) == Some("release") {
                return Ok(Vec::new());
            }
            encode_key_with_mods(p, vt_mode_bits)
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
        "mouse" => {
            let Some(p) = ev.payload.as_ref().and_then(Value::as_object) else {
                return Ok(Vec::new());
            };
            let action = p
                .get("action")
                .or_else(|| p.get("kind"))
                .and_then(Value::as_str)
                .unwrap_or("press");
            let col = p
                .get("col")
                .or_else(|| p.get("column"))
                .or_else(|| p.get("x"))
                .and_then(Value::as_u64)
                .unwrap_or(1) as u32;
            let row = p
                .get("row")
                .or_else(|| p.get("y"))
                .and_then(Value::as_u64)
                .unwrap_or(1) as u32;
            let btn_code: u8 = match p.get("button") {
                Some(Value::Number(n)) => n.as_u64().unwrap_or(0) as u8,
                Some(Value::String(s)) => match s.to_ascii_lowercase().as_str() {
                    "left" | "primary" => 0,
                    "middle" | "auxiliary" => 1,
                    "right" | "secondary" => 2,
                    "none" => 3,
                    _ => 0,
                },
                _ => 0,
            };
            let (shift, alt, ctrl, meta) = parse_mod_flags(p);
            let mut cb = btn_code & 0x03;
            if shift { cb |= 4; }
            if alt || meta { cb |= 8; }
            if ctrl { cb |= 16; }
            if matches!(action, "move" | "drag" | "motion") {
                cb |= 32;
            }
            let release = matches!(action, "release" | "up");
            let use_sgr = (vt_mode_bits & mode_bits::MOUSE_SGR) != 0
                || (vt_mode_bits & mode_bits::MOUSE_ANY) == 0;
            Ok(encode_mouse_bytes(cb, col, row, release, use_sgr))
        }
        "wheel" => {
            let Some(p) = ev.payload.as_ref().and_then(Value::as_object) else {
                return Ok(Vec::new());
            };
            let col = p
                .get("col")
                .or_else(|| p.get("column"))
                .or_else(|| p.get("x"))
                .and_then(Value::as_u64)
                .unwrap_or(1) as u32;
            let row = p
                .get("row")
                .or_else(|| p.get("y"))
                .and_then(Value::as_u64)
                .unwrap_or(1) as u32;
            let dy = p
                .get("delta_y")
                .or_else(|| p.get("dy"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let dx = p
                .get("delta_x")
                .or_else(|| p.get("dx"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let dir = p.get("direction").and_then(Value::as_str).unwrap_or("");
            let base: u8 = if dir.eq_ignore_ascii_case("up") || dy < 0.0 {
                64
            } else if dir.eq_ignore_ascii_case("down") || dy > 0.0 {
                65
            } else if dir.eq_ignore_ascii_case("left") || dx < 0.0 {
                66
            } else if dir.eq_ignore_ascii_case("right") || dx > 0.0 {
                67
            } else {
                64
            };
            let (shift, alt, ctrl, meta) = parse_mod_flags(p);
            let mut cb = base;
            if shift { cb |= 4; }
            if alt || meta { cb |= 8; }
            if ctrl { cb |= 16; }
            let use_sgr = (vt_mode_bits & mode_bits::MOUSE_SGR) != 0
                || (vt_mode_bits & mode_bits::MOUSE_ANY) == 0;
            Ok(encode_mouse_bytes(cb, col, row, false, use_sgr))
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
    if let Err(e) = check_share_scope_fields(auth, Some(&req.session_id), Some(&req.block_id)) {
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
        return Err(e);
    }
    let canon = canonical_terminal_name(&req.method);
    let m_short = canon.rsplit_once('.').map_or(canon.as_ref(), |(_, m)| m);

    // Handle `com.superlogical.tunnel` block methods (e.g. `info`).
    let tunnel_blk = st.model_store.read_locked(|store| {
        store
            .block(&req.block_id)
            .filter(|b| b.session_id == req.session_id && b.creator_name == TUNNEL_CREATOR)
            .cloned()
    });
    if let Some(blk) = tunnel_blk {
        let out = if m_short == "info" {
            let opts = blk.options.unwrap_or_else(|| json!({}));
            let mode = if blk.flavor == TUNNEL_LISTEN_FLAVOR {
                "listen"
            } else {
                "dial"
            };
            let (listen, conns) = if let Some((l, c)) = st
                .data_tickets
                .tunnel_listener_info(blk.block_id.as_str())
            {
                (l, c)
            } else {
                (
                    opts.get("listen")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    st.data_tickets.block_conn_count(blk.block_id.as_str()),
                )
            };
            let connect = opts
                .get("connect")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let direction = opts
                .get("direction")
                .and_then(Value::as_str)
                .unwrap_or(if mode == "listen" { "remote" } else { "local" })
                .to_string();
            Ok(json!({
                "mode": mode,
                "direction": direction,
                "listen": listen,
                "connect": connect,
                "connections": conns,
                "active": true,
            }))
        } else {
            Err(RpcError::new(
                ErrorCode::MethodNotFound,
                format!("unknown tunnel block method {:?}", req.method),
            ))
        };
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, out.clone()));
        return out;
    }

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

/// Validate a terminal file-operation path (`list_dir`, `download_begin`, `upload_begin`)
/// against the same canonical workspace sandbox as `/api/v2/fs/*` (`fs_api`), plus explicit
/// protection of daemon credentials/sockets inside `<runtime_dir>`.
fn validate_terminal_fs_path(
    st: &DaemonState,
    auth: &AuthContext,
    block_cwd: &str,
    candidate: &std::path::Path,
    must_exist: bool,
) -> Result<std::path::PathBuf, RpcError> {
    let cwds: Vec<String> = if block_cwd.trim().is_empty() {
        Vec::new()
    } else {
        vec![block_cwd.to_string()]
    };
    let roots = crate::fs_api::collect_roots(&cwds, false);
    let candidate_str = candidate.to_string_lossy();
    let is_owner = Access::Owner.allows(auth.caller);
    crate::fs_api::resolve_safe_path_guarded(
        &candidate_str,
        &roots,
        &st.runtime_dir,
        is_owner,
        must_exist,
        false,
    )
    .map_err(|e| {
        let msg = e.to_string();
        if msg.contains("No such file") || msg.contains("not found") {
            RpcError::new(ErrorCode::NotFound, format!("path not found: {candidate_str}"))
        } else {
            RpcError::new(ErrorCode::Refused, msg)
        }
    })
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
        if !is_terminal_block(&blk.creator_name, &blk.flavor) {
            if method_name == "resize" {
                return Ok((true, blk.clone()));
            }
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                format!(
                    "block {block_id} (flavor {:?}) is not a terminal block",
                    blk.flavor
                ),
            ));
        }
        Ok((store.is_local(blk), blk.clone()))
    });

    let (is_local, blk_entity) = match pre {
        Ok(v) => v,
        Err(e) => {
            if method_name == "process" && e.code == ErrorCode::NotFound {
                if let Some(code) = st.runtime.get_recent_exit(&block_id) {
                    let ok = to_json(TerminalProcessResult {
                        foreground: None,
                        child: None,
                        ancestors: Vec::new(),
                        home: std::env::var("HOME").ok(),
                        last_exit: Some(kore_proto::object_model::LastExit {
                            exit_code: code,
                            error: None,
                        }),
                    });
                    st.model_store
                        .read_locked(|_| origin.send_ws_response(st, ok.clone()));
                    return ok;
                }
            }
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };
    if !is_terminal_block(&blk_entity.creator_name, &blk_entity.flavor) && method_name == "resize" {
        let ok = Ok(json!({}));
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, ok.clone()));
        return ok;
    }
    let last_exit = blk_entity.last_exit.clone();

    if !is_local {
        let outcome = if let Some(route) = resolve_remote_route_for_block(st, &blk_entity) {
            let mut fwd = json!({
                "session_id": route.peer_session_id,
                "block_id": route.peer_block_id,
            });
            if let Some(a) = args {
                fwd["args"] = a;
            }
            if let Some(cs) = client_seq {
                fwd["client_seq"] = json!(cs);
            }
            let target_method = format!("{TERMINAL_CREATOR}.{method_name}");
            forward_rpc_to_peer(st, &route.peer_base_url, &route.peer_token, &target_method, &fwd).await
        } else {
            Err(RpcError::new(
                ErrorCode::HostUnreachable,
                "remote block host unreachable",
            ))
        };
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, outcome.clone()));
        return outcome;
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
        "write" => match parse_payload::<TerminalWriteArgs>(args.as_ref()) {
            Ok(parsed) => {
                write_terminal_bytes_deduped(
                    st,
                    origin,
                    &block_id,
                    is_exited,
                    parsed.data.into_bytes(),
                    client_seq,
                )
                .await
            }
            Err(e) => Err(e),
        },
        "send_key" => match parse_payload::<TerminalSendKeyArgs>(args.as_ref()) {
            Ok(parsed) => {
                let mut key_list = Vec::new();
                if let Some(k) = parsed.key {
                    key_list.push(k);
                }
                key_list.extend(parsed.keys);
                if key_list.is_empty() {
                    Err(RpcError::new(
                        ErrorCode::BadRequest,
                        "send_key requires key or non-empty keys",
                    ))
                } else {
                    let mut bytes = Vec::new();
                    let mut encode_err = None;
                    for k in &key_list {
                        match encode_named_key(k) {
                            Ok(b) => bytes.extend_from_slice(&b),
                            Err(e) => {
                                encode_err = Some(e);
                                break;
                            }
                        }
                    }
                    if let Some(e) = encode_err {
                        Err(e)
                    } else {
                        write_terminal_bytes_deduped(
                            st,
                            origin,
                            &block_id,
                            is_exited,
                            bytes,
                            client_seq,
                        )
                        .await
                    }
                }
            }
            Err(e) => Err(e),
        },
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
            let desired = st.runtime.record_desired_size(
                &block_id,
                caller_cid.clone(),
                u32::from(cols),
                u32::from(rows),
                rfc3339_now(),
            );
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
                desired,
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
                desired: st.runtime.desired_sizes(&block_id),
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
            let alt_screen = (bits & mode_bits::ALT_SCREEN) != 0;
            let mk_mode = |name: &str, number: u16, set: bool, default_on: bool| -> Value {
                let mut m = serde_json::Map::new();
                m.insert("name".into(), json!(name));
                m.insert("number".into(), json!(number));
                m.insert("set".into(), json!(set));
                m.insert("enabled".into(), json!(set));
                if default_on {
                    m.insert("default".into(), json!(true));
                }
                Value::Object(m)
            };
            let modes = vec![
                mk_mode("cursor_keys", 1, (bits & mode_bits::APP_CURSOR_KEYS) != 0, false),
                mk_mode("wraparound", 7, (bits & mode_bits::AUTO_WRAP) != 0, true),
                mk_mode("cursor_visible", 25, (bits & mode_bits::CURSOR_VISIBLE) != 0, true),
                mk_mode("mouse_event_any", 1003, (bits & mode_bits::MOUSE_ANY) != 0, false),
                mk_mode("focus_event", 1004, (bits & mode_bits::FOCUS_EVENTS) != 0, false),
                mk_mode("mouse_format_sgr", 1006, (bits & mode_bits::MOUSE_SGR) != 0, false),
                mk_mode("alt_screen_save_cursor_clear_enter", 1049, alt_screen, false),
                mk_mode("bracketed_paste", 2004, (bits & mode_bits::BRACKETED_PASTE) != 0, false),
                mk_mode("synchronized_output", 2026, (bits & mode_bits::SYNC_OUTPUT) != 0, false),
            ];
            Ok(json!({
                "screen": if alt_screen { "alternate" } else { "primary" },
                "modes": modes,
            }))
        })(),
        "clipboard_read" => (|| {
            let obj = match args.as_ref() {
                None | Some(Value::Null) => serde_json::Map::new(),
                Some(Value::Object(m)) => m.clone(),
                Some(_) => {
                    return Err(RpcError::new(
                        ErrorCode::BadRequest,
                        "clipboard_read args must be an object",
                    ));
                }
            };
            let id = obj.get("id").and_then(Value::as_u64);
            let offset = obj.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
            let max_bytes = obj
                .get("max_bytes")
                .and_then(Value::as_u64)
                .filter(|&n| n > 0)
                .unwrap_or(FORMAT_MAX_BYTES)
                .min(FORMAT_MAX_BYTES) as usize;
            let entry = st
                .pty
                .clipboard_read(block_id.as_str(), id)
                .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
            let Some(entry) = entry else {
                return Err(RpcError::new(
                    ErrorCode::NotFound,
                    "no clipboard entry available for block",
                ));
            };
            let total = entry.data.len() as u64;
            let mut start = offset.min(entry.data.len());
            while start < entry.data.len() && !entry.data.is_char_boundary(start) {
                start += 1;
            }
            let chunk = slice_utf8_prefix(&entry.data[start..], max_bytes);
            let eof = start + chunk.len() >= entry.data.len();
            Ok(json!({
                "id": entry.id,
                "data": chunk,
                "total": total,
                "eof": eof,
            }))
        })(),
        "input_mode" => (|| {
            let _: Empty = parse_payload(args.as_ref())?;
            let (echo, canonical, signals) = st
                .pty
                .terminal_input_mode(block_id.as_str())
                .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
            Ok(json!({
                "echo": echo,
                "canonical": canonical,
                "signals": signals,
            }))
        })(),
        "list_dir" => (|| {
            let obj = match args.as_ref() {
                None | Some(Value::Null) => serde_json::Map::new(),
                Some(Value::Object(m)) => m.clone(),
                Some(_) => {
                    return Err(RpcError::new(
                        ErrorCode::BadRequest,
                        "list_dir args must be an object",
                    ));
                }
            };
            let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
            let base_pwd = st
                .pty
                .terminal_pwd(block_id.as_str())
                .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
            let base_dir = if base_pwd.trim().is_empty() {
                home.clone()
            } else {
                base_pwd
            };
            let raw_path = obj
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let candidate = if raw_path.is_empty() {
                std::path::PathBuf::from(&base_dir)
            } else if raw_path == "~" {
                std::path::PathBuf::from(&home)
            } else if let Some(rest) = raw_path.strip_prefix("~/") {
                std::path::PathBuf::from(&home).join(rest)
            } else {
                let p = std::path::Path::new(raw_path);
                if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    std::path::PathBuf::from(&base_dir).join(p)
                }
            };
            let target_path =
                match validate_terminal_fs_path(st, auth, &base_dir, &candidate, true) {
                    Ok(p) => p,
                    Err(e) => {
                        return Err(e);
                    }
                };
            let prefix = obj.get("prefix").and_then(Value::as_str).unwrap_or("");
            let include_files = obj.get("files").and_then(Value::as_bool).unwrap_or(true);
            let limit = obj
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(200)
                .clamp(1, 1000) as usize;
            let resolved_str = target_path.display().to_string();
            let rd = match std::fs::read_dir(&target_path) {
                Ok(r) => r,
                Err(e) => {
                    let status = match e.kind() {
                        std::io::ErrorKind::NotFound => "not_found",
                        std::io::ErrorKind::PermissionDenied => "permission_denied",
                        _ => "not_directory",
                    };
                    return Ok(json!({
                        "path": resolved_str,
                        "home": home,
                        "status": status,
                        "entries": [],
                        "truncated": false,
                    }));
                }
            };
            let mut all_entries: Vec<(String, bool, bool)> = Vec::new();
            for ent in rd.flatten() {
                let name = ent.file_name().to_string_lossy().to_string();
                if !prefix.is_empty() && !name.starts_with(prefix) {
                    continue;
                }
                let sym = ent.file_type().map(|t| t.is_symlink()).unwrap_or(false);
                let is_dir = std::fs::metadata(ent.path()).map(|m| m.is_dir()).unwrap_or(false);
                let is_file = !is_dir;
                if is_file && !include_files {
                    continue;
                }
                all_entries.push((name, sym, is_file));
            }
            all_entries.sort_by(|a, b| a.0.cmp(&b.0));
            let truncated = all_entries.len() > limit;
            all_entries.truncate(limit);
            let entries: Vec<Value> = all_entries
                .into_iter()
                .map(|(name, symlink, file)| {
                    let mut e = serde_json::Map::new();
                    e.insert("name".into(), json!(name));
                    if symlink {
                        e.insert("symlink".into(), json!(true));
                    }
                    if file {
                        e.insert("file".into(), json!(true));
                    }
                    Value::Object(e)
                })
                .collect();
            Ok(json!({
                "path": resolved_str,
                "home": home,
                "status": "ok",
                "entries": entries,
                "truncated": truncated,
            }))
        })(),
        "ports" => match parse_payload::<Empty>(args.as_ref()) {
            Err(e) => Err(e),
            Ok(_) => match st.pty.terminal_process_snapshot(block_id.as_str()) {
                Err(e) => Err(RpcError::new(ErrorCode::NotFound, e.to_string())),
                Ok((status, pid_opt, _)) => {
                    let shell_pid = (status == BlockStatus::Running).then_some(pid_opt).flatten();
                    let all_ports = tokio::task::spawn_blocking(crate::sysinfo::list_listening_ports)
                        .await
                        .unwrap_or_default();
                    let now_str = rfc3339_now();
                    let mut ports_out = Vec::new();
                    let mut proc_map: BTreeMap<u32, String> = BTreeMap::new();
                    for p in all_ports {
                        let in_tree = match (shell_pid, p.pid) {
                            (Some(spid), Some(ppid)) => {
                                ppid == spid || kore_pty::osc7577::is_pid_in_tree(ppid, spid)
                            }
                            _ => false,
                        };
                        if in_tree {
                            let pid_val = p.pid.unwrap_or(0);
                            proc_map.insert(pid_val, p.process.clone());
                            ports_out.push(json!({
                                "port": p.port,
                                "address": p.bind,
                                "protocol": "tcp",
                                "first_seen_at": now_str,
                                "pid": pid_val,
                            }));
                        }
                    }
                    let processes: Vec<Value> = proc_map
                        .into_iter()
                        .map(|(pid, name)| json!({ "pid": pid, "user_id": 0, "name": name }))
                        .collect();
                    Ok(json!({
                        "status": "ok",
                        "ports": ports_out,
                        "processes": processes,
                    }))
                }
            },
        },
        "command_history" => match parse_payload::<Empty>(args.as_ref()) {
            Err(e) => Err(e),
            Ok(_) => match st.pty.command_history(block_id.as_str()) {
                Some(snap) => to_json(snap),
                None => Err(RpcError::new(
                    ErrorCode::NotFound,
                    format!("block not found: {block_id}"),
                )),
            },
        },
        "set_theme" => (|| {
            let obj = match args.as_ref() {
                None | Some(Value::Null) => serde_json::Map::new(),
                Some(Value::Object(m)) => m.clone(),
                Some(_) => {
                    return Err(RpcError::new(
                        ErrorCode::BadRequest,
                        "set_theme args must be an object",
                    ));
                }
            };
            let valid_hex = |s: &str| -> bool {
                if s.is_empty() {
                    return true;
                }
                let h = s.strip_prefix('#').unwrap_or(s);
                h.len() == 6 && h.bytes().all(|b| b.is_ascii_hexdigit())
            };
            for field in ["foreground", "background", "cursor"] {
                if let Some(v) = obj.get(field).and_then(Value::as_str) {
                    if !valid_hex(v) {
                        return Err(RpcError::new(
                            ErrorCode::BadRequest,
                            format!("invalid hex color for {field}: {v:?}"),
                        ));
                    }
                }
            }
            if let Some(scheme) = obj.get("scheme").and_then(Value::as_str) {
                if !scheme.is_empty() && !matches!(scheme, "dark" | "light") {
                    return Err(RpcError::new(
                        ErrorCode::BadRequest,
                        format!("invalid theme scheme {scheme:?}; expected dark or light"),
                    ));
                }
            }
            st.runtime.set_block_theme(&block_id, Value::Object(obj));
            Ok(json!({}))
        })(),
        "download_begin" => (|| {
            let Some(obj) = args.as_ref().and_then(Value::as_object) else {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "download_begin requires args object with ref and path",
                ));
            };
            let data_ref = obj
                .get("ref")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| RpcError::new(ErrorCode::BadRequest, "download_begin requires ref"))?;
            let raw_path = obj
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| RpcError::new(ErrorCode::BadRequest, "download_begin requires path"))?;
            let cwd = st
                .pty
                .terminal_pwd(block_id.as_str())
                .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
            let p = std::path::Path::new(raw_path);
            let candidate = if p.is_absolute() {
                p.to_path_buf()
            } else {
                std::path::PathBuf::from(if cwd.is_empty() { "/" } else { &cwd }).join(p)
            };
            let canon = validate_terminal_fs_path(st, auth, &cwd, &candidate, true)?;
            let meta = std::fs::metadata(&canon).map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    RpcError::new(ErrorCode::NotFound, format!("file not found: {raw_path}"))
                } else {
                    RpcError::new(ErrorCode::BadRequest, format!("stat {raw_path}: {e}"))
                }
            })?;
            if !meta.is_file() {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "only regular files can be downloaded",
                ));
            }
            let name = canon
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file")
                .to_string();
            let size = meta.len();
            let mtime_secs = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let modified_at = rfc3339_from_unix(mtime_secs);
            let version = format!("\"{size:x}-{mtime_secs:x}\"");
            if obj.get("if_none_match").and_then(Value::as_str) == Some(version.as_str()) {
                return Ok(json!({
                    "not_modified": true,
                    "path": canon.display().to_string(),
                    "name": name,
                    "size": size,
                    "modified_at": modified_at,
                    "version": version,
                }));
            }
            let (ticket, expires_in_ms) = st.data_tickets.mint(
                DataTicketKind::DownloadFile {
                    session_id: session_id.clone(),
                    block_id: block_id.clone(),
                    data_ref_id: data_ref.to_string(),
                    path: canon.clone(),
                    cwd: cwd.clone(),
                    is_owner: Access::Owner.allows(auth.caller),
                    file_size: size,
                },
                Some(DATA_SUBPROTOCOL_BYTES_V1.to_string()),
            );
            Ok(json!({
                "ticket": ticket,
                "expires_in_ms": expires_in_ms,
                "path": canon.display().to_string(),
                "name": name,
                "size": size,
                "modified_at": modified_at,
                "version": version,
            }))
        })(),
        "upload_begin" => (|| {
            let Some(obj) = args.as_ref().and_then(Value::as_object) else {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "upload_begin requires args object with ref, name, and size",
                ));
            };
            let data_ref = obj
                .get("ref")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| RpcError::new(ErrorCode::BadRequest, "upload_begin requires ref"))?;
            let raw_name = obj
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| RpcError::new(ErrorCode::BadRequest, "upload_begin requires name"))?;
            let size = obj.get("size").and_then(Value::as_u64).unwrap_or(0);
            let batch = obj.get("batch").and_then(Value::as_str).map(ToString::to_string);
            let clean_name = std::path::Path::new(raw_name)
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.chars().filter(|c| !c.is_control()).collect::<String>())
                .filter(|s| !s.is_empty() && s != "." && s != "..")
                .ok_or_else(|| RpcError::new(ErrorCode::BadRequest, "invalid upload filename"))?;
            let cwd = st
                .pty
                .terminal_pwd(block_id.as_str())
                .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
            let dest_dir = if !cwd.is_empty() && std::path::Path::new(&cwd).is_dir() {
                std::path::PathBuf::from(&cwd)
            } else {
                std::env::temp_dir()
            };
            let candidate = dest_dir.join(clean_name);
            let dest_path = validate_terminal_fs_path(st, auth, &cwd, &candidate, false)?;
            let (ticket, expires_in_ms) = st.data_tickets.mint(
                DataTicketKind::UploadFile {
                    session_id: session_id.clone(),
                    block_id: block_id.clone(),
                    data_ref_id: data_ref.to_string(),
                    dest_path,
                    cwd: cwd.clone(),
                    is_owner: Access::Owner.allows(auth.caller),
                    expected_size: size,
                    batch,
                },
                Some(DATA_SUBPROTOCOL_BYTES_V1.to_string()),
            );
            Ok(json!({
                "ticket": ticket,
                "expires_in_ms": expires_in_ms,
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

async fn write_terminal_bytes_deduped(
    st: &DaemonState,
    origin: &RpcOrigin,
    block_id: &BlockId,
    is_exited: bool,
    bytes: Vec<u8>,
    client_seq: Option<u64>,
) -> Result<Value, RpcError> {
    if is_exited || bytes.is_empty() {
        return to_json(TerminalWriteResult { bytes_written: 0 });
    }
    if let RpcOrigin::Ws { dedup_key, .. } = origin {
        let seq = client_seq.unwrap_or(0);
        let bytes_written = st
            .input_queues
            .submit_rpc(st, dedup_key, block_id.as_str(), seq, Bytes::from(bytes))
            .await?;
        return to_json(TerminalWriteResult { bytes_written });
    }
    let len = bytes.len() as u64;
    let pending = st
        .pty
        .enqueue_input(block_id.as_str(), Bytes::from(bytes))
        .await
        .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
    pending
        .wait()
        .await
        .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
    to_json(TerminalWriteResult { bytes_written: len })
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
        "client.action" => return handle_client_action(st, auth, origin, spec, payload).await,
        "client.key" => return handle_client_key(st, auth, origin, spec, payload).await,
        "block.event" => return handle_block_event(st, auth, origin, spec, payload).await,
        "block.method" => return handle_block_method_rpc(st, auth, origin, spec, payload).await,
        _ => {}
    }

    // -----------------------------------------------------------------------
    // B. Synchronous mutating methods (atomic under `ModelStore::mutate_and_commit`)
    // -----------------------------------------------------------------------
    match name {
        "session.destroy" => {
            // Universal Invariant I3: blast-radius guard is ON by default (opt-out only via
            // KORE_PROTECT_DEFAULT_SESSION=0). Destroying `default` with live blocks, or
            // permanently destroying a multi-block / active-agent session, requires a valid
            // single-use 2FA `X-Kore-Confirm` token.
            let guard_enabled = std::env::var("KORE_PROTECT_DEFAULT_SESSION")
                .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"))
                .unwrap_or(true);
            let ws_cid = origin.ws_client_id().map(|c| c.0.clone());
            let mut kill_after = Vec::new();
            let res = st.model_store.mutate_and_commit(
                StoreChange::Unrevisioned,
                |store| {
                    let req: SessionDestroyRequest = parse_payload(payload)?;
                    check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                    let target_label = store
                        .sessions
                        .iter()
                        .find(|s| s.session_id == req.session_id)
                        .map(|s| s.label.clone())
                        .unwrap_or_default();
                    let sess_blocks: Vec<&BlockEntity> = store
                        .blocks
                        .iter()
                        .filter(|b| b.session_id == req.session_id)
                        .collect();
                    let block_count = sess_blocks.len();
                    let mut active_agents = Vec::new();
                    let mut affected_blocks = Vec::new();
                    for b in &sess_blocks {
                        if affected_blocks.len() < 16 {
                            affected_blocks.push(format!("{} ({})", b.label, b.block_id.0));
                        }
                        if let Some(pty_blk) = st.pty.get_block(b.block_id.as_str()) {
                            if let Some(ag) = pty_blk.agent.as_ref() {
                                if !ag.provider.is_empty() && ag.provider != "shell" {
                                    active_agents.push(format!(
                                        "{}:{}",
                                        ag.provider,
                                        if !ag.title.is_empty() {
                                            ag.title.as_str()
                                        } else {
                                            b.label.as_str()
                                        }
                                    ));
                                }
                            }
                        }
                    }
                    let allow_undo = req.undoable.unwrap_or(false)
                        && is_ws_attached_to_session(st, origin, &req.session_id);
                    tracing::warn!(
                        session_id = %req.session_id.0,
                        label = %target_label,
                        block_count,
                        active_agent_count = active_agents.len(),
                        undoable = ?req.undoable,
                        allow_undo,
                        ws_client_id = ?ws_cid,
                        principal = ?auth.principal,
                        guard_enabled,
                        "audit session.destroy dispatch"
                    );
                    let needs_confirm = guard_enabled
                        && ((target_label == "default" && block_count > 0)
                            || block_count > 1
                            || !active_agents.is_empty());
                    if needs_confirm {
                        let confirmed = origin.confirm_token().is_some_and(|tok| {
                            st.runtime.consume_confirmation(
                                tok,
                                &auth.identity,
                                "session.destroy",
                                req.session_id.as_str(),
                            )
                        });
                        if !confirmed {
                            let summary = format!(
                                "Destroying session {target_label:?} ({}) will terminate {block_count} block(s){}",
                                req.session_id.0,
                                if active_agents.is_empty() {
                                    String::new()
                                } else {
                                    format!(" including {} active agent(s)", active_agents.len())
                                }
                            );
                            let challenge = st.runtime.issue_confirmation(
                                &auth.identity,
                                "session.destroy",
                                req.session_id.as_str(),
                                target_label.clone(),
                                block_count,
                                active_agents,
                                affected_blocks,
                                summary.clone(),
                            );
                            tracing::warn!(
                                session_id = %req.session_id.0,
                                block_count,
                                token = %challenge.token,
                                ws_client_id = ?ws_cid,
                                principal = ?auth.principal,
                                "BLOCKED session.destroy pending 2FA confirmation"
                            );
                            return Err(RpcError::confirmation_required(
                                format!("confirmation required: {summary}"),
                                challenge,
                            ));
                        }
                    }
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
            let guard_enabled = std::env::var("KORE_PROTECT_DEFAULT_SESSION")
                .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"))
                .unwrap_or(true);
            let mut kill_after = Vec::new();
            let res = st.model_store.mutate_and_commit(
                StoreChange::SyncRevision,
                |store| {
                    let req: CloseWindowRequest = parse_payload(payload)?;
                    check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                    let allow_undo = req.undoable.unwrap_or(false)
                        && is_ws_attached_to_session(st, origin, &req.session_id);
                    if guard_enabled {
                        if let Some(sess) = store.sessions.iter().find(|s| s.session_id == req.session_id) {
                            let target_wid = req.window_id.as_ref().or(sess.active_window_id.as_ref());
                            if let Some(win) = target_wid
                                .and_then(|wid| sess.windows.iter().find(|w| &w.window_id == wid))
                            {
                                let bids = win.block_ids();
                                let mut active_agents = Vec::new();
                                let mut affected_blocks = Vec::new();
                                for bid in &bids {
                                    if let Some(b) = store.block(bid) {
                                        if affected_blocks.len() < 16 {
                                            affected_blocks.push(format!("{} ({})", b.label, b.block_id.0));
                                        }
                                        if let Some(pty_blk) = st.pty.get_block(b.block_id.as_str()) {
                                            if let Some(ag) = pty_blk.agent.as_ref() {
                                                if !ag.provider.is_empty() && ag.provider != "shell" {
                                                    active_agents.push(format!("{}:{}", ag.provider, b.label));
                                                }
                                            }
                                        }
                                    }
                                }
                                // Do not let WS `undoable: true` bypass 2FA for multi-block or active-agent windows.
                                if bids.len() > 1 || !active_agents.is_empty() {
                                    let confirmed = origin.confirm_token().is_some_and(|tok| {
                                        st.runtime.consume_confirmation(
                                            tok,
                                            &auth.identity,
                                            "session.close_window",
                                            win.window_id.as_str(),
                                        )
                                    });
                                    if !confirmed {
                                        let summary = format!(
                                            "Closing window {:?} ({}) will terminate {} block(s){}",
                                            win.label,
                                            win.window_id.0,
                                            bids.len(),
                                            if active_agents.is_empty() {
                                                String::new()
                                            } else {
                                                format!(" including {} active agent(s)", active_agents.len())
                                            }
                                        );
                                        let challenge = st.runtime.issue_confirmation(
                                            &auth.identity,
                                            "session.close_window",
                                            win.window_id.as_str(),
                                            win.label.clone(),
                                            bids.len(),
                                            active_agents,
                                            affected_blocks,
                                            summary.clone(),
                                        );
                                        return Err(RpcError::confirmation_required(
                                            format!("confirmation required: {summary}"),
                                            challenge,
                                        ));
                                    }
                                }
                            }
                        }
                    }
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

        "session.set_block_config" => {
            let is_detached_hint = st.model_store.read_locked(|store| {
                payload
                    .and_then(|v| serde_json::from_value::<SetBlockConfigRequest>(v.clone()).ok())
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
                StoreChange::SyncRevision
            };
            return st
                .model_store
                .mutate_and_commit(
                    change,
                    |store| {
                        let req: SetBlockConfigRequest = parse_payload(payload)?;
                        check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                        let (op, _) = op_set_block_config(store, &req)?;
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
            let guard_enabled = !matches!(
                std::env::var("KORE_PROTECT_DEFAULT_SESSION")
                    .ok()
                    .as_deref()
                    .map(str::trim),
                Some("0" | "false" | "FALSE" | "no" | "NO")
            );
            let res = st.model_store.mutate_and_commit(
                StoreChange::SyncRevision,
                |store| {
                    let req: LayerRequest = parse_payload(payload)?;
                    check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                    if guard_enabled {
                        if let Some(sess) = store
                            .sessions
                            .iter()
                            .find(|s| s.session_id == req.session_id)
                        {
                            if let Some(layer) = sess
                                .windows
                                .iter()
                                .flat_map(|w| w.layers.iter())
                                .find(|l| l.layer_id == req.layer_id && l.kind != kore_proto::object_model::LayerKind::Tiled)
                            {
                                let bids = layer
                                    .root
                                    .as_ref()
                                    .map(|r| r.block_ids())
                                    .unwrap_or_default();
                                let mut active_agents = Vec::new();
                                let mut affected_blocks = Vec::new();
                                for bid in &bids {
                                    if let Some(b) = store.block(bid) {
                                        if affected_blocks.len() < 16 {
                                            affected_blocks.push(format!("{} ({})", b.label, b.block_id.0));
                                        }
                                        if let Some(pty_blk) = st.pty.get_block(b.block_id.as_str()) {
                                            if let Some(ag) = pty_blk.agent.as_ref() {
                                                if !ag.provider.is_empty() && ag.provider != "shell" {
                                                    active_agents.push(format!("{}:{}", ag.provider, b.label));
                                                }
                                            }
                                        }
                                    }
                                }
                                if bids.len() > 1 || !active_agents.is_empty() {
                                    let confirmed = origin.confirm_token().is_some_and(|tok| {
                                        st.runtime.consume_confirmation(
                                            tok,
                                            &auth.identity,
                                            "session.close_layer",
                                            layer.layer_id.as_str(),
                                        )
                                    });
                                    if !confirmed {
                                        let summary = format!(
                                            "Closing floating layer {} will terminate {} block(s){}",
                                            layer.layer_id.0,
                                            bids.len(),
                                            if active_agents.is_empty() {
                                                String::new()
                                            } else {
                                                format!(" including {} active agent(s)", active_agents.len())
                                            }
                                        );
                                        let challenge = st.runtime.issue_confirmation(
                                            &auth.identity,
                                            "session.close_layer",
                                            layer.layer_id.as_str(),
                                            layer.layer_id.0.clone(),
                                            bids.len(),
                                            active_agents,
                                            affected_blocks,
                                            summary.clone(),
                                        );
                                        return Err(RpcError::confirmation_required(
                                            format!("confirmation required: {summary}"),
                                            challenge,
                                        ));
                                    }
                                }
                            }
                        }
                    }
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
            let guard_enabled = std::env::var("KORE_PROTECT_DEFAULT_SESSION")
                .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"))
                .unwrap_or(true);
            let mut kill_after = Vec::new();
            let res = st.model_store.mutate_and_commit(
                StoreChange::SyncRevision,
                |store| {
                    let req: BlockCloseRequest = parse_payload(payload)?;
                    check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                    let allow_undo = req.undoable.unwrap_or(false)
                        && is_ws_attached_to_session(st, origin, &req.session_id);
                    // Do not let WS `undoable: true` bypass 2FA when targeting an active agent.
                    if guard_enabled {
                        let resolved_bid = req.block_id.clone().or_else(|| {
                            let wid = req.window_id.as_ref()?;
                            store
                                .sessions
                                .iter()
                                .find(|s| s.session_id == req.session_id)?
                                .windows
                                .iter()
                                .find(|w| &w.window_id == wid)?
                                .focused_block_id
                                .clone()
                        });
                        if let Some(ref bid) = resolved_bid {
                            if let Some(pty_blk) = st.pty.get_block(bid.as_str()) {
                                if !pty_blk.ephemeral {
                                    if let Some(ag) = pty_blk.agent.as_ref() {
                                        if !ag.provider.is_empty() && ag.provider != "shell" {
                                            let confirmed = origin.confirm_token().is_some_and(|tok| {
                                                st.runtime.consume_confirmation(
                                                    tok,
                                                    &auth.identity,
                                                    "block.close",
                                                    bid.as_str(),
                                                )
                                            });
                                            if !confirmed {
                                                let lbl = store
                                                    .block(bid)
                                                    .map(|b| b.label.clone())
                                                    .unwrap_or_else(|| bid.0.clone());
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
                                                    "Closing block {lbl:?} ({}) will terminate active agent {agent_desc}",
                                                    bid.0
                                                );
                                                let challenge = st.runtime.issue_confirmation(
                                                    &auth.identity,
                                                    "block.close",
                                                    bid.as_str(),
                                                    lbl.clone(),
                                                    1,
                                                    vec![agent_desc],
                                                    vec![format!("{lbl} ({})", bid.0)],
                                                    summary.clone(),
                                                );
                                                return Err(RpcError::confirmation_required(
                                                    format!("confirmation required: {summary}"),
                                                    challenge,
                                                ));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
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

async fn handle_new_window(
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

async fn handle_new_split(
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

async fn handle_new_layer(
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

async fn handle_new_block(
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

async fn handle_client_action(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    _spec: &'static MethodSpec,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let parse_res = (|| -> Result<
        (
            Option<String>,
            Option<String>,
            Option<Value>,
            Option<SessionId>,
            Option<BlockId>,
        ),
        RpcError,
    > {
        let Some(obj) = payload.and_then(Value::as_object) else {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                "client.action requires JSON object payload",
            ));
        };
        if obj.get("origin").and_then(Value::as_str) == Some("script") {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                "origin 'script' is not allowed on client.action",
            ));
        }
        let action = obj
            .get("action")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let inline_code = obj
            .get("code")
            .or_else(|| obj.get("script"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if action.is_none() && inline_code.is_none() {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                "client.action requires action or code/script",
            ));
        }
        let args = match obj.get("args") {
            None | Some(Value::Null) => None,
            Some(v @ Value::Object(_)) => Some(v.clone()),
            Some(_) => {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "client.action args must be a JSON object",
                ));
            }
        };
        let session_id = obj
            .get("session_id")
            .and_then(Value::as_str)
            .map(SessionId::new);
        let block_id = obj
            .get("block_id")
            .and_then(Value::as_str)
            .map(BlockId::new);
        if block_id.is_some() && session_id.is_none() {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                "block_id requires session_id",
            ));
        }
        Ok((action, inline_code, args, session_id, block_id))
    })();

    let (action_opt, inline_code_opt, args, session_id, block_id) = match parse_res {
        Ok(v) => v,
        Err(e) => {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };

    // 0. Inline script / `-e CODE` evaluation: supports `rex.call("method", {...})` /
    //    `kore.call("method", {...})`, `rex.do("action", {...})`, or literal return values.
    if let Some(code) = inline_code_opt {
        let eval_res = eval_client_script(
            st,
            auth,
            &code,
            action_opt.as_deref(),
            args.as_ref(),
            session_id.as_ref(),
            block_id.as_ref(),
        )
        .await;
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, eval_res.clone()));
        return eval_res;
    }

    let action = action_opt.unwrap_or_default();

    // 1. Dotted `<creator>.<method>` block action/method.
    if let Some((creator, short)) = action.rsplit_once('.') {
        if is_terminal_creator(creator) {
            if let Some(&method_name) = TERMINAL_METHODS.iter().find(|&&m| m == short) {
                let target_res: Result<(SessionId, BlockId), RpcError> =
                    st.model_store.read_locked(|store| {
                    let sid = session_id.clone().ok_or_else(|| {
                        RpcError::new(
                            ErrorCode::BadRequest,
                            "block action requires session_id",
                        )
                    })?;
                    check_session_and_attach(st, store, origin, "client.action", Attach::Any, Some(&sid))?;
                    let bid = if let Some(b) = block_id.clone() {
                        b
                    } else {
                        let sess = store
                            .sessions
                            .iter()
                            .find(|s| s.session_id == sid)
                            .ok_or_else(|| RpcError::new(ErrorCode::SessionNotFound, format!("no session {sid}")))?;
                        let aid = sess.active_window_id.as_ref().ok_or_else(|| {
                            RpcError::new(ErrorCode::Conflict, "session has no focused block")
                        })?;
                        let win = sess.windows.iter().find(|w| &w.window_id == aid).ok_or_else(|| {
                            RpcError::new(ErrorCode::Conflict, "session has no focused block")
                        })?;
                        win.focused_block_id.clone().ok_or_else(|| {
                            RpcError::new(ErrorCode::Conflict, "session has no focused block")
                        })?
                    };
                    Ok((sid, bid))
                });
                let (sid, bid) = match target_res {
                    Ok(v) => v,
                    Err(e) => {
                        st.model_store
                            .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
                        return Err(e);
                    }
                };
                // Execute via `RpcOrigin::Rest` internally so we wrap the response cleanly.
                let inner_res = handle_terminal_method(
                    st,
                    auth,
                    &RpcOrigin::Rest,
                    &action,
                    method_name,
                    sid,
                    bid,
                    args,
                    None,
                )
                .await;
                let wrapped = inner_res.map(|result| {
                    json!({
                        "result": result,
                        "client_actions": [],
                    })
                });
                st.model_store
                    .read_locked(|_| origin.send_ws_response(st, wrapped.clone()));
                return wrapped;
            }
        }
    }

    // 2. Configured action from `kore.toml`.
    if let Some(cfg_act) = st.keymap.get_configured_action(&action) {
        if let Some(ref delegate) = cfg_act.delegate {
            let mut next_payload = json!({
                "action": delegate,
                "args": args.or(cfg_act.args),
            });
            if let Some(sid) = session_id {
                next_payload["session_id"] = json!(sid);
            }
            if let Some(bid) = block_id {
                next_payload["block_id"] = json!(bid);
            }
            let inner = Box::pin(handle_client_action(
                st,
                auth,
                &RpcOrigin::Rest,
                _spec,
                Some(&next_payload),
            ))
            .await;
            let outcome = inner.map(|mut v| {
                if let Some(arr) = v.get_mut("client_actions").and_then(Value::as_array_mut) {
                    arr.extend(cfg_act.client_actions.clone());
                }
                v
            });
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, outcome.clone()));
            return outcome;
        }
        let resp = Ok(json!({
            "client_actions": cfg_act.client_actions,
        }));
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, resp.clone()));
        return resp;
    }

    let err = RpcError::new(ErrorCode::NotFound, format!("unknown action {action:?}"));
    st.model_store
        .read_locked(|_| origin.send_ws_response(st, Err(err.clone())));
    Err(err)
}

fn parse_lua_call_expr(expr: &str) -> Option<(String, Option<Value>)> {
    let trimmed = expr.trim().trim_start_matches("return").trim().trim_end_matches(';').trim();
    let rest = trimmed
        .strip_prefix("rex.call(")
        .or_else(|| trimmed.strip_prefix("kore.call("))?;
    let inner = rest.strip_suffix(')')?.trim();
    let (quote_ch, after_q) = if let Some(r) = inner.strip_prefix('"') {
        ('"', r)
    } else if let Some(r) = inner.strip_prefix('\'') {
        ('\'', r)
    } else {
        return None;
    };
    let end_q = after_q.find(quote_ch)?;
    let method = after_q[..end_q].trim().to_string();
    let tail = after_q[end_q + 1..].trim();
    let arg_val = if let Some(after_comma) = tail.strip_prefix(',') {
        let raw_arg = after_comma.trim();
        if raw_arg.is_empty() || raw_arg == "nil" {
            None
        } else if let Ok(v) = serde_json::from_str::<Value>(raw_arg) {
            Some(v)
        } else if raw_arg.starts_with('{') && raw_arg.ends_with('}') {
            // Best-effort Lua table `{ key = "val", n = 2 }` -> JSON object
            let mut map = serde_json::Map::new();
            let body = raw_arg[1..raw_arg.len() - 1].trim();
            for pair in body.split(',') {
                let pair = pair.trim();
                if pair.is_empty() {
                    continue;
                }
                if let Some((k, v)) = pair.split_once('=') {
                    let kk = k.trim().trim_matches('"').trim_matches('\'').to_string();
                    let vv_raw = v.trim();
                    let vv = if (vv_raw.starts_with('"') && vv_raw.ends_with('"'))
                        || (vv_raw.starts_with('\'') && vv_raw.ends_with('\''))
                    {
                        Value::String(vv_raw[1..vv_raw.len() - 1].to_string())
                    } else if let Ok(parsed) = serde_json::from_str::<Value>(vv_raw) {
                        parsed
                    } else {
                        Value::String(vv_raw.to_string())
                    };
                    map.insert(kk, vv);
                }
            }
            Some(Value::Object(map))
        } else {
            None
        }
    } else {
        None
    };
    Some((method, arg_val))
}

async fn eval_client_script(
    st: &DaemonState,
    auth: &AuthContext,
    code: &str,
    _named_action: Option<&str>,
    args: Option<&Value>,
    session_id: Option<&SessionId>,
    block_id: Option<&BlockId>,
) -> Result<Value, RpcError> {
    let mut last_result = Value::Null;
    let mut executed = false;

    for raw_line in code.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with("--") || trimmed.starts_with('#') {
            continue;
        }
        if let Some((method, mut payload)) = parse_lua_call_expr(trimmed) {
            if let Some(sid) = session_id {
                let obj = payload.get_or_insert_with(|| json!({}));
                if let Some(m) = obj.as_object_mut() {
                    m.entry("session_id".to_string()).or_insert_with(|| json!(sid));
                    if let Some(bid) = block_id {
                        m.entry("block_id".to_string()).or_insert_with(|| json!(bid));
                    }
                }
            }
            let res = Box::pin(dispatch_rpc(
                st,
                auth,
                &RpcOrigin::Rest,
                &method,
                payload.as_ref(),
            ))
            .await?;
            last_result = res;
            executed = true;
            continue;
        }
        if let Some(ret) = trimmed.strip_prefix("return") {
            let expr = ret.trim().trim_end_matches(';').trim();
            if expr == "rex.args" || expr == "kore.args" {
                last_result = args.cloned().unwrap_or_else(|| json!({}));
                executed = true;
                continue;
            }
            if (expr.starts_with('"') && expr.ends_with('"') && expr.len() >= 2)
                || (expr.starts_with('\'') && expr.ends_with('\'') && expr.len() >= 2)
            {
                last_result = Value::String(expr[1..expr.len() - 1].to_string());
                executed = true;
                continue;
            }
            if let Ok(val) = serde_json::from_str::<Value>(expr) {
                last_result = val;
                executed = true;
                continue;
            }
        }
    }

    if !executed {
        if let Ok(val) = serde_json::from_str::<Value>(code.trim()) {
            last_result = val;
        } else {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                "unsupported script expression; use rex.call(\"method\", {...}) / kore.call(...) or return <value>",
            ));
        }
    }

    Ok(json!({
        "result": last_result,
        "client_actions": [],
    }))
}

async fn handle_client_key(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    spec: &'static MethodSpec,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let parsed = (|| -> Result<(SessionId, Option<BlockId>, serde_json::Map<String, Value>, Vec<String>), RpcError> {
        let Some(obj) = payload.and_then(Value::as_object) else {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                "client.key requires JSON object payload",
            ));
        };
        let sid_str = obj
            .get("session_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| RpcError::new(ErrorCode::BadRequest, "client.key requires session_id"))?;
        let sid = SessionId::new(sid_str);
        let bid = obj.get("block_id").and_then(Value::as_str).map(BlockId::new);
        let key_obj = obj
            .get("key")
            .and_then(Value::as_object)
            .ok_or_else(|| RpcError::new(ErrorCode::BadRequest, "client.key requires key object"))?
            .clone();
        let mut prefix = Vec::new();
        if let Some(arr) = obj.get("prefix").and_then(Value::as_array) {
            for item in arr {
                let s = item
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| RpcError::new(ErrorCode::BadRequest, "invalid key in prefix"))?;
                prefix.push(s.to_string());
            }
        }
        Ok((sid, bid, key_obj, prefix))
    })();

    let (session_id, opt_block_id, key_obj, prefix) = match parsed {
        Ok(v) => v,
        Err(e) => {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };

    let target_check = st.model_store.read_locked(|store| {
        check_session_and_attach(st, store, origin, spec.name, spec.attach, Some(&session_id))?;
        let target_blk: Option<(BlockEntity, bool)> = if let Some(ref bid) = opt_block_id {
            let Some(b) = store.block(bid).filter(|b| b.session_id == session_id) else {
                return Err(RpcError::new(
                    ErrorCode::NotFound,
                    format!("no block {bid} in session {session_id}"),
                ));
            };
            Some((b.clone(), store.is_local(b)))
        } else {
            let focused_id = store
                .sessions
                .iter()
                .find(|s| s.session_id == session_id)
                .and_then(|s| {
                    let aid = s.active_window_id.as_ref()?;
                    let w = s.windows.iter().find(|w| &w.window_id == aid)?;
                    w.focused_block_id.clone()
                });
            focused_id
                .and_then(|bid| store.block(&bid))
                .map(|b| (b.clone(), store.is_local(b)))
        };
        Ok(target_blk)
    });

    let target_blk = match target_check {
        Ok(v) => v,
        Err(e) => {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };

    // Check script / `kore.toml` bindings first on press/repeat.
    let key_action = key_obj
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("press");
    if matches!(key_action, "press" | "repeat") {
        let mut chord = String::new();
        let mods = key_obj.get("mods").and_then(Value::as_str).unwrap_or("");
        if !mods.is_empty() {
            chord.push_str(mods);
            chord.push('+');
        }
        let kname = key_obj
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or("");
        let short_key = kname
            .strip_prefix("key_")
            .or_else(|| kname.strip_prefix("digit_"))
            .unwrap_or(kname);
        chord.push_str(short_key);
        let mut seq = prefix;
        seq.push(chord);
        if let Some(binding) = st.keymap.find_key_binding(origin.ws_client_id(), &seq) {
            let mut act_payload = json!({
                "action": binding.action,
                "origin": "key",
                "session_id": session_id,
            });
            if let Some(ref a) = binding.args {
                act_payload["args"] = a.clone();
            }
            if let Some((ref blk, _)) = target_blk {
                act_payload["block_id"] = json!(blk.block_id);
            }
            let _ = handle_client_action(st, auth, &RpcOrigin::Rest, spec, Some(&act_payload)).await;
            let ok = Ok(json!({ "handled": true }));
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, ok.clone()));
            return ok;
        }
    }

    // Forward key to the target block if any.
    if let Some((blk, is_local)) = target_blk {
        if key_action != "release" {
            if !is_local {
                if let Some(route) = resolve_remote_route_for_block(st, &blk) {
                    let _ = forward_rpc_to_peer(
                        st,
                        &route.peer_base_url,
                        &route.peer_token,
                        "block.event",
                        &json!({
                            "session_id": route.peer_session_id,
                            "block_id": route.peer_block_id,
                            "event": { "type": "key", "payload": Value::Object(key_obj) },
                        }),
                    )
                    .await;
                }
            } else if blk.last_exit.is_none() {
                let vt_modes = st.pty.terminal_modes(blk.block_id.as_str()).unwrap_or(0);
                if let Ok(bytes) = encode_key_with_mods(&key_obj, vt_modes) {
                    if !bytes.is_empty() {
                        let _ = st.pty.write_input(blk.block_id.as_str(), Bytes::from(bytes));
                    }
                }
            }
        }
    }

    let ok = Ok(json!({ "handled": false }));
    st.model_store
        .read_locked(|_| origin.send_ws_response(st, ok.clone()));
    ok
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
        if !is_terminal_block(&blk.creator_name, &blk.flavor) {
            if req.event.kind == "focus" {
                return Ok((req, blk.clone(), true, Vec::new()));
            }
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                format!(
                    "block {} (flavor {:?}) is not a terminal block",
                    req.block_id, blk.flavor
                ),
            ));
        }
        let is_local = store.is_local(blk);
        let vt_modes = if is_local {
            st.pty.terminal_modes(req.block_id.as_str()).unwrap_or(0)
        } else {
            0
        };
        let bytes = encode_block_input_event(&req.event, vt_modes)?;
        Ok((req, blk.clone(), is_local, bytes))
    });

    let (req, blk_entity, is_local, bytes) = match pre {
        Ok(v) => v,
        Err(e) => {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };
    if !is_terminal_block(&blk_entity.creator_name, &blk_entity.flavor) {
        let ok = Ok(json!({}));
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, ok.clone()));
        return ok;
    }
    let is_exited = blk_entity.last_exit.is_some();

    if !is_local {
        let outcome = if let Some(route) = resolve_remote_route_for_block(st, &blk_entity) {
            let mut fwd = json!({
                "session_id": route.peer_session_id,
                "block_id": route.peer_block_id,
                "event": req.event,
            });
            if let Some(cs) = req.client_seq {
                fwd["client_seq"] = json!(cs);
            }
            forward_rpc_to_peer(st, &route.peer_base_url, &route.peer_token, "block.event", &fwd).await
        } else {
            Err(RpcError::new(
                ErrorCode::HostUnreachable,
                "remote block host unreachable",
            ))
        };
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, outcome.clone()));
        return outcome;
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
            to_json(build_server_status(st, store, foreign_count, auth.caller == CallerKind::Share))
        }
        "server.version" => {
            let _: Empty = parse_payload(payload)?;
            to_json(ServerVersion {
                rex_version: APP_VERSION.to_string(),
                platform: platform_string(),
                dirty: BUILD_DIRTY,
                commit: (!BUILD_COMMIT.is_empty() && BUILD_COMMIT != "unknown")
                    .then(|| BUILD_COMMIT.to_string()),
                built_at: (!BUILD_TIME.is_empty() && BUILD_TIME != "unknown")
                    .then(|| BUILD_TIME.to_string()),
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
            let (mut diagnostics, km_hash, _km_changed) = st.keymap.reload_from_disk();
            let (host_diags, hosts_hash, hosts_changed) = st.hosts_store.reload_from_disk();
            diagnostics.extend(host_diags);
            let effective_hash = if !km_hash.is_empty() {
                km_hash
            } else {
                hosts_hash.clone()
            };
            let mut events = vec![Event::KeymapChanged(KeymapChangedPayload {
                generation: gen,
                hash: effective_hash,
            })];
            if hosts_changed {
                events.push(Event::HostsChanged(HostsChangedPayload { hash: hosts_hash }));
            }
            st.event_bus.publish_batch(events);
            to_json(ConfigReloadResponse {
                generation: gen,
                diagnostics,
            })
        }
        "server.pairing.open" => {
            let name_override = match payload {
                None | Some(Value::Null) => None,
                Some(Value::Object(m)) => m
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string),
                Some(_) => {
                    return Err(RpcError::new(
                        ErrorCode::BadRequest,
                        "server.pairing.open expects an object",
                    ));
                }
            };
            let label = name_override.unwrap_or_else(|| st.label.clone());
            let mut addrs = default_daemon_addrs(st);
            if addrs.is_empty() {
                let sock = st
                    .model_store
                    .path()
                    .parent()
                    .map(|p| format!("unix://{}", p.join("daemon.sock").display()))
                    .unwrap_or_else(|| "unix://daemon.sock".into());
                addrs.push(sock);
            }
            let transport = Some(if st.tls_enabled {
                kore_proto::endpoint::TransportKind::Https
            } else {
                kore_proto::endpoint::TransportKind::Http
            });
            let (pairing, link) = st.pairing.rpc_open(
                &st.host_id,
                &label,
                addrs,
                st.tls_fingerprint.clone(),
                transport,
            );
            Ok(json!({ "pairing": pairing, "link": link }))
        }
        "server.pairing.confirm" => {
            let device_id = payload
                .and_then(|v| v.get("device_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    RpcError::new(
                        ErrorCode::BadRequest,
                        "server.pairing.confirm requires device_id",
                    )
                })?;
            match st.pairing.rpc_confirm(device_id) {
                Ok((pairing, _token)) => Ok(json!({ "pairing": pairing })),
                Err(_) => Err(RpcError::new(
                    ErrorCode::NotFound,
                    format!("no pending pairing request for {device_id:?}"),
                )),
            }
        }
        "server.pairing.reject" => {
            let device_id = payload
                .and_then(|v| v.get("device_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    RpcError::new(
                        ErrorCode::BadRequest,
                        "server.pairing.reject requires device_id",
                    )
                })?;
            match st.pairing.rpc_reject(device_id) {
                Ok(pairing) => Ok(json!({ "pairing": pairing })),
                Err(_) => Err(RpcError::new(
                    ErrorCode::NotFound,
                    format!("no pending pairing request for {device_id:?}"),
                )),
            }
        }
        "server.pairing.close" => {
            let _: Empty = parse_payload(payload)?;
            let pairing = st.pairing.rpc_close();
            Ok(json!({ "pairing": pairing }))
        }
        "server.pairing.remove" => {
            let device_id = payload
                .and_then(|v| v.get("device_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    RpcError::new(
                        ErrorCode::BadRequest,
                        "server.pairing.remove requires device_id",
                    )
                })?;
            match st.pairing.rpc_remove(device_id) {
                Ok(pairing) => Ok(json!({ "pairing": pairing })),
                Err(_) => Err(RpcError::new(
                    ErrorCode::NotFound,
                    format!("no paired device {device_id:?}"),
                )),
            }
        }
        "server.stop" => {
            let req: ServerStopRequest = parse_payload(payload)?;
            if req.if_idle.unwrap_or(false)
                && (!store.sessions.is_empty() || !store.blocks.is_empty())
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
            let mut resp = st.hosts_store.list()?;
            if !Access::Owner.allows(auth.caller) {
                for h in &mut resp.hosts {
                    h.extra.remove("token");
                }
            }
            to_json(resp)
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
                creators: all_block_creators(st.identity.host_id.clone()),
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
            to_json(build_session_view(st, store, &req.session_id, auth.share_scope.as_ref())?)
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
            let api = if is_terminal_creator(&b.creator_name) {
                Some(terminal_block_api())
            } else if b.creator_name == TUNNEL_CREATOR {
                Some(tunnel_block_creator(st.identity.host_id.clone()).api)
            } else if b.creator_name == FILE_CREATOR {
                Some(file_block_creator(st.identity.host_id.clone()).api)
            } else if b.creator_name == BROWSER_CREATOR {
                Some(browser_block_creator(st.identity.host_id.clone()).api)
            } else {
                None
            };
            let command_history = st
                .pty
                .command_history(b.block_id.as_str())
                .filter(|h| {
                    h.last_prompt_at.is_some()
                        || h.last_command.is_some()
                        || h.running_command.is_some()
                        || !h.history.is_empty()
                })
                .and_then(|h| serde_json::to_value(h).ok());
            to_json(DescribeBlockResponse {
                block: block_entity_to_listing(st, store, b),
                api,
                command_history,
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
            let view = build_session_view(st, store, &req.session_id, auth.share_scope.as_ref())?;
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
                            let view = build_session_view(st, store, sid, auth.share_scope.as_ref())?;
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
                        let view = build_session_view(st, store, &summary.session_id, auth.share_scope.as_ref())?;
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

            // Mint requested one-time data tickets for matching blocks in attached sessions.
            let mut data_tickets = Vec::new();
            if !req.data_tickets.is_empty() {
                let mut attached_sids: Vec<SessionId> = Vec::new();
                if let Some(ref sel) = selected_session {
                    attached_sids.push(sel.session.session_id.clone());
                }
                if let Some(ref list) = attached_sessions {
                    for a in list {
                        if !attached_sids.contains(&a.session.session_id) {
                            attached_sids.push(a.session.session_id.clone());
                        }
                    }
                }
                for dt_req in &req.data_tickets {
                    let req_creator = canonical_terminal_name(&dt_req.creator_name);
                    for blk in store.blocks.iter().filter(|b| {
                        attached_sids.contains(&b.session_id)
                            && is_terminal_block(&b.creator_name, &b.flavor)
                            && (b.creator_name == req_creator.as_ref()
                                || b.creator_name == dt_req.creator_name)
                            && auth
                                .share_scope
                                .as_ref()
                                .is_none_or(|sh| sh.block_id == b.block_id)
                    }) {
                        let subproto = dt_req
                            .subprotocol
                            .clone()
                            .or_else(|| Some(DATA_SUBPROTOCOL_BYTES_V1.to_string()));
                        let (ticket, expires_in_ms) = st.data_tickets.mint(
                            DataTicketKind::BlockBytes {
                                session_id: blk.session_id.clone(),
                                block_id: blk.block_id.clone(),
                                data_ref_id: dt_req.data_ref_id.clone(),
                                access: auth.data_access(),
                            },
                            subproto.clone(),
                        );
                        data_tickets.push(DataTicket {
                            session_id: blk.session_id.clone(),
                            block_id: blk.block_id.clone(),
                            data_ref_id: dt_req.data_ref_id.clone(),
                            ticket,
                            expires_in_ms,
                            subprotocol: subproto,
                        });
                    }
                }
            }

            to_json(BootstrapResponse {
                client_id: client_id.clone(),
                server_status: build_server_status(st, store, foreign_count, auth.caller == CallerKind::Share),
                attach_all: SessionListResponse {
                    sessions: visible_sessions,
                },
                selected_session,
                attached_sessions,
                data_tickets,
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
                for bid in &sess_blocks {
                    st.event_bus.remove_owned_block(client_id, bid);
                }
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
            for b in &blocks {
                if b.owner.as_ref() == Some(client_id) {
                    st.event_bus.record_owned_block(client_id, b.block_id.clone());
                }
            }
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
            for bid in &target_ids {
                st.event_bus.remove_owned_block(client_id, bid);
            }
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
                actions: st.keymap.get_client_actions(&req.client_id),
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
        "client.keymap" => {
            let obj = match payload {
                None | Some(Value::Null) => serde_json::Map::new(),
                Some(Value::Object(m)) => m.clone(),
                Some(_) => {
                    return Err(RpcError::new(
                        ErrorCode::BadRequest,
                        "client.keymap requires JSON object payload",
                    ));
                }
            };
            let declared_actions: Option<Vec<ClientActionInfo>> = match obj.get("actions") {
                None | Some(Value::Null) => None,
                Some(v) => Some(serde_json::from_value(v.clone()).map_err(|e| {
                    RpcError::new(ErrorCode::BadRequest, format!("invalid actions: {e}"))
                })?),
            };
            let server_actions_mode = obj
                .get("server_actions")
                .and_then(Value::as_str)
                .unwrap_or("all");
            let defaults: Vec<KeyLayer> = match obj.get("defaults") {
                None | Some(Value::Null) => Vec::new(),
                Some(v) => serde_json::from_value(v.clone()).map_err(|e| {
                    RpcError::new(ErrorCode::BadRequest, format!("invalid defaults: {e}"))
                })?,
            };
            let overrides: Vec<KeyLayer> = match obj.get("overrides") {
                None | Some(Value::Null) => Vec::new(),
                Some(v) => serde_json::from_value(v.clone()).map_err(|e| {
                    RpcError::new(ErrorCode::BadRequest, format!("invalid overrides: {e}"))
                })?,
            };
            Ok(st.keymap.resolve_keymap(
                origin.ws_client_id(),
                declared_actions,
                server_actions_mode,
                defaults,
                overrides,
                server_block_action_infos(),
            ))
        }
        "client.set_script" => {
            let Some(client_id) = origin.ws_client_id() else {
                return Err(RpcError::new(ErrorCode::BadRequest, "ws only"));
            };
            let Some(obj) = payload.and_then(Value::as_object) else {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "client.set_script requires JSON object with scripts",
                ));
            };
            let scripts_val = obj.get("scripts").ok_or_else(|| {
                RpcError::new(
                    ErrorCode::BadRequest,
                    "client.set_script requires scripts field",
                )
            })?;
            let scripts: Vec<(String, String)> = match scripts_val {
                Value::Null => Vec::new(),
                Value::Array(arr) => {
                    let mut list = Vec::with_capacity(arr.len());
                    for item in arr {
                        let name = item
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let source = item
                            .get("source")
                            .or_else(|| item.get("code"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        list.push((name, source));
                    }
                    list
                }
                _ => {
                    return Err(RpcError::new(
                        ErrorCode::BadRequest,
                        "scripts must be an array or null",
                    ));
                }
            };
            let (bindings, diagnostics) = st.keymap.set_client_scripts(client_id, scripts);
            Ok(json!({
                "bindings": bindings,
                "all_keys": false,
                "diagnostics": diagnostics,
            }))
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

        // Data stream ticket minting (`data.connect` -> `/ws/data?ticket=...`)
        "data.connect" => {
            let req: DataConnectRequest = parse_payload(payload)?;
            check_share_scope_fields(auth, Some(&req.session_id), Some(&req.block_id))?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            if req.data_ref_id.trim().is_empty() {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "data_ref_id must not be empty",
                ));
            }
            let Some(blk) = store
                .block(&req.block_id)
                .filter(|b| b.session_id == req.session_id)
            else {
                return Err(RpcError::new(
                    ErrorCode::NotFound,
                    format!("no block {} in session {}", req.block_id, req.session_id),
                ));
            };
            let subproto = req
                .subprotocol
                .or_else(|| Some(DATA_SUBPROTOCOL_BYTES_V1.to_string()));
            let kind = if blk.creator_name == TUNNEL_CREATOR {
                if auth.caller == CallerKind::Share {
                    return Err(RpcError::new(
                        ErrorCode::Refused,
                        "share links may not connect to tunnel data streams",
                    ));
                }
                if blk.flavor == TUNNEL_LISTEN_FLAVOR || req.data_ref_id == "tunnel:accept" {
                    if !st.data_tickets.has_tunnel_listener(blk.block_id.as_str()) {
                        return Err(RpcError::new(
                            ErrorCode::NotFound,
                            format!("tunnel listener for block {} is not active", req.block_id),
                        ));
                    }
                    DataTicketKind::TunnelAccept {
                        session_id: req.session_id,
                        block_id: req.block_id,
                    }
                } else {
                    let opts = blk.options.as_ref();
                    if let Some(unix_path) = opts
                        .and_then(|o| o.get("connect_unix"))
                        .and_then(Value::as_str)
                    {
                        if !Access::Owner.allows(auth.caller) {
                            return Err(RpcError::new(
                                ErrorCode::Refused,
                                "unix socket tunnel dial requires owner access",
                            ));
                        }
                        let resolved = crate::data_stream::expand_server_socket_path(unix_path)
                            .map_err(|e| RpcError::new(ErrorCode::BadRequest, e))?;
                        crate::data_stream::validate_tunnel_unix_path(&st.runtime_dir, &resolved)
                            .map_err(|e| RpcError::new(ErrorCode::Refused, e))?;
                        DataTicketKind::TunnelDialUnix {
                            session_id: req.session_id,
                            block_id: req.block_id,
                            socket_path: resolved,
                        }
                    } else if let (Some(host), Some(port)) = (
                        opts.and_then(|o| o.get("connect_host")).and_then(Value::as_str),
                        opts.and_then(|o| o.get("connect_port")).and_then(Value::as_u64),
                    ) {
                        DataTicketKind::TunnelStream {
                            session_id: req.session_id,
                            block_id: req.block_id,
                            target_host: host.to_string(),
                            target_port: port as u16,
                        }
                    } else if let Some(rest) = req.data_ref_id.strip_prefix("tunnel:dial:unix:") {
                        if !Access::Owner.allows(auth.caller) {
                            return Err(RpcError::new(
                                ErrorCode::Refused,
                                "unix socket tunnel dial requires owner access",
                            ));
                        }
                        let resolved = crate::data_stream::expand_server_socket_path(rest)
                            .map_err(|e| RpcError::new(ErrorCode::BadRequest, e))?;
                        crate::data_stream::validate_tunnel_unix_path(&st.runtime_dir, &resolved)
                            .map_err(|e| RpcError::new(ErrorCode::Refused, e))?;
                        DataTicketKind::TunnelDialUnix {
                            session_id: req.session_id,
                            block_id: req.block_id,
                            socket_path: resolved,
                        }
                    } else if let Some(rest) = req.data_ref_id.strip_prefix("tunnel:dial:tcp:") {
                        let (h, p_str) = rest.rsplit_once(':').ok_or_else(|| {
                            RpcError::new(ErrorCode::BadRequest, "invalid tunnel tcp target")
                        })?;
                        let port: u16 = p_str.parse().map_err(|_| {
                            RpcError::new(ErrorCode::BadRequest, "invalid tunnel tcp port")
                        })?;
                        DataTicketKind::TunnelStream {
                            session_id: req.session_id,
                            block_id: req.block_id,
                            target_host: h.to_string(),
                            target_port: port,
                        }
                    } else {
                        return Err(RpcError::new(
                            ErrorCode::BadRequest,
                            "tunnel dial block missing connect target",
                        ));
                    }
                }
            } else if !is_terminal_block(&blk.creator_name, &blk.flavor) {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    format!(
                        "block {} (flavor {:?}) does not support data streams",
                        req.block_id, blk.flavor
                    ),
                ));
            } else {
                DataTicketKind::BlockBytes {
                    session_id: req.session_id,
                    block_id: req.block_id,
                    data_ref_id: req.data_ref_id,
                    access: auth.data_access(),
                }
            };
            let (ticket, expires_in_ms) = st.data_tickets.mint(kind, subproto);
            to_json(DataConnectResponse {
                ticket,
                expires_in_ms,
            })
        }
        other => Err(RpcError::new(
            ErrorCode::MethodNotFound,
            format!("unhandled method {other:?}"),
        )),
    }
}
