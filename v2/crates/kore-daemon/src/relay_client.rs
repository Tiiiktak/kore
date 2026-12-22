//! Dynamically controllable outbound persistent WebSocket connector to `kore-relay`.
//!
//! Managed via `RelayController` inside `DaemonState` so `POST /api/v2/remote/start`
//! and `POST /api/v2/remote/stop` start/stop the live tunnel at runtime while:
//! - every tunneled WS client is authenticated against the daemon's real per-host
//!   `authenticate_request` (master token, paired client tokens, or share links) and runs
//!   through the exact same unified WS v2 `run_ws_session` + 4-tier outbox
//! - every tunneled HTTP RPC (`OP_HTTP_REQ`) is executed against the daemon's real Axum
//!   router with `IsLocalUds(false)` so CLI & Web RPCs work end-to-end with per-host auth
//! - optional `--fp` / `?fp=sha256:...` TLS certificate/SPKI pinning secures `wss://` relays

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Uri};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use kore_proto::endpoint::{parse_query_pairs, TlsPin};
use kore_relay::router::{
    decode_tunnel_msg, encode_tunnel_msg, ClientCloseMeta, ClientOpenMeta, TunnelHttpRequest,
    TunnelHttpResponse, OP_CLIENT_BIN, OP_CLIENT_CLOSE, OP_CLIENT_OPEN, OP_CLIENT_TEXT,
    OP_DAEMON_BIN, OP_DAEMON_TEXT, OP_HTTP_REQ, OP_HTTP_RESP,
};
use serde::Serialize;
use tokio::sync::{mpsc, Semaphore};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;
use tower::ServiceExt as _;
use tracing::{info, warn};

use crate::auth::authenticate_request;
use crate::server::{build_router, DaemonState, IsLocalUds};
use crate::ws::outbox::{PriorityOutbox, WsFrame};
use crate::ws::session::run_ws_session_bounded;

const RELAY_PING_INTERVAL: Duration = Duration::from_secs(25);
/// Keep raw tunneled HTTP response <= 2.5 MiB so base64 (~3.33 MiB) + JSON envelope
/// always fits safely under the 4 MiB relay WebSocket frame limit.
const MAX_TUNNEL_RESP_BYTES: usize = 2_500_000;
const RELAY_OUTBOUND_CH_CAP: usize = 512;
const RELAY_CLIENT_INBOUND_CH_CAP: usize = 512;
const MAX_CONCURRENT_TUNNEL_HTTP: usize = 64;

#[derive(Debug, Clone, Serialize)]
pub struct RelayStatus {
    pub running: bool,
    pub connected: bool,
    pub relay_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_fingerprint: Option<String>,
}

