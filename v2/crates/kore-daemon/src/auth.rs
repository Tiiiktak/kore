//! Request & WebSocket authentication, principal classification, and share-link
//! scoping (`PROTOCOL_V2.md` §Input dedup identity, §Web client, §Kore surface).

use axum::http::HeaderMap;
use kore_proto::auth::{ct_eq, parse_bearer};
use kore_proto::object_model::{
    BlockId, CallerKind, DataAccess, ErrorCode, NodeId, Principal, PrincipalIdentity, RpcError,
    SessionId, ShareScope, PRINCIPAL_KIND_SHARE,
};

use crate::server::{DaemonState, IsLocalUds};
use crate::share_store::sha256_hex;

/// OS peer credentials extracted from a local Unix Domain Socket (`SO_PEERCRED`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UdsPeerCred {
    pub uid: u32,
    pub gid: u32,
    pub pid: Option<i32>,
}

/// Owned share-link scope (`session_id`, `block_id`, `share_id`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedShareScope {
    pub share_id: String,
    pub session_id: SessionId,
    pub block_id: BlockId,
}

impl OwnedShareScope {
    pub fn as_ref(&self) -> ShareScope<'_> {
        ShareScope {
            session_id: &self.session_id,
            block_id: &self.block_id,
        }
    }
}

/// Authenticated caller context attached to every `/ws` connection and RPC call.
#[derive(Debug, Clone)]
pub struct AuthContext {
    pub caller: CallerKind,
    pub identity: PrincipalIdentity,
    pub principal: Principal,
    pub share_scope: Option<OwnedShareScope>,
}

impl AuthContext {
    pub fn data_access(&self) -> DataAccess {
        DataAccess::for_caller(self.caller)
    }

    pub fn share_scope_ref(&self) -> Option<ShareScope<'_>> {
        self.share_scope.as_ref().map(OwnedShareScope::as_ref)
    }

    /// Construct a local UDS principal for the current effective UID (used by
    /// in-process tests and local sockets when `UdsPeerCred` wasn't injected).
    pub fn local_current_user(cred: Option<UdsPeerCred>) -> Self {
        let (uid, gid, pid) = match cred {
            Some(c) => (c.uid as i64, Some(c.gid as i64), c.pid.map(i64::from)),
            None => {
                #[cfg(unix)]
                let (u, g, p) = unsafe { (libc::geteuid() as i64, Some(libc::getegid() as i64), Some(libc::getpid() as i64)) };
                #[cfg(not(unix))]
                let (u, g, p) = (0, None, None);
                (u, g, p)
            }
        };
        Self {
            caller: CallerKind::LocalSocket,
            identity: PrincipalIdentity::Peer { uid },
            principal: Principal {
                kind: "peer".into(),
                transport: "unix".into(),
                display: format!("uid {uid}"),
                uid: Some(uid),
                gid,
                pid,
                ..Principal::default()
            },
            share_scope: None,
        }
    }

    /// Construct a bearer-token principal for a relay-tunneled client.
    pub fn relay_token(token: &str) -> Self {
        let hash = sha256_hex(token);
        let token_id = hash[..16.min(hash.len())].to_string();
        let short = &token_id[..8.min(token_id.len())];
        Self {
            caller: CallerKind::Token,
            identity: PrincipalIdentity::Token {
                token_id: token_id.clone(),
            },
            principal: Principal {
                kind: "token".into(),
                transport: "relay".into(),
                display: format!("token:{short}"),
                ..Principal::default()
            },
            share_scope: None,
        }
    }

    /// Construct a share-link principal directly (used by unit/E2E tests).
    pub fn share_for(share_id: String, session_id: SessionId, block_id: BlockId) -> Self {
        Self {
            caller: CallerKind::Share,
            identity: PrincipalIdentity::Share {
                share_id: share_id.clone(),
            },
            principal: Principal {
                kind: PRINCIPAL_KIND_SHARE.into(),
                transport: "tcp".into(),
                display: format!("share:{share_id}"),
                sid: Some(share_id.clone()),
                ..Principal::default()
            },
            share_scope: Some(OwnedShareScope {
                share_id,
                session_id,
                block_id,
            }),
        }
    }
}

fn extract_token<'a>(headers: &'a HeaderMap, q_token: Option<&'a str>) -> Option<&'a str> {
    if let Some(v) = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
    {
        if let Some(b) = parse_bearer(v) {
            if !b.is_empty() {
                return Some(b);
            }
        }
    }
    q_token.filter(|s| !s.is_empty())
}

