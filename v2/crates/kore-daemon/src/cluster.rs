//! Multi-host cluster federation: peer registry, auto-join heartbeat, concurrent
//! roster/sysinfo fan-out, and transparent REST + WS v3 proxying for remote nodes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::state_store::{unix_now, PeerNodeConfig};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerEntry {
    pub node_ip: String,
    pub hostname: String,
    pub label: String,
    pub base_url: String,
    #[serde(skip_serializing)]
    pub token: String,
    pub version: String,
    pub sessions: usize,
    pub last_seen: u64,
    pub static_peer: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
}

impl PeerEntry {
    pub fn online(&self, now: u64) -> bool {
        self.static_peer || now.saturating_sub(self.last_seen) <= 45
    }

    pub fn ws_v2_url(&self) -> String {
        let base = self.base_url.trim_end_matches('/');
        let ws_base = if let Some(rest) = base.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = base.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            format!("ws://{base}")
        };
        format!("{ws_base}/ws?token={}", pct_encode_q(&self.token))
    }
}

fn pct_encode_q(s: &str) -> String {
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

#[derive(Clone)]
pub struct ClusterRegistry {
    peers: Arc<Mutex<HashMap<String, PeerEntry>>>,
    http: reqwest::Client,
}

impl ClusterRegistry {
    pub fn new(initial_peers: Vec<PeerNodeConfig>, _default_token: &str) -> Self {
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(4))
            .build()
            .expect("build cluster reqwest client");
        let mut map = HashMap::new();
        let now = unix_now();
        for p in initial_peers {
            if p.node_ip.trim().is_empty() || p.base_url.trim().is_empty() {
                continue;
            }
            // Never silently fall back to the hub's own master token for a persisted peer
            // saved without credentials; CLI `--peer` specs opt in explicitly via `parse_peer_spec`.
            let tok = p.token.trim().to_string();
            let lbl = if p.label.trim().is_empty() {
                p.node_ip.clone()
            } else {
                p.label.clone()
            };
            map.insert(
                p.node_ip.clone(),
                PeerEntry {
                    node_ip: p.node_ip,
                    hostname: lbl.clone(),
                    label: lbl,
                    base_url: p.base_url.trim_end_matches('/').to_string(),
                    token: tok,
                    version: String::new(),
                    sessions: 0,
                    last_seen: now,
                    static_peer: true,
                    host_id: None,
                    node_id: None,
                },
            );
        }
        Self {
            peers: Arc::new(Mutex::new(map)),
            http,
        }
    }

    pub fn upsert_peer(&self, entry: PeerEntry) {
        let mut g = self.peers.lock().unwrap();
        g.insert(entry.node_ip.clone(), entry);
    }

    pub fn remove_peer(&self, node_ip: &str) -> bool {
        self.peers.lock().unwrap().remove(node_ip).is_some()
    }

    pub fn get_peer(&self, node_ip: &str) -> Option<PeerEntry> {
        self.peers.lock().unwrap().get(node_ip).cloned()
    }

    pub fn list_peers(&self) -> Vec<PeerEntry> {
        let mut out: Vec<_> = self.peers.lock().unwrap().values().cloned().collect();
        out.sort_by(|a, b| a.node_ip.cmp(&b.node_ip));
        out
    }

    /// Reap expired dynamic (`--join`) peers that have not heartbeated within `ttl_secs`.
    pub fn reap_stale_dynamic_peers(&self, now: u64, ttl_secs: u64) {
        self.peers
            .lock()
            .unwrap()
            .retain(|_, p| p.static_peer || now.saturating_sub(p.last_seen) <= ttl_secs);
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// Parse `--peer` CLI spec: `http://peer-host:8298` or `label=http://peer-host:8298?token=...`.
    pub fn parse_peer_spec(raw: &str, default_token: &str) -> Option<PeerNodeConfig> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let (explicit_label, rest) = if let Some((l, r)) = trimmed.split_once("=http") {
            (Some(l.trim().to_string()), format!("http{r}"))
        } else {
            (None, trimmed.to_string())
        };
        let (base_part, query_part) = match rest.split_once('?') {
            Some((b, q)) => (b, Some(q)),
            None => (rest.as_str(), None),
        };
        let mut token = default_token.to_string();
        if let Some(q) = query_part {
            for kv in q.split('&') {
                if let Some((k, v)) = kv.split_once('=') {
                    if k == "token" && !v.is_empty() {
                        token = v.to_string();
                    }
                }
            }
        }
        let after_scheme = base_part
            .strip_prefix("https://")
            .or_else(|| base_part.strip_prefix("http://"))?;
        let host_port = after_scheme.split('/').next()?;
        let node_ip = host_port.split(':').next()?.trim().to_string();
        if node_ip.is_empty() {
            return None;
        }
        Some(PeerNodeConfig {
            node_ip: node_ip.clone(),
            base_url: base_part.trim_end_matches('/').to_string(),
            token,
            label: explicit_label.unwrap_or(node_ip),
        })
    }

    /// Forward a GET request transparently to a remote peer node.
    /// Strips any `node_ip` query parameter so the destination peer handles the
    /// request locally even when registered under a NAT/hostname/loopback IP,
    /// preventing both false 404s and multi-hop proxy loops.
    pub async fn proxy_get(&self, peer: &PeerEntry, path_and_query: &str) -> (StatusCode, Json<Value>) {
        let stripped = strip_node_ip_from_path(path_and_query);
        let url = format!("{}{}", peer.base_url, stripped);
        let mut rb = self.http.get(&url);
        if !peer.token.is_empty() {
            rb = rb.bearer_auth(&peer.token);
        }
        match rb.send().await {
            Ok(resp) => {
                let code = StatusCode::from_u16(resp.status().as_u16())
                    .unwrap_or(StatusCode::BAD_GATEWAY);
                let body = resp
                    .json::<Value>()
                    .await
                    .unwrap_or_else(|e| json!({ "ok": false, "error": format!("peer decode error: {e}") }));
                (code, Json(body))
            }
            Err(e) => (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "error": format!("peer {} unreachable: {e}", peer.node_ip) })),
            ),
        }
    }

    /// Forward a JSON POST request transparently to a remote peer node.
    /// Strips top-level `node_ip` from the forwarded body and query so the
    /// destination peer executes locally without re-resolving or looping.
    pub async fn proxy_post(
        &self,
        peer: &PeerEntry,
        path_and_query: &str,
        body: &Value,
    ) -> (StatusCode, Json<Value>) {
        let stripped = strip_node_ip_from_path(path_and_query);
        let url = format!("{}{}", peer.base_url, stripped);
        let mut forwarded_body = body.clone();
        if let Some(obj) = forwarded_body.as_object_mut() {
            obj.remove("node_ip");
        }
        let mut rb = self.http.post(&url).json(&forwarded_body);
        if !peer.token.is_empty() {
            rb = rb.bearer_auth(&peer.token);
        }
        match rb.send().await {
            Ok(resp) => {
                let code = StatusCode::from_u16(resp.status().as_u16())
                    .unwrap_or(StatusCode::BAD_GATEWAY);
                let val = resp
                    .json::<Value>()
                    .await
                    .unwrap_or_else(|e| json!({ "ok": false, "error": format!("peer decode error: {e}") }));
                (code, Json(val))
            }
            Err(e) => (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "error": format!("peer {} unreachable: {e}", peer.node_ip) })),
            ),
        }
    }

    /// Forward a DELETE request transparently to a remote peer node.
    pub async fn proxy_delete(&self, peer: &PeerEntry, path_and_query: &str) -> (StatusCode, Json<Value>) {
        let stripped = strip_node_ip_from_path(path_and_query);
        let url = format!("{}{}", peer.base_url, stripped);
        let mut rb = self.http.delete(&url);
        if !peer.token.is_empty() {
            rb = rb.bearer_auth(&peer.token);
        }
        match rb.send().await {
            Ok(resp) => {
                let code = StatusCode::from_u16(resp.status().as_u16())
                    .unwrap_or(StatusCode::BAD_GATEWAY);
                let val = resp
                    .json::<Value>()
                    .await
                    .unwrap_or_else(|e| json!({ "ok": false, "error": format!("peer decode error: {e}") }));
                (code, Json(val))
            }
            Err(e) => (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "error": format!("peer {} unreachable: {e}", peer.node_ip) })),
            ),
        }
    }

    /// Forward raw binary upload body transparently to a remote peer node.
    pub async fn proxy_raw_post(
        &self,
        peer: &PeerEntry,
        path_and_query: &str,
        content_type: &str,
        body: Vec<u8>,
    ) -> (StatusCode, Json<Value>) {
        let stripped = strip_node_ip_from_path(path_and_query);
        let url = format!("{}{}", peer.base_url, stripped);
        let mut rb = self
            .http
            .post(&url)
            .header(reqwest::header::CONTENT_TYPE, content_type)
            .body(body);
        if !peer.token.is_empty() {
            rb = rb.bearer_auth(&peer.token);
        }
        match rb.send().await {
            Ok(resp) => {
                let code = StatusCode::from_u16(resp.status().as_u16())
                    .unwrap_or(StatusCode::BAD_GATEWAY);
                let val = resp
                    .json::<Value>()
                    .await
                    .unwrap_or_else(|e| json!({ "ok": false, "error": format!("peer decode error: {e}") }));
                (code, Json(val))
            }
            Err(e) => (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "error": format!("peer {} unreachable: {e}", peer.node_ip) })),
            ),
        }
    }
}

