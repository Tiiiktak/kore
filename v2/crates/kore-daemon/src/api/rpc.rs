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
//!    across state reads and Control Lane response enqueueing (Ordering Rule 2).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{Extension, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use kore_proto::object_model::{
    canonical_terminal_name, is_terminal_creator, method as lookup_method, parse_payload,
    Attach, AttachedSession, BlockCloseRequest, BlockEntity, BlockEventRequest, BlockId, BlockListing,
    BlockMethodRequest, BlockRequest, BlockView, BootstrapRequest, BootstrapResponse, CallerKind,
    ClientId, ClientInspectRequest, ClientInspectResponse, ClientListRequest,
    ClientPerformRequest, ClientReplyRequest, ClientSetLabelRequest, CloseWindowRequest,
    ConfigStatus, DataConnectRequest, DisownBlockRequest, Empty, ErrorCode, FloatBlockRequest,
    FocusDirectionRequest, FocusHistoryReverseRequest, FocusWindowRequest, HostsPutRequest,
    HostsRemoveRequest, LayerRequest, ListBlocksResponse, ListClientsResponse, Listener,
    MethodSpec, MoveBlockRequest, MoveWindowRequest, NamedBlockMethodRequest, NewBlockRequest,
    NewLayerRequest, NewSplitRequest, NewWindowRequest, ObjectModelStore, OwnBlockRequest,
    Placement, PrincipalIdentity, ResizeLayerRequest, ResizePaneRequest, RestackLayerRequest,
    RpcError, ServerStatus, ServerStopRequest, ServerVersion, ServerWhoami, SessionAttachResponse,
    SessionCreateRequest, SessionDestroyRequest, SessionId, SessionListResponse,
    SessionMoveRequest, SessionRequest, SessionSetLabelRequest, SessionSummary,
    SetBlockLabelRequest, SetLayerStateRequest, SetWindowLabelRequest, Surface, SwapBlocksRequest,
    TargetCompleteRequest, TargetResolveRequest, TransferWindowRequest, WrapRequest,
    ZoomBlockRequest, AttachAllRequest, BOOTSTRAP_DATA_TICKET_KINDS_MAX, CLIENT_LABEL_MAX_BYTES,
    IDEMPOTENCY_KEY_MAX_BYTES, IDEMPOTENCY_TTL_SECS, KORE_API_MIN_REVISION, KORE_API_REVISION,
    METHODS, SHARE_TERMINAL_METHODS, TERMINAL_CREATOR, TERMINAL_EVENTS, TERMINAL_METHODS,
};
use kore_proto::APP_VERSION;
use serde_json::{json, Value};

use crate::api::TokenQ;
use crate::auth::{authenticate_request, AuthContext, UdsPeerCred};
use crate::event_bus::unix_secs_to_rfc3339;
use crate::server::{DaemonState, IsLocalUds};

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
            let status = StatusCode::from_u16(err.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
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
                return rpc_http_response(Err(RpcError::new(ErrorCode::BadRequest, e.to_string())));
            }
        }
    };
    let res = dispatch_rpc(&st, &auth, &RpcOrigin::Rest, &method, payload.as_ref());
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
    rpc_http_response(dispatch_rpc(&st, &auth, &RpcOrigin::Rest, "session.list", None))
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
    rpc_http_response(dispatch_rpc(
        &st,
        &auth,
        &RpcOrigin::Rest,
        "session.view",
        Some(&payload),
    ))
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
    rpc_http_response(dispatch_rpc(
        &st,
        &auth,
        &RpcOrigin::Rest,
        "session.list_blocks",
        Some(&payload),
    ))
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
    rpc_http_response(dispatch_rpc(&st, &auth, &RpcOrigin::Rest, "client.list", None))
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
    rpc_http_response(dispatch_rpc(&st, &auth, &RpcOrigin::Rest, "help.all", None))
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
    rpc_http_response(dispatch_rpc(&st, &auth, &RpcOrigin::Rest, "server.status", None))
}