/// Authenticate an HTTP or WebSocket request and classify its [`AuthContext`].
///
/// Order:
/// 1. Verified local `0600` UDS (`IsLocalUds(true)`) -> `CallerKind::LocalSocket`.
/// 2. Primary daemon bearer token (`Authorization: Bearer` or `?token=`):
///    - With valid `X-Kore-Node-Id` header -> `CallerKind::Node` (federated peer).
///    - Otherwise -> `CallerKind::Token`.
/// 3. Valid non-expired share-link token -> `CallerKind::Share` with [`OwnedShareScope`].
/// 4. Otherwise -> `ErrorCode::Unauthorized` (HTTP 401).
pub fn authenticate_request(
    st: &DaemonState,
    headers: &HeaderMap,
    is_uds: IsLocalUds,
    peer_cred: Option<UdsPeerCred>,
    q_token: Option<&str>,
) -> Result<AuthContext, RpcError> {
    if is_uds.0 {
        return Ok(AuthContext::local_current_user(peer_cred));
    }

    let Some(tok) = extract_token(headers, q_token) else {
        return Err(RpcError::new(ErrorCode::Unauthorized, "unauthorized"));
    };

    if ct_eq(tok, &st.token) {
        if let Some(raw_node) = headers
            .get("x-kore-node-id")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if uuid::Uuid::parse_str(raw_node).is_err() {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    format!("invalid X-Kore-Node-Id UUID: {raw_node:?}"),
                ));
            }
            let node_id = NodeId(raw_node.to_ascii_lowercase());
            return Ok(AuthContext {
                caller: CallerKind::Node,
                identity: PrincipalIdentity::Node {
                    node_id: node_id.clone(),
                },
                principal: Principal {
                    kind: "node".into(),
                    transport: "tcp".into(),
                    display: format!("node:{}", node_id.0),
                    node: Some(node_id.0),
                    ..Principal::default()
                },
                share_scope: None,
            });
        }
        let hash = sha256_hex(tok);
        let token_id = hash[..16.min(hash.len())].to_string();
        let short = &token_id[..8.min(token_id.len())];
        return Ok(AuthContext {
            caller: CallerKind::Token,
            identity: PrincipalIdentity::Token {
                token_id: token_id.clone(),
            },
            principal: Principal {
                kind: "token".into(),
                transport: if st.tls_enabled { "tls".into() } else { "tcp".into() },
                display: format!("token:{short}"),
                ..Principal::default()
            },
            share_scope: None,
        });
    }

    if st.pairing.verify_client_token(tok) {
        let hash = sha256_hex(tok);
        let token_id = hash[..16.min(hash.len())].to_string();
        let short = &token_id[..8.min(token_id.len())];
        return Ok(AuthContext {
            caller: CallerKind::PairedClient,
            identity: PrincipalIdentity::Token {
                token_id: token_id.clone(),
            },
            principal: Principal {
                kind: "paired".into(),
                transport: if st.tls_enabled { "tls".into() } else { "tcp".into() },
                display: format!("paired:{short}"),
                ..Principal::default()
            },
            share_scope: None,
        });
    }

    if let Some(share) = st.store.shares.verify_share_token(tok) {
        let Some((session_id, block_id)) = resolve_share_target(st, &share) else {
            return Err(RpcError::new(
                ErrorCode::Unauthorized,
                "share target block is not resolvable in object model",
            ));
        };
        return Ok(AuthContext::share_for(share.id, session_id, block_id));
    }

    Err(RpcError::new(ErrorCode::Unauthorized, "unauthorized"))
}

/// Fail-closed share scope resolution: resolves ONLY by explicit `(session_id, block_id)`
/// or exact `block_id` present in `object_model.json`. Never matches non-unique labels
/// and never falls back to another session.
fn resolve_share_target(
    st: &DaemonState,
    share: &crate::share_store::ShareRecord,
) -> Option<(SessionId, BlockId)> {
    let snap = st.model_store.snapshot();
    if let (Some(sid), Some(bid)) = (share.session_id.as_deref(), share.block_id.as_deref()) {
        if !sid.is_empty() && !bid.is_empty() {
            // If the block is present in the store, ensure its session matches.
            if let Some(blk) = snap.blocks.iter().find(|b| b.block_id.as_str() == bid) {
                return Some((blk.session_id.clone(), blk.block_id.clone()));
            }
            // Explicit scoped share: accept only if the session itself still exists.
            if snap.sessions.iter().any(|s| s.session_id.as_str() == sid) {
                return Some((SessionId::new(sid), BlockId::new(bid)));
            }
            return None;
        }
    }
    let resolved_bid = share
        .block_id
        .clone()
        .filter(|s| !s.is_empty())
        .or_else(|| st.pty.resolve_block_id(&share.name))
        .unwrap_or_else(|| share.name.clone());
    snap.blocks
        .iter()
        .find(|b| b.block_id.as_str() == resolved_bid)
        .map(|blk| (blk.session_id.clone(), blk.block_id.clone()))
}
