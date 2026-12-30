//! Native Kore v2 REST API router (`/api/v2/*`) + public share/pair endpoints.
//!
//! Zero legacy `/api/kore/*` routes and zero legacy `confirm` checks.
//! Every handler trusts local `0600` UDS requests (`IsLocalUds(true)`) automatically
//! and requires constant-time Bearer or `?token=` auth over TCP.

pub mod blocks;
pub mod cluster;
pub mod fs;
pub mod layout;
pub mod metrics;
pub mod net;
pub mod panel;
pub mod panel_driver;
pub mod roster;
pub mod rpc;
pub mod schema;
pub mod state;
pub mod transport;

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

/// Decode `X-Kore-Node` header supporting both RFC 3986 percent-encoded UTF-8
/// (required by HTTP/1.1 & hyper for non-ASCII CJK node labels) and raw UTF-8 bytes.
pub fn decode_node_header(headers: &HeaderMap) -> Option<String> {
    let val = headers.get("x-kore-node")?;
    let raw = std::str::from_utf8(val.as_bytes()).ok()?.trim();
    if raw.is_empty() {
        return None;
    }
    let decoded = if raw.contains('%') {
        pct_decode_utf8(raw).unwrap_or_else(|| raw.to_string())
    } else {
        raw.to_string()
    };
    let trimmed = decoded.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn pct_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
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
        .merge(metrics::routes())
        .merge(fs::routes())
        .merge(net::routes())
        .merge(rpc::routes())
        .merge(state::routes())
        .merge(panel::routes())
        .merge(transport::routes())
}