/// Dispatch one `/ws` `RequestFrame` and atomically queue its `ResponseFrame`
/// on the connection's Control Lane under `ModelStore::store_lock` (Ordering Rule 2).
pub fn dispatch_ws_request(
    st: &DaemonState,
    auth: &AuthContext,
    client_id: &ClientId,
    conn_id: u64,
    request_id: String,
    method: &str,
    payload: Option<&Value>,
) {
    let origin = RpcOrigin::Ws {
        client_id: client_id.clone(),
        conn_id,
        request_id: request_id.clone(),
    };
    // Hold `ModelStore::store_lock` across the entire read/check AND
    // `event_bus.send_response` so Ordering Rule 2 holds unconditionally:
    // no object-model event with a higher `seq` can reach the client before
    // the response carrying the state snapshot.
    st.model_store.read_locked(|store| {
        let outcome = dispatch_with_store(st, store, auth, &origin, method, payload);
        st.event_bus
            .send_response(client_id, conn_id, request_id, outcome);
    });
}

/// Dispatch one REST RPC call synchronously against `ModelStore`.
pub fn dispatch_rpc(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    method: &str,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    st.model_store
        .read_locked(|store| dispatch_with_store(st, store, auth, origin, method, payload))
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
            // REST calls act as transient `attach_all` clients.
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

fn build_server_status(st: &DaemonState, store: &ObjectModelStore) -> ServerStatus {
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
            generation: 1,
            hash: String::new(),
        },
        api_revision: Some(KORE_API_REVISION),
        api_min_revision: Some(KORE_API_MIN_REVISION),
        listeners,
        tailscale: None,
        pairing: None,
        version: Some(APP_VERSION.to_string()),
        boot_id: Some(st.boot_id.clone()),
        node_id: Some(st.identity.node_id.clone()),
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
        .ok_or_else(|| RpcError::new(ErrorCode::SessionNotFound, format!("no session {session_id}")))?;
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
    _st: &DaemonState,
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
        owner: None,
        reachable: if is_local { None } else { Some(true) },
        node_id: if is_local { None } else { b.node_id.clone() },
    }
}

fn block_entity_to_listing(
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
        owner: None,
        reachable: if is_local { None } else { Some(true) },
        node_id: if is_local { None } else { b.node_id.clone() },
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

fn dispatch_with_store(
    st: &DaemonState,
    store: &ObjectModelStore,
    auth: &AuthContext,
    origin: &RpcOrigin,
    method: &str,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    // Step 1: Method existence & surface check
    let resolved = resolve_method(method)?;

    match resolved {
        ResolvedMethod::NamedTerminal { method_name } => {
            // Named `<creator>.<method>` follows `block.method` access rules:
            // Share links may call only `SHARE_TERMINAL_METHODS` on their shared block.
            if !kore_proto::object_model::Access::Share.allows(auth.caller) {
                return Err(RpcError::new(ErrorCode::Refused, "caller not permitted"));
            }
            if auth.caller == CallerKind::Share && !SHARE_TERMINAL_METHODS.contains(&method_name) {
                return Err(RpcError::new(
                    ErrorCode::Refused,
                    format!("share link may not call {TERMINAL_CREATOR}.{method_name}"),
                ));
            }
            // Step 3: Strict payload parse
            let req: NamedBlockMethodRequest = parse_payload(payload)?;
            check_share_scope_fields(auth, Some(&req.session_id), Some(&req.block_id))?;
            // Step 4 & 5: Session existence + Attach::Any
            check_session_and_attach(
                st,
                store,
                origin,
                method,
                Attach::Any,
                Some(&req.session_id),
            )?;
            if req.client_seq.is_some() && method_name != "write" {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "client_seq is only supported on kore.terminal.write",
                ));
            }
            return Err(RpcError::new(
                ErrorCode::NotSupported,
                format!("{TERMINAL_CREATOR}.{method_name} lands in v2.1 M4"),
            ));
        }
        ResolvedMethod::Control(spec) => {
            // Step 2: Access check runs BEFORE surface/payload checks so unauthorized
            // callers (e.g. share links) always get 403 `refused`.
            if !spec.access.allows(auth.caller) {
                return Err(RpcError::new(
                    ErrorCode::Refused,
                    format!("caller not allowed to call {}", spec.name),
                ));
            }
            if origin.is_rest() && spec.surface == Surface::WsOnly {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    format!("{} is only callable over /ws", spec.name),
                ));
            }
            // Share link check for `block.method` before payload validation if method is known
            if auth.caller == CallerKind::Share && spec.name == "block.method" {
                if let Some(m) = payload
                    .and_then(|v| v.get("method"))
                    .and_then(Value::as_str)
                {
                    if !SHARE_TERMINAL_METHODS.contains(&m) {
                        return Err(RpcError::new(
                            ErrorCode::Refused,
                            format!("share link may not call block method {m:?}"),
                        ));
                    }
                }
            }
            dispatch_control_method(st, store, auth, origin, spec, payload)
        }
    }
}