pub struct RelayController {
    relay_url: Option<String>,
    relay_token: Option<String>,
    relay_tls_fp: Option<String>,
    connected: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl RelayController {
    pub fn new(relay_url: Option<String>, relay_token: Option<String>) -> Self {
        Self {
            relay_url: relay_url.filter(|s| !s.trim().is_empty()),
            relay_token: relay_token.filter(|s| !s.trim().is_empty()),
            relay_tls_fp: None,
            connected: Arc::new(AtomicBool::new(false)),
            handle: None,
        }
    }

    pub fn with_tls_fp(mut self, fp: Option<String>) -> Self {
        self.relay_tls_fp = fp.filter(|s| !s.trim().is_empty());
        self
    }

    pub fn set_config(&mut self, relay_url: Option<String>, relay_token: Option<String>) {
        if let Some(u) = relay_url {
            let t = u.trim().to_string();
            self.relay_url = if t.is_empty() { None } else { Some(t) };
        }
        if let Some(tok) = relay_token {
            let t = tok.trim().to_string();
            self.relay_token = if t.is_empty() { None } else { Some(t) };
        }
    }

    pub fn set_tls_fp(&mut self, fp: Option<String>) {
        self.relay_tls_fp = fp.filter(|s| !s.trim().is_empty());
    }

    pub fn start(
        &mut self,
        state: DaemonState,
        url_override: Option<String>,
        token_override: Option<String>,
    ) -> Result<(), String> {
        self.set_config(url_override, token_override);
        let Some(url) = self.relay_url.clone() else {
            return Err("relay_url is not configured".into());
        };
        let tok = self
            .relay_token
            .clone()
            .unwrap_or_else(|| state.token.clone());
        let fp = self.relay_tls_fp.clone();
        // Validate relay URL and optional TLS pin synchronously so invalid configs fail fast.
        parse_relay_url_and_pin(&url, fp.as_deref())?;

        self.stop();
        let connected = Arc::clone(&self.connected);
        let handle = spawn_relay_task_with_fp(state, url, tok, fp, connected);
        self.handle = Some(handle);
        Ok(())
    }

    pub fn stop(&mut self) {
        if let Some(h) = self.handle.take() {
            h.abort();
        }
        self.connected.store(false, Ordering::Relaxed);
    }

    pub fn status(&self) -> RelayStatus {
        let running = self.handle.as_ref().is_some_and(|h| !h.is_finished());
        RelayStatus {
            running,
            connected: running && self.connected.load(Ordering::Relaxed),
            relay_url: self.relay_url.clone().unwrap_or_default(),
            tls_fingerprint: self.relay_tls_fp.clone(),
        }
    }
}

struct ConnectedGuard(Arc<AtomicBool>);
impl Drop for ConnectedGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

fn pct_encode(s: &str) -> String {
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

/// Extract optional `?fp=...` / `?tls_fingerprint=...` from a relay URL and normalize the WS base.
/// Fails closed if an explicit fingerprint is malformed (never silently downgrades to unpinned TLS).
fn parse_relay_url_and_pin(
    raw_url: &str,
    fp_override: Option<&str>,
) -> Result<(String, Option<TlsPin>), String> {
    let trimmed = raw_url.trim();
    let (without_query, query_opt) = match trimmed.split_once('?') {
        Some((base, q)) => (base, Some(q)),
        None => (trimmed, None),
    };
    let mut embedded_fp: Option<String> = None;
    if let Some(q) = query_opt {
        for (k, v) in parse_query_pairs(q) {
            if matches!(k.as_str(), "fp" | "tls_fingerprint") && !v.trim().is_empty() {
                embedded_fp = Some(v);
            }
        }
    }
    let effective_fp = fp_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or(embedded_fp);
    let pin = match effective_fp.as_deref() {
        Some(s) => Some(TlsPin::parse(s).map_err(|e| format!("invalid relay TLS fingerprint {s:?}: {e}"))?),
        None => None,
    };

    let base = without_query.trim_end_matches('/');
    let ws_base = if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}")
    } else if let Some(rest) = base.strip_prefix("relay+tls://") {
        format!("wss://{}", rest.split('/').next().unwrap_or(rest))
    } else if let Some(rest) = base.strip_prefix("relay://") {
        format!("ws://{}", rest.split('/').next().unwrap_or(rest))
    } else {
        base.to_string()
    };
    if pin.is_some() && !ws_base.starts_with("wss://") {
        return Err(format!(
            "relay TLS fingerprint requires https://, wss://, or relay+tls:// (got {ws_base:?})"
        ));
    }
    Ok((ws_base, pin))
}

/// Spawn a resilient background task maintaining an outbound WS/WSS tunnel to `relay_url`.
pub fn spawn_relay_task(
    state: DaemonState,
    relay_url: String,
    relay_token: String,
    connected: Arc<AtomicBool>,
) -> JoinHandle<()> {
    spawn_relay_task_with_fp(state, relay_url, relay_token, None, connected)
}

/// Spawn a resilient background task maintaining an outbound WS/WSS tunnel with optional TLS pinning.
pub fn spawn_relay_task_with_fp(
    state: DaemonState,
    relay_url: String,
    relay_token: String,
    relay_tls_fp: Option<String>,
    connected: Arc<AtomicBool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let _guard = ConnectedGuard(Arc::clone(&connected));
        let mut backoff = Duration::from_secs(1);
        loop {
            let (ws_base, pin) = match parse_relay_url_and_pin(&relay_url, relay_tls_fp.as_deref()) {
                Ok(v) => v,
                Err(e) => {
                    warn!(relay = %relay_url, error = %e, "refusing unpinned relay connect due to invalid TLS fingerprint");
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(15));
                    continue;
                }
            };
            let url = format!(
                "{ws_base}/ws/host?host_id={}&label={}&node_id={}",
                pct_encode(&state.host_id),
                pct_encode(&state.label),
                pct_encode(&state.identity.node_id.0),
            );
            let mut ws_req = match url.into_client_request() {
                Ok(r) => r,
                Err(e) => {
                    warn!(relay = %ws_base, error = %e, "invalid relay websocket request");
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(15));
                    continue;
                }
            };
            if !relay_token.is_empty() {
                if let Ok(hv) = HeaderValue::from_str(&format!("Bearer {relay_token}")) {
                    ws_req.headers_mut().insert(axum::http::header::AUTHORIZATION, hv);
                }
            }
            let connector = match pin {
                Some(p) => match crate::tls::build_pinned_ws_connector(p) {
                    Ok(c) => Some(c),
                    Err(e) => {
                        warn!(relay = %ws_base, error = %e, "failed to build pinned relay TLS connector");
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(Duration::from_secs(15));
                        continue;
                    }
                },
                None => None,
            };
            match tokio_tungstenite::connect_async_tls_with_config(
                ws_req,
                None,
                false,
                connector,
            )
            .await
            {
                Ok((ws_stream, _)) => {
                    info!(relay = %ws_base, host_id = %state.host_id, pinned = pin.is_some(), "connected outbound tunnel to kore-relay");
                    connected.store(true, Ordering::Relaxed);
                    backoff = Duration::from_secs(1);
                    pump_relay_tunnel(state.clone(), ws_stream).await;
                    connected.store(false, Ordering::Relaxed);
                    warn!(relay = %ws_base, "relay tunnel disconnected; reconnecting");
                }
                Err(e) => {
                    connected.store(false, Ordering::Relaxed);
                    warn!(relay = %ws_base, error = %e, "relay connect failed; retrying in {:?}", backoff);
                }
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(15));
        }
    })
}

