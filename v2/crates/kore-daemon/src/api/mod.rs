//! Native Kore v2 REST API router (`/api/v2/*`) + public share/pair endpoints.
//!
//! Zero legacy `/api/kore/*` routes and zero legacy `confirm` checks.
//! Every handler trusts local `0600` UDS requests (`IsLocalUds(true)`) automatically
//! and requires constant-time Bearer or `?token=` auth over TCP.

pub mod blocks;
pub mod cluster;
pub mod fs;
pub mod layout;
pub mod net;
pub mod roster;
pub mod rpc;
pub mod schema;
pub mod state;

use axum::http::{HeaderMap, StatusCode};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::cluster::PeerEntry;
use crate::server::{DaemonState, IsLocalUds};

pub const PREFIX: &str = "kore-";

#[derive(Deserialize, Default)]
pub struct TokenQ {
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub local: Option<String>,
    #[serde(default)]
    pub node_ip: Option<String>,
}

pub fn check_auth(
    st: &DaemonState,
    headers: &HeaderMap,
    is_uds: IsLocalUds,
    q_token: Option<&str>,
) -> Result<(), (StatusCode, Json<Value>)> {
    if is_uds.0 || st.authorized(headers, q_token) {
        Ok(())
    } else {
        Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "unauthorized" })),
        ))
    }
}

/// Owner-only REST authorization: requires local UDS (`SO_PEERCRED`) or the daemon's
/// primary master bearer token (paired client tokens are rejected with 403/401).
pub fn check_master_auth(
    st: &DaemonState,
    headers: &HeaderMap,
    is_uds: IsLocalUds,
    q_token: Option<&str>,
) -> Result<(), (StatusCode, Json<Value>)> {
    if is_uds.0 || st.authorized_master(headers, q_token) {
        Ok(())
    } else if st.authorized(headers, q_token) {
        Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "code": "refused",
                "error": "master token or local UDS required for this administrative operation"
            })),
        ))
    } else {
        Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "unauthorized" })),
        ))
    }
}

/// Resolve an optional node query (`node_ip`, `label`, `hostname`, `host_id`, or `node_id`)
/// to local (`Ok(None)`), a known remote peer (`Ok(Some(peer))`), or an explicit 404/409
/// error (preventing accidental silent fallback to local execution).
fn resolve_remote_peer_inner(
    st: &DaemonState,
    node_query: Option<&str>,
) -> Result<Option<PeerEntry>, (StatusCode, Json<Value>)> {
    let Some(q) = node_query.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    match st.cluster.resolve_peer(
        q,
        &st.self_ip,
        &st.label,
        &st.identity.host_id.0,
        &st.identity.node_id.0,
    ) {
        crate::cluster::PeerMatch::Local => Ok(None),
        crate::cluster::PeerMatch::Remote(peer) => Ok(Some(peer)),
        crate::cluster::PeerMatch::NotFound => Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "code": "not_found", "error": format!("unknown remote node: {q}") })),
        )),
        crate::cluster::PeerMatch::Ambiguous(cands) => Err((
            StatusCode::CONFLICT,
            Json(json!({
                "ok": false,
                "code": "ambiguous",
                "error": format!("ambiguous remote node {q:?}; matches: {}", cands.join(", "))
            })),
        )),
    }
}

/// Owner-guarded remote peer resolution (sole public REST peer proxy gate; prevents
/// paired/share callers from escalating privileges via Hub's master `peer.token`).
pub fn resolve_remote_peer_owner(
    st: &DaemonState,
    headers: &HeaderMap,
    is_uds: IsLocalUds,
    q_token: Option<&str>,
    node_query: Option<&str>,
) -> Result<Option<PeerEntry>, (StatusCode, Json<Value>)> {
    let peer = resolve_remote_peer_inner(st, node_query)?;
    if peer.is_some() {
        check_master_auth(st, headers, is_uds, q_token)?;
    }
    Ok(peer)
}

pub fn parse_bool_q(raw: Option<&str>) -> bool {
    matches!(
        raw.map(str::trim).unwrap_or("").to_ascii_lowercase().as_str(),
        "1" | "true" | "yes"
    )
}

pub fn pct_q(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn v2_routes() -> Router<DaemonState> {
    Router::new()
        .merge(cluster::routes())
        .merge(blocks::routes())
        .merge(layout::routes())
        .merge(fs::routes())
        .merge(net::routes())
        .merge(rpc::routes())
        .merge(state::routes())
}