fn dispatch_control_method(
    st: &DaemonState,
    store: &ObjectModelStore,
    auth: &AuthContext,
    origin: &RpcOrigin,
    spec: &'static MethodSpec,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let name = spec.name;
    match name {
        // -------------------------------------------------------------------
        // Live M2: Server & Help
        // -------------------------------------------------------------------
        "server.status" => {
            let _: Empty = parse_payload(payload)?;
            serde_json::to_value(build_server_status(st, store))
                .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
        }
        "server.version" => {
            let _: Empty = parse_payload(payload)?;
            let platform = format!("{}_{}", std::env::consts::OS, std::env::consts::ARCH);
            let ver = ServerVersion {
                rex_version: APP_VERSION.to_string(),
                platform,
                dirty: false,
                commit: None,
                built_at: None,
                api_revision: Some(KORE_API_REVISION),
                api_min_revision: Some(KORE_API_MIN_REVISION),
            };
            serde_json::to_value(ver).map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
        }
        "server.whoami" => {
            let _: Empty = parse_payload(payload)?;
            let who = ServerWhoami {
                principal: auth.principal.clone(),
                account: None,
            };
            serde_json::to_value(who).map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
        }
        "help.all" => {
            let _: Empty = parse_payload(payload)?;
            Ok(build_help_all())
        }

        // -------------------------------------------------------------------
        // Live M2: Sessions & Attachment
        // -------------------------------------------------------------------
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
            serde_json::to_value(SessionListResponse { sessions })
                .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
        }
        "session.view" => {
            let req: SessionRequest = parse_payload(payload)?;
            check_share_scope_fields(auth, Some(&req.session_id), None)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            let view = build_session_view(st, store, &req.session_id)?;
            serde_json::to_value(view)
                .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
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
                .map(|b| block_entity_to_listing(store, b))
                .collect();
            blocks.sort_by(|a, b| a.block_id.cmp(&b.block_id));
            serde_json::to_value(ListBlocksResponse { blocks })
                .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
        }
        "session.list_clients" => {
            let req: SessionRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            let clients = st.event_bus.list_session_clients(&req.session_id);
            serde_json::to_value(ListClientsResponse { clients })
                .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
        }
        "session.attach" => {
            let req: SessionRequest = parse_payload(payload)?;
            check_share_scope_fields(auth, Some(&req.session_id), None)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            let RpcOrigin::Ws { client_id, .. } = origin else {
                return Err(RpcError::new(ErrorCode::BadRequest, "ws only"));
            };
            // Ordering Rule 5: start receiving events BEFORE reading `view`.
            st.event_bus.join_session(client_id, &req.session_id);
            let view = build_session_view(st, store, &req.session_id)?;
            serde_json::to_value(SessionAttachResponse {
                client_id: client_id.clone(),
                view,
            })
            .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
        }
        "session.attach_all" => {
            let req: AttachAllRequest = parse_payload(payload)?;
            let RpcOrigin::Ws { client_id, .. } = origin else {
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
            serde_json::to_value(SessionListResponse { sessions })
                .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
        }
        "session.bootstrap" => {
            let req: BootstrapRequest = parse_payload(payload)?;
            if req.data_tickets.len() > BOOTSTRAP_DATA_TICKET_KINDS_MAX {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    format!("at most {BOOTSTRAP_DATA_TICKET_KINDS_MAX} data_tickets entries allowed"),
                ));
            }
            if let Some(ref share) = auth.share_scope {
                req.check_share(&share.session_id)?;
            }
            let RpcOrigin::Ws { client_id, .. } = origin else {
                return Err(RpcError::new(ErrorCode::BadRequest, "ws only"));
            };
            // Start receiving events BEFORE reading session list and views (Ordering Rule 5).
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

            let resp = BootstrapResponse {
                client_id: client_id.clone(),
                server_status: build_server_status(st, store),
                attach_all: SessionListResponse {
                    sessions: visible_sessions,
                },
                selected_session,
                attached_sessions,
                data_tickets: Vec::new(),
            };
            serde_json::to_value(resp)
                .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
        }
        "session.detach" => {
            let req: SessionRequest = parse_payload(payload)?;
            check_share_scope_fields(auth, Some(&req.session_id), None)?;
            let RpcOrigin::Ws { client_id, .. } = origin else {
                return Err(RpcError::new(ErrorCode::BadRequest, "ws only"));
            };
            // Detaching from a session the client isn't attached to succeeds (Rex contract).
            st.event_bus.leave_session(client_id, &req.session_id);
            Ok(json!({}))
        }

        // -------------------------------------------------------------------
        // Live M2: Clients (and Q6 mlua `not_supported` stubs)
        // -------------------------------------------------------------------
        "client.list" => {
            let req: ClientListRequest = parse_payload(payload)?;
            let clients = st
                .event_bus
                .list_clients(&req.kinds, req.session_id.as_ref());
            serde_json::to_value(ListClientsResponse { clients })
                .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
        }
        "client.inspect" => {
            let req: ClientInspectRequest = parse_payload(payload)?;
            let Some(client) = st.event_bus.inspect_client(&req.client_id) else {
                return Err(RpcError::new(
                    ErrorCode::NotFound,
                    format!("no client {}", req.client_id),
                ));
            };
            serde_json::to_value(ClientInspectResponse {
                client,
                actions: Vec::new(),
            })
            .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
        }
        "client.set_label" => {
            let req: ClientSetLabelRequest = parse_payload(payload)?;
            if req.label.len() > CLIENT_LABEL_MAX_BYTES || req.label.chars().any(char::is_control) {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    format!("client label must be <= {CLIENT_LABEL_MAX_BYTES} bytes with no control characters"),
                ));
            }
            let RpcOrigin::Ws { client_id, .. } = origin else {
                return Err(RpcError::new(ErrorCode::BadRequest, "ws only"));
            };
            st.event_bus.set_client_label(client_id, req.label);
            Ok(json!({}))
        }
        "client.keymap" | "client.action" | "client.key" | "client.set_script" => {
            // Q6: mlua scripting deferred; always validate attach where required then return not_supported.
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

        // -------------------------------------------------------------------
        // Validated M3/M4 stubs: full payload + session + attach + idempotency checks
        // -------------------------------------------------------------------
        "session.create" => {
            let req: SessionCreateRequest = parse_payload(payload)?;
            if let Some(ref k) = req.idempotency_key {
                RpcIdempotencyCache::validate_key(k)?;
                if let Some(cached) = st.rpc_idempotency.get(&auth.identity, name, k) {
                    return Ok(cached);
                }
            }
            Err(RpcError::new(
                ErrorCode::NotSupported,
                "session.create lands in v2.1 M3",
            ))
        }
        "session.destroy" => {
            let req: SessionDestroyRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "session.destroy lands in v2.1 M3"))
        }
        "session.move" => {
            let req: SessionMoveRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "session.move lands in v2.1 M3"))
        }
        "session.set_label" => {
            let req: SessionSetLabelRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "session.set_label lands in v2.1 M3"))
        }
        "session.help" => {
            let req: SessionRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Ok(build_help_all())
        }
        "session.new_window" => {
            let req: NewWindowRequest = parse_payload(payload)?;
            if let Some(ref k) = req.idempotency_key {
                RpcIdempotencyCache::validate_key(k)?;
            }
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "session.new_window lands in v2.1 M3"))
        }
        "session.close_window" => {
            let req: CloseWindowRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "session.close_window lands in v2.1 M3"))
        }
        "session.focus_window" => {
            let req: FocusWindowRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "session.focus_window lands in v2.1 M3"))
        }
        "session.focus_next_window"
        | "session.focus_previous_window"
        | "session.focus_next_pane"
        | "session.focus_previous_pane" => {
            let req: WrapRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, format!("{name} lands in v2.1 M3")))
        }
        "session.move_window" => {
            let req: MoveWindowRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "session.move_window lands in v2.1 M3"))
        }
        "session.set_window_label" => {
            let req: SetWindowLabelRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "session.set_window_label lands in v2.1 M3"))
        }
        "session.transfer_window" => {
            let req: TransferWindowRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "session.transfer_window lands in v2.1 M3"))
        }
        "session.new_split" => {
            let req: NewSplitRequest = parse_payload(payload)?;
            if let Some(ref k) = req.idempotency_key {
                RpcIdempotencyCache::validate_key(k)?;
            }
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "session.new_split lands in v2.1 M3"))
        }
        "session.new_block" => {
            let req: NewBlockRequest = parse_payload(payload)?;
            if let Some(ref k) = req.idempotency_key {
                RpcIdempotencyCache::validate_key(k)?;
            }
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "session.new_block lands in v2.1 M3"))
        }
        "session.describe_block" | "session.detach_block" | "session.focus_block" => {
            let req: BlockRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, format!("{name} lands in v2.1 M3")))
        }
        "session.move_block" => {
            let req: MoveBlockRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "session.move_block lands in v2.1 M3"))
        }
        "session.swap_blocks" => {
            let req: SwapBlocksRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "session.swap_blocks lands in v2.1 M3"))
        }
        "session.resize_pane" => {
            let req: ResizePaneRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "session.resize_pane lands in v2.1 M3"))
        }
        "session.zoom_block" => {
            let req: ZoomBlockRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "session.zoom_block lands in v2.1 M3"))
        }
        "session.set_block_label" => {
            let req: SetBlockLabelRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "session.set_block_label lands in v2.1 M3"))
        }
        "session.own_block" => {
            let req: OwnBlockRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "session.own_block lands in v2.1 M3"))
        }
        "session.disown_block" => {
            let req: DisownBlockRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "session.disown_block lands in v2.1 M3"))
        }
        "session.focus_direction" => {
            let req: FocusDirectionRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "session.focus_direction lands in v2.1 M3"))
        }
        "focus_history.reverse" => {
            let req: FocusHistoryReverseRequest = parse_payload(payload)?;
            check_session_and_attach(
                st,
                store,
                origin,
                name,
                spec.attach,
                req.session_id.as_ref(),
            )?;
            Err(RpcError::new(ErrorCode::NotSupported, "focus_history.reverse lands in v2.1 M3"))
        }
        "session.new_layer" => {
            let req: NewLayerRequest = parse_payload(payload)?;
            if let Some(ref k) = req.idempotency_key {
                RpcIdempotencyCache::validate_key(k)?;
            }
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "session.new_layer lands in v2.1 M3"))
        }
        "session.float_block" => {
            let req: FloatBlockRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "session.float_block lands in v2.1 M3"))
        }
        "session.close_layer" => {
            let req: LayerRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "session.close_layer lands in v2.1 M3"))
        }
        "session.raise_layer" | "session.lower_layer" => {
            let req: RestackLayerRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, format!("{name} lands in v2.1 M3")))
        }
        "session.resize_layer" => {
            let req: ResizeLayerRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "session.resize_layer lands in v2.1 M3"))
        }
        "session.set_layer_state" => {
            let req: SetLayerStateRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "session.set_layer_state lands in v2.1 M3"))
        }
        "block.close" => {
            let req: BlockCloseRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "block.close lands in v2.1 M3"))
        }
        "block.event" => {
            let req: BlockEventRequest = parse_payload(payload)?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "block.event lands in v2.1 M3"))
        }
        "block.method" => {
            let req: BlockMethodRequest = parse_payload(payload)?;
            let canon = canonical_terminal_name(&req.method);
            let m_short = canon.rsplit_once('.').map_or(canon.as_ref(), |(_, m)| m);
            if auth.caller == CallerKind::Share && !SHARE_TERMINAL_METHODS.contains(&m_short) {
                return Err(RpcError::new(
                    ErrorCode::Refused,
                    format!("share link may not call block method {:?}", req.method),
                ));
            }
            check_share_scope_fields(auth, Some(&req.session_id), Some(&req.block_id))?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            if !TERMINAL_METHODS.contains(&m_short) {
                return Err(RpcError::new(
                    ErrorCode::MethodNotFound,
                    format!("unknown block method {:?}", req.method),
                ));
            }
            Err(RpcError::new(ErrorCode::NotSupported, "block.method lands in v2.1 M4"))
        }
        "block_creator.list" => {
            let _: Empty = parse_payload(payload)?;
            Err(RpcError::new(ErrorCode::NotSupported, "block_creator.list lands in v2.1 M3"))
        }
        "data.connect" => {
            let req: DataConnectRequest = parse_payload(payload)?;
            check_share_scope_fields(auth, Some(&req.session_id), Some(&req.block_id))?;
            check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
            Err(RpcError::new(ErrorCode::NotSupported, "data.connect lands in v2.1 M4"))
        }
        "client.undo_close" => {
            let _: Empty = parse_payload(payload)?;
            Err(RpcError::new(ErrorCode::NotSupported, "client.undo_close lands in v2.1 M3"))
        }
        "client.perform" => {
            let _: ClientPerformRequest = parse_payload(payload)?;
            Err(RpcError::new(ErrorCode::NotSupported, "client.perform lands in v2.1 M3"))
        }
        "client.reply" => {
            let _: ClientReplyRequest = parse_payload(payload)?;
            Err(RpcError::new(ErrorCode::NotSupported, "client.reply lands in v2.1 M3"))
        }
        "target.resolve" => {
            let _: TargetResolveRequest = parse_payload(payload)?;
            Err(RpcError::new(ErrorCode::NotSupported, "target.resolve lands in v2.1 M3"))
        }
        "target.complete" => {
            let _: TargetCompleteRequest = parse_payload(payload)?;
            Err(RpcError::new(ErrorCode::NotSupported, "target.complete lands in v2.1 M3"))
        }
        "server.config_reload" => {
            let _: Empty = parse_payload(payload)?;
            Err(RpcError::new(ErrorCode::NotSupported, "server.config_reload lands in v2.1 M3"))
        }
        "server.stop" => {
            let _: ServerStopRequest = parse_payload(payload)?;
            Err(RpcError::new(ErrorCode::NotSupported, "server.stop lands in v2.1 M3"))
        }
        "hosts.list" => {
            let _: Empty = parse_payload(payload)?;
            Err(RpcError::new(ErrorCode::NotSupported, "hosts.list lands in v2.1 M3"))
        }
        "hosts.put" => {
            let _: HostsPutRequest = parse_payload(payload)?;
            Err(RpcError::new(ErrorCode::NotSupported, "hosts.put lands in v2.1 M3"))
        }
        "hosts.remove" => {
            let _: HostsRemoveRequest = parse_payload(payload)?;
            Err(RpcError::new(ErrorCode::NotSupported, "hosts.remove lands in v2.1 M3"))
        }
        other => Err(RpcError::new(
            ErrorCode::MethodNotFound,
            format!("unhandled method {other:?}"),
        )),
    }
}
