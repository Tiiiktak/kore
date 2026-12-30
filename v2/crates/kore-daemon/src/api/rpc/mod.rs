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
//! 6. Execution + persisted idempotency cache for create methods/batch.apply, holding `ModelStore::store_lock`
//!    across state mutations/reads, Control Lane event publication, and WS response enqueueing

mod remote;
mod input;
mod terminal;
mod control;
mod create;
mod client;
mod projection;
mod batch;
pub mod dispatch_table;
mod rest_adapters;
mod wait;

use std::sync::Arc;
use axum::body::Bytes;
use axum::extract::{Extension, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use kore_proto::object_model::{is_terminal_creator, method as lookup_method, Access, Attach,
    BlockId, CallerKind, ClientId, ErrorCode, InputDedupKey, MethodSpec, ObjectModelStore,
    PrincipalIdentity, RpcError, SessionId, Surface, SHARE_TERMINAL_METHODS, TERMINAL_METHODS};
use serde_json::{json, Value};
use crate::api::TokenQ;
use crate::auth::{authenticate_request, AuthContext, UdsPeerCred};
use crate::idempotency::IdempotencyStore;
use crate::server::{DaemonState, IsLocalUds};
use self::control::dispatch_control_method;
use self::terminal::handle_named_terminal_rpc;

/// Persisted idempotency cache for the 5 v2.1 create methods
/// (`session.create`, `session.new_window`, `session.new_split`,
/// `session.new_block`, `session.new_layer`) and `batch.apply`.
///
/// Thin facade over the daemon's unified [`IdempotencyStore`]
/// (`<runtime_dir>/idempotency.json`), so cached responses survive a daemon
/// restart within the TTL.
#[derive(Clone)]
pub struct RpcIdempotencyCache {
    store: Arc<IdempotencyStore>,
}

impl RpcIdempotencyCache {
    pub fn new(store: Arc<IdempotencyStore>) -> Self {
        Self { store }
    }

    pub fn validate_key(key: &str) -> Result<(), RpcError> {
        IdempotencyStore::validate_key(key)
    }

    pub fn get(&self, principal: &PrincipalIdentity, method: &str, key: &str) -> Option<Value> {
        self.store.get(principal, method, key)
    }

    pub fn insert(&self, principal: &PrincipalIdentity, method: &str, key: &str, value: Value) {
        self.store.insert(principal, method, key, value);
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
        /// Inner operations of `batch.apply` must not emit their own WS response;
        /// the batch call sends exactly one `ResponseFrame` for its request.
        suppress_response: bool,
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
            suppress_response,
            ..
        } = self
        {
            if !*suppress_response {
                st.event_bus
                    .send_response(client_id, *conn_id, request_id.clone(), outcome);
            }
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

/// Routes for `POST /api/v2/call/:method` and the legacy read-only REST aliases
/// (see [`rest_adapters::REST_ALIASES`]).
pub fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/api/v2/call/:method", post(api_rpc_call))
        .merge(rest_adapters::routes())
}

pub(super) fn rpc_http_response(outcome: Result<Value, RpcError>) -> Response {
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
    // header (percent-encoded UTF-8 or raw UTF-8) or `?node_ip=` query parameter.
    let node_hdr: Option<String> = crate::api::decode_node_header(&headers)
        .or_else(|| q.node_ip.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(String::from));
    if let Some(ref node_q) = node_hdr {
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
        suppress_response: false,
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