enum OutboundMsg {
    Frame(Bytes),
    Pong(Vec<u8>),
}

async fn pump_relay_tunnel<S>(state: DaemonState, ws_stream: tokio_tungstenite::WebSocketStream<S>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut sink, mut stream) = ws_stream.split();
    let (tunnel_out_tx, mut tunnel_out_rx) = mpsc::channel::<OutboundMsg>(RELAY_OUTBOUND_CH_CAP);
    // Dedicated high-priority control channel for OP_CLIENT_CLOSE, OP_HTTP_RESP(503), and Pong
    // so backpressure on terminal output never drops close/rejection control frames.
    let (ctrl_tx, mut ctrl_rx) = mpsc::channel::<OutboundMsg>(256);
    // Build the Axum Router ONCE per tunnel connection instead of rebuilding it on every HTTP RPC.
    let http_router = build_router(state.clone());
    let http_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_TUNNEL_HTTP));

    let writer = tokio::spawn(async move {
        let mut ping_tick = tokio::time::interval(RELAY_PING_INTERVAL);
        ping_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ping_tick.tick().await;
        loop {
            tokio::select! {
                biased;
                ctrl = ctrl_rx.recv() => {
                    let Some(item) = ctrl else { break };
                    let msg = match item {
                        OutboundMsg::Frame(b) => Message::Binary(b.to_vec()),
                        OutboundMsg::Pong(p) => Message::Pong(p),
                    };
                    if sink.send(msg).await.is_err() {
                        break;
                    }
                }
                _ = ping_tick.tick() => {
                    if sink.send(Message::Ping(Vec::new())).await.is_err() {
                        break;
                    }
                }
                out = tunnel_out_rx.recv() => {
                    let Some(item) = out else { break };
                    let msg = match item {
                        OutboundMsg::Frame(b) => Message::Binary(b.to_vec()),
                        OutboundMsg::Pong(p) => Message::Pong(p),
                    };
                    if sink.send(msg).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    let mut clients: HashMap<u32, mpsc::Sender<WsFrame>> = HashMap::new();

    while let Some(Ok(msg)) = stream.next().await {
        match msg {
            Message::Binary(raw) => {
                let Some((op, conn_id, payload)) = decode_tunnel_msg(&raw) else {
                    continue;
                };
                match op {
                    OP_CLIENT_OPEN => {
                        let open_meta = if payload.is_empty() {
                            ClientOpenMeta::default()
                        } else {
                            serde_json::from_slice::<ClientOpenMeta>(payload).unwrap_or_default()
                        };
                        let mut headers = HeaderMap::new();
                        if let Some(ref auth_hdr) = open_meta.authorization {
                            if let Ok(hv) = HeaderValue::from_str(auth_hdr) {
                                headers.insert(axum::http::header::AUTHORIZATION, hv);
                            }
                        }
                        let mut auth = match authenticate_request(
                            &state,
                            &headers,
                            IsLocalUds(false),
                            None,
                            open_meta.query_token.as_deref(),
                        ) {
                            Ok(a) => a,
                            Err(_) => {
                                let close_pl = serde_json::to_vec(&ClientCloseMeta {
                                    code: 4401,
                                    reason: "unauthorized".into(),
                                })
                                .unwrap_or_default();
                                let _ = ctrl_tx
                                    .send(OutboundMsg::Frame(encode_tunnel_msg(
                                        OP_CLIENT_CLOSE,
                                        conn_id,
                                        &close_pl,
                                    )))
                                    .await;
                                continue;
                            }
                        };
                        auth.principal.transport = "relay".into();

                        let (in_tx, in_rx) = mpsc::channel::<WsFrame>(RELAY_CLIENT_INBOUND_CH_CAP);
                        let (outbox, mut out_rx) = PriorityOutbox::new();
                        clients.insert(conn_id, in_tx);

                        let st_clone = state.clone();
                        let t_tx = tunnel_out_tx.clone();
                        tokio::spawn(async move {
                            while let Some(frame) = out_rx.recv().await {
                                let encoded = match frame {
                                    WsFrame::Text(s) => {
                                        encode_tunnel_msg(OP_DAEMON_TEXT, conn_id, s.as_bytes())
                                    }
                                    WsFrame::Binary(b) => {
                                        encode_tunnel_msg(OP_DAEMON_BIN, conn_id, &b)
                                    }
                                    WsFrame::Close { code, reason } => {
                                        let pl = serde_json::to_vec(&ClientCloseMeta {
                                            code,
                                            reason,
                                        })
                                        .unwrap_or_default();
                                        let _ = t_tx
                                            .send(OutboundMsg::Frame(encode_tunnel_msg(
                                                OP_CLIENT_CLOSE,
                                                conn_id,
                                                &pl,
                                            )))
                                            .await;
                                        break;
                                    }
                                };
                                if t_tx.send(OutboundMsg::Frame(encoded)).await.is_err() {
                                    break;
                                }
                            }
                        });

                        tokio::spawn(async move {
                            run_ws_session_bounded(st_clone, auth, in_rx, outbox).await;
                        });
                    }
                    OP_CLIENT_CLOSE => {
                        clients.remove(&conn_id);
                    }
                    OP_CLIENT_TEXT => {
                        if let Some(tx) = clients.get(&conn_id) {
                            if tx
                                .try_send(WsFrame::Text(
                                    String::from_utf8_lossy(payload).to_string(),
                                ))
                                .is_err()
                            {
                                clients.remove(&conn_id);
                                let close_pl = serde_json::to_vec(&ClientCloseMeta {
                                    code: 1008,
                                    reason: "inbound queue overflow".into(),
                                })
                                .unwrap_or_default();
                                let _ = ctrl_tx
                                    .send(OutboundMsg::Frame(encode_tunnel_msg(
                                        OP_CLIENT_CLOSE,
                                        conn_id,
                                        &close_pl,
                                    )))
                                    .await;
                            }
                        } else {
                            let close_pl = serde_json::to_vec(&ClientCloseMeta {
                                code: 1008,
                                reason: "unknown client session".into(),
                            })
                            .unwrap_or_default();
                            let _ = ctrl_tx
                                .try_send(OutboundMsg::Frame(encode_tunnel_msg(
                                    OP_CLIENT_CLOSE,
                                    conn_id,
                                    &close_pl,
                                )));
                        }
                    }
                    OP_CLIENT_BIN => {
                        if let Some(tx) = clients.get(&conn_id) {
                            if tx
                                .try_send(WsFrame::Binary(Bytes::copy_from_slice(payload)))
                                .is_err()
                            {
                                clients.remove(&conn_id);
                                let close_pl = serde_json::to_vec(&ClientCloseMeta {
                                    code: 1008,
                                    reason: "inbound queue overflow".into(),
                                })
                                .unwrap_or_default();
                                let _ = ctrl_tx
                                    .send(OutboundMsg::Frame(encode_tunnel_msg(
                                        OP_CLIENT_CLOSE,
                                        conn_id,
                                        &close_pl,
                                    )))
                                    .await;
                            }
                        } else {
                            let close_pl = serde_json::to_vec(&ClientCloseMeta {
                                code: 1008,
                                reason: "unknown client session".into(),
                            })
                            .unwrap_or_default();
                            let _ = ctrl_tx
                                .try_send(OutboundMsg::Frame(encode_tunnel_msg(
                                    OP_CLIENT_CLOSE,
                                    conn_id,
                                    &close_pl,
                                )));
                        }
                    }
                    OP_HTTP_REQ => {
                        let req_id = conn_id;
                        let Ok(treq) = serde_json::from_slice::<TunnelHttpRequest>(payload) else {
                            continue;
                        };
                        let Ok(permit) = Arc::clone(&http_sem).try_acquire_owned() else {
                            let busy = TunnelHttpResponse {
                                status: 503,
                                headers: vec![("content-type".into(), "application/json".into())],
                                body_b64: B64.encode(br#"{"ok":false,"error":"relay HTTP concurrency limit exceeded"}"#),
                            };
                            if let Ok(pl) = serde_json::to_vec(&busy) {
                                let _ = ctrl_tx
                                    .send(OutboundMsg::Frame(encode_tunnel_msg(
                                        OP_HTTP_RESP,
                                        req_id,
                                        &pl,
                                    )))
                                    .await;
                            }
                            continue;
                        };
                        let router_clone = http_router.clone();
                        let t_tx = tunnel_out_tx.clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            let tresp = execute_tunneled_http(router_clone, treq).await;
                            let pl = match serde_json::to_vec(&tresp) {
                                Ok(p) if p.len() + 5 <= 4 * 1024 * 1024 => p,
                                _ => serde_json::to_vec(&TunnelHttpResponse {
                                    status: 502,
                                    headers: vec![("content-type".into(), "application/json".into())],
                                    body_b64: B64.encode(br#"{"ok":false,"error":"tunneled HTTP response exceeded relay WS frame limit"}"#),
                                })
                                .unwrap_or_default(),
                            };
                            if !pl.is_empty() {
                                let _ = t_tx
                                    .send(OutboundMsg::Frame(encode_tunnel_msg(
                                        OP_HTTP_RESP,
                                        req_id,
                                        &pl,
                                    )))
                                    .await;
                            }
                        });
                    }
                    _ => {}
                }
            }
            Message::Ping(p) => {
                let _ = ctrl_tx.try_send(OutboundMsg::Pong(p));
            }
            Message::Pong(_) => {}
            Message::Close(_) => break,
            _ => {}
        }
    }

    clients.clear();
    writer.abort();
}

async fn execute_tunneled_http(
    app: axum::Router,
    treq: TunnelHttpRequest,
) -> TunnelHttpResponse {
    let method = match Method::from_bytes(treq.method.as_bytes()) {
        Ok(m) => m,
        Err(_) => {
            return TunnelHttpResponse {
                status: 400,
                headers: vec![("content-type".into(), "application/json".into())],
                body_b64: B64.encode(br#"{"ok":false,"error":"invalid HTTP method"}"#),
            };
        }
    };
    let uri: Uri = match treq.path_and_query.parse() {
        Ok(u) => u,
        Err(_) => {
            return TunnelHttpResponse {
                status: 400,
                headers: vec![("content-type".into(), "application/json".into())],
                body_b64: B64.encode(br#"{"ok":false,"error":"invalid request URI"}"#),
            };
        }
    };
    let body_bytes = if treq.body_b64.is_empty() {
        Vec::new()
    } else {
        match B64.decode(treq.body_b64.as_bytes()) {
            Ok(b) => b,
            Err(_) => {
                return TunnelHttpResponse {
                    status: 400,
                    headers: vec![("content-type".into(), "application/json".into())],
                    body_b64: B64.encode(br#"{"ok":false,"error":"invalid base64 body"}"#),
                };
            }
        }
    };

    let mut builder = Request::builder().method(method).uri(uri);
    for (k, v) in treq.headers {
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(&v),
        ) {
            builder = builder.header(hn, hv);
        }
    }
    let mut req = match builder.body(Body::from(body_bytes)) {
        Ok(r) => r,
        Err(_) => {
            return TunnelHttpResponse {
                status: 500,
                headers: Vec::new(),
                body_b64: String::new(),
            };
        }
    };
    // Explicitly enforce non-local-UDS auth on every tunneled HTTP RPC.
    req.extensions_mut().insert(IsLocalUds(false));

    match app.oneshot(req).await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let mut headers = Vec::new();
            for (k, v) in resp.headers() {
                if let Ok(val) = v.to_str() {
                    headers.push((k.as_str().to_string(), val.to_string()));
                }
            }
            let body = match axum::body::to_bytes(resp.into_body(), MAX_TUNNEL_RESP_BYTES).await {
                Ok(b) => b,
                Err(_) => {
                    return TunnelHttpResponse {
                        status: 502,
                        headers: vec![("content-type".into(), "application/json".into())],
                        body_b64: B64.encode(
                            br#"{"ok":false,"error":"tunneled HTTP response exceeds 2.5 MiB relay limit"}"#,
                        ),
                    };
                }
            };
            TunnelHttpResponse {
                status,
                headers,
                body_b64: if body.is_empty() {
                    String::new()
                } else {
                    B64.encode(&body)
                },
            }
        }
        Err(_) => TunnelHttpResponse {
            status: 502,
            headers: vec![("content-type".into(), "application/json".into())],
            body_b64: B64.encode(br#"{"ok":false,"error":"daemon dispatch failed"}"#),
        },
    }
}
