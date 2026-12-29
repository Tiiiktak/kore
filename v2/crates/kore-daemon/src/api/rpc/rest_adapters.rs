//! Legacy read-only REST aliases as thin adapters over the unified RPC dispatcher.
//!
//! Each entry in [`REST_ALIASES`] maps a legacy `GET /api/v2/...` route to its
//! canonical control method plus a request-payload builder. Every alias runs
//! through the same `authenticate_request` -> `dispatch_rpc(RpcOrigin::Rest)` ->
//! `rpc_http_response` path as `POST /api/v2/call/:method`, so authentication,
//! access checks, and error -> HTTP-status mapping stay in one place.
//!
//! No alias projects its response: each returns the control method's result
//! verbatim, and errors keep the same `{"error": ...}` body and HTTP status that
//! `api_rpc_call` produces.

use std::collections::HashMap;

use axum::extract::{Extension, MatchedPath, Path as AxumPath, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use kore_proto::object_model::{ErrorCode, RpcError};
use serde_json::{json, Value};

use crate::api::TokenQ;
use crate::auth::{authenticate_request, UdsPeerCred};
use crate::server::{DaemonState, IsLocalUds};
use super::{dispatch_rpc, rpc_http_response, RpcOrigin};

/// Path parameters captured by an alias route.
#[derive(Debug, Default)]
struct AliasParams<'a> {
    session_id: Option<&'a str>,
}

/// Builds the request payload handed to `dispatch_rpc` (`None` = no payload).
type PayloadBuilder = fn(&AliasParams<'_>) -> Option<Value>;

/// One legacy REST alias: route, canonical control method, payload builder.
struct RestAlias {
    route: &'static str,
    method: &'static str,
    payload: PayloadBuilder,
}

fn no_payload(_: &AliasParams<'_>) -> Option<Value> {
    None
}

fn session_id_payload(params: &AliasParams<'_>) -> Option<Value> {
    params.session_id.map(|sid| json!({ "session_id": sid }))
}

static REST_ALIASES: &[RestAlias] = &[
    RestAlias {
        route: "/api/v2/sessions",
        method: "session.list",
        payload: no_payload,
    },
    RestAlias {
        route: "/api/v2/sessions/:session_id/view",
        method: "session.view",
        payload: session_id_payload,
    },
    RestAlias {
        route: "/api/v2/sessions/:session_id/blocks",
        method: "session.list_blocks",
        payload: session_id_payload,
    },
    RestAlias {
        route: "/api/v2/clients",
        method: "client.list",
        payload: no_payload,
    },
    RestAlias {
        route: "/api/v2/help",
        method: "help.all",
        payload: no_payload,
    },
    RestAlias {
        route: "/api/v2/status",
        method: "server.status",
        payload: no_payload,
    },
];

/// Router for every legacy read-only REST alias in [`REST_ALIASES`].
pub(super) fn routes() -> Router<DaemonState> {
    REST_ALIASES.iter().fold(Router::new(), |router, alias| {
        router.route(alias.route, get(api_alias))
    })
}

/// Single entry point for all alias routes: authenticate like `api_rpc_call`,
/// build the payload from the matched route + path params, dispatch through
/// `dispatch_rpc`, and encode the outcome with `rpc_http_response`.
async fn api_alias(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    peer_cred: Option<Extension<Option<UdsPeerCred>>>,
    matched: MatchedPath,
    AxumPath(params): AxumPath<HashMap<String, String>>,
    headers: HeaderMap,
    Query(q): Query<TokenQ>,
) -> Response {
    let Some(alias) = REST_ALIASES
        .iter()
        .find(|alias| alias.route == matched.as_str())
    else {
        return rpc_http_response(Err(RpcError::new(
            ErrorCode::NotFound,
            format!("unknown REST alias {:?}", matched.as_str()),
        )));
    };
    let cred = peer_cred.and_then(|e| e.0);
    let auth = match authenticate_request(&st, &headers, is_uds, cred, q.token.as_deref()) {
        Ok(auth) => auth,
        Err(err) => return rpc_http_response(Err(err)),
    };
    let alias_params = AliasParams {
        session_id: params.get("session_id").map(String::as_str),
    };
    let payload = (alias.payload)(&alias_params);
    let outcome = dispatch_rpc(&st, &auth, &RpcOrigin::Rest, alias.method, payload.as_ref()).await;
    rpc_http_response(outcome)
}