/// Remove `node_ip` query parameters (including percent-encoded key variants) from
/// a proxied path+query string so the destination peer handles the request locally
/// instead of re-resolving or looping.
fn strip_node_ip_from_path(path_and_query: &str) -> String {
    let Some((path, query)) = path_and_query.split_once('?') else {
        return path_and_query.to_string();
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| {
            if pair.is_empty() {
                return false;
            }
            let raw_k = pair.split_once('=').map(|(k, _)| k).unwrap_or(pair);
            let decoded_k = kore_proto::endpoint::parse_query_pairs(&format!("{raw_k}="))
                .into_iter()
                .next()
                .map(|(k, _)| k)
                .unwrap_or_else(|| raw_k.to_string());
            decoded_k != "node_ip"
        })
        .collect();
    if kept.is_empty() {
        path.to_string()
    } else {
        format!("{path}?{}", kept.join("&"))
    }
}

/// Spawn periodic auto-join heartbeat task from a leaf/peer daemon to a hub daemon (`--join URL`).
#[allow(clippy::too_many_arguments)]
pub fn spawn_hub_join_task(
    hub_url: String,
    token: String,
    self_ip: String,
    hostname: String,
    label: String,
    bind_port: u16,
    tls_enabled: bool,
    host_id: String,
    node_id: String,
    pty: Arc<kore_pty::PtyManager>,
) {
    tokio::spawn(async move {
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .expect("join reqwest client");
        let url = format!("{}/api/v2/peers/register", hub_url.trim_end_matches('/'));
        let scheme = if tls_enabled { "https" } else { "http" };
        let self_base = format!("{scheme}://{self_ip}:{bind_port}");
        let mut tick = tokio::time::interval(Duration::from_secs(10));
        loop {
            tick.tick().await;
            let blocks = pty.list_blocks().len();
            let payload = json!({
                "node_ip": self_ip,
                "hostname": hostname,
                "label": label,
                "base_url": self_base,
                "token": token,
                "host_id": host_id,
                "node_id": node_id,
                "version": kore_proto::APP_VERSION,
                "sessions": blocks,
            });
            match http.post(&url).bearer_auth(&token).json(&payload).send().await {
                Ok(r) if r.status().is_success() => {
                    info!(hub = %hub_url, node_ip = %self_ip, "cluster join heartbeat ok");
                }
                Ok(r) => {
                    warn!(hub = %hub_url, status = %r.status(), "cluster join heartbeat rejected");
                }
                Err(e) => {
                    warn!(hub = %hub_url, error = %e, "cluster join heartbeat failed");
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::strip_node_ip_from_path;

    #[test]
    fn strip_node_ip_removes_only_node_ip_query_param() {
        assert_eq!(strip_node_ip_from_path("/api/v2/blocks"), "/api/v2/blocks");
        assert_eq!(
            strip_node_ip_from_path("/api/v2/blocks/b1?node_ip=127.0.0.1"),
            "/api/v2/blocks/b1"
        );
        assert_eq!(
            strip_node_ip_from_path("/api/v2/fs/list?path=%2Ftmp&node_ip=10.0.0.2&limit=50"),
            "/api/v2/fs/list?path=%2Ftmp&limit=50"
        );
    }
}
