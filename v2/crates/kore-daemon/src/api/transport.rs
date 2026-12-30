//! HTTP fallback transport for the v2.1 multiplexed session protocol.
//!
//! Lets browsers/WebViews without WebSocket drive the exact same session driver
//! (`run_ws_session_bounded` + `PriorityOutbox`) as `/ws`, replacing only the
//! transport with four REST endpoints:
//!
//! - `POST /api/v2/transport/open`  — create a session from a `hello` frame.
//! - `POST /api/v2/transport/send`  — enqueue inbound text/binary frames.
//! - `GET  /api/v2/transport/poll`  — long-poll a bounded batch of outbound frames.
//! - `POST /api/v2/transport/close` — tear the session down.
//!
//! Every session is bound to the authenticated `PrincipalIdentity`; cross-principal
//! access (or unknown `sid`) is reported as 404 to avoid leaking session existence.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Bytes as AxumBytes;
use axum::extract::{DefaultBodyLimit, Extension, Query, State};
use axum::http::{header::CACHE_CONTROL, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use bytes::Bytes;
use kore_proto::object_model::{close_code, PrincipalIdentity};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{mpsc, Notify};

use crate::auth::{authenticate_request, AuthContext, UdsPeerCred};
use crate::server::{DaemonState, IsLocalUds};
use crate::ws::outbox::{
    OutboxReceiver, PriorityOutbox, WsFrame, BACKLOG_EXCEEDED_REASON,
};
use crate::ws::session::run_ws_session_bounded;

/// Maximum concurrent HTTP transport sessions.
pub const MAX_SESSIONS: usize = 64;
/// Maximum `open` request body (a `hello` JSON frame).
pub const MAX_OPEN_BODY_BYTES: usize = 64 * 1024;
/// Maximum `send` request body.
pub const MAX_SEND_BODY_BYTES: usize = 8 * 1024 * 1024;
/// Maximum inbound frames per `send` request.
pub const MAX_SEND_FRAMES: usize = 512;
/// Bounded inbound channel capacity (same as `/ws`).
const INBOUND_CAPACITY: usize = 512;
/// Maximum bytes buffered in a session's outbound HTTP queue. Overflow closes
/// the session with `1008` and `BACKLOG_EXCEEDED_REASON`, matching `/ws`.
pub const MAX_QUEUED_BYTES: usize = 32 * 1024 * 1024;
/// Defaults / clamps for `poll`.
const POLL_DEFAULT_WAIT_MS: u64 = 20_000;
const POLL_MAX_WAIT_MS: u64 = 25_000;
const POLL_DEFAULT_MAX_FRAMES: u64 = 128;
const POLL_MIN_FRAMES: u64 = 1;
const POLL_MAX_FRAMES: u64 = 512;
const POLL_DEFAULT_MAX_BYTES: u64 = 2_097_152;
const POLL_MIN_BYTES: u64 = 1024;
const POLL_MAX_BYTES: u64 = 8_388_608;
/// Timeout for enqueueing a single inbound frame into the session channel.
const SEND_TIMEOUT: Duration = Duration::from_secs(5);
/// Finished sessions are reaped after this grace period.
const FINISHED_TTL: Duration = Duration::from_secs(30);

/// Outbound frame queued for HTTP polling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutFrame {
    Text(String),
    Bin(Bytes),
    Close { code: u16, reason: String },
}

impl OutFrame {
    pub fn byte_len(&self) -> usize {
        match self {
            OutFrame::Text(s) => s.len(),
            OutFrame::Bin(b) => b.len(),
            OutFrame::Close { reason, .. } => 2 + reason.len(),
        }
    }

    pub fn to_json(&self) -> Value {
        match self {
            OutFrame::Text(s) => json!({ "t": "text", "d": s }),
            OutFrame::Bin(b) => json!({ "t": "bin", "d": B64.encode(b) }),
            OutFrame::Close { code, reason } => {
                json!({ "t": "close", "code": code, "reason": reason })
            }
        }
    }
}

struct OutQueue {
    frames: VecDeque<OutFrame>,
    bytes: usize,
    finished: bool,
}

/// One HTTP transport session: inbound channel + outbound FIFO queue + wakeup.
pub struct HttpTransportSession {
    identity: PrincipalIdentity,
    in_tx: Mutex<Option<mpsc::Sender<WsFrame>>>,
    queue: Mutex<OutQueue>,
    max_queued_bytes: usize,
    notify: Notify,
    last_seen: Mutex<Instant>,
    finished_at: Mutex<Option<Instant>>,
}

impl HttpTransportSession {
    fn new(identity: PrincipalIdentity, in_tx: mpsc::Sender<WsFrame>) -> Self {
        Self::with_queue_limit(identity, in_tx, MAX_QUEUED_BYTES)
    }

    fn with_queue_limit(
        identity: PrincipalIdentity,
        in_tx: mpsc::Sender<WsFrame>,
        max_queued_bytes: usize,
    ) -> Self {
        Self {
            identity,
            in_tx: Mutex::new(Some(in_tx)),
            queue: Mutex::new(OutQueue {
                frames: VecDeque::new(),
                bytes: 0,
                finished: false,
            }),
            max_queued_bytes,
            notify: Notify::new(),
            last_seen: Mutex::new(Instant::now()),
            finished_at: Mutex::new(None),
        }
    }

    pub fn matches_identity(&self, identity: &PrincipalIdentity) -> bool {
        &self.identity == identity
    }

    pub fn touch(&self) {
        *self.last_seen.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }

    fn last_seen(&self) -> Instant {
        *self.last_seen.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn finished_at(&self) -> Option<Instant> {
        *self.finished_at.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn is_finished(&self) -> bool {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .finished
    }

    fn wake(&self) {
        // `notify_one` stores a permit when no waiter is registered (so a poller
        // that checks the queue then waits can never miss this wakeup); `notify_waiters`
        // additionally wakes every concurrent waiter.
        self.notify.notify_one();
        self.notify.notify_waiters();
    }

    fn sender(&self) -> Option<mpsc::Sender<WsFrame>> {
        self.in_tx.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Mark the session finished, drop the inbound sender (ending the session
    /// task -> cleanup -> `on_disconnect`), and wake pollers.
    pub fn finish(&self) {
        {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.finished = true;
        }
        self.mark_finished();
    }

    fn mark_finished(&self) {
        {
            let mut fa = self.finished_at.lock().unwrap_or_else(|e| e.into_inner());
            if fa.is_none() {
                *fa = Some(Instant::now());
            }
        }
        self.in_tx.lock().unwrap_or_else(|e| e.into_inner()).take();
        self.wake();
    }

    /// Push an outbound frame. Returns `false` when the session is finished
    /// (including the 32 MiB backlog-overflow close path).
    ///
    /// Overflow mirrors the `/ws` Control Lane backlog rule: queued frames are
    /// discarded, the poller receives `Close { 1008, "event backlog exceeded" }`
    /// (the same code/reason as `PriorityOutbox`), and the drop is counted in
    /// `kore_outbox_dropped_total{reason="overflow"}` plus
    /// `kore_longpoll_overflow_total`.
    fn push(&self, frame: OutFrame) -> bool {
        let mut overflow_dropped = 0u64;
        {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            if q.finished {
                return false;
            }
            let len = frame.byte_len();
            if q.bytes.saturating_add(len) > self.max_queued_bytes {
                overflow_dropped = q.frames.len() as u64 + 1;
                q.frames.clear();
                let close = OutFrame::Close {
                    code: close_code::POLICY,
                    reason: BACKLOG_EXCEEDED_REASON.into(),
                };
                q.bytes = close.byte_len();
                q.frames.push_back(close);
                q.finished = true;
            } else {
                q.bytes += len;
                q.frames.push_back(frame);
            }
        }
        if overflow_dropped > 0 {
            let metrics = crate::metrics::global();
            metrics.inc_longpoll_overflow();
            for _ in 0..overflow_dropped {
                metrics.inc_outbox_drop("overflow");
            }
            self.mark_finished();
            false
        } else {
            self.wake();
            true
        }
    }

    /// Take a bounded batch of outbound frames. Returns `None` only when the
    /// queue is empty and the session is still open (caller may wait).
    fn take_batch(&self, max_frames: usize, max_bytes: usize) -> Option<Value> {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if q.frames.is_empty() && !q.finished {
            return None;
        }
        let mut batch = Vec::new();
        let mut bytes = 0usize;
        while batch.len() < max_frames {
            let Some(front) = q.frames.front() else {
                break;
            };
            let flen = front.byte_len();
            if !batch.is_empty() && bytes.saturating_add(flen) > max_bytes {
                break;
            }
            let Some(frame) = q.frames.pop_front() else {
                break;
            };
            q.bytes = q.bytes.saturating_sub(flen);
            bytes = bytes.saturating_add(flen);
            batch.push(frame);
            if bytes >= max_bytes {
                break;
            }
        }
        let closed = q.frames.is_empty() && q.finished;
        let more = !q.frames.is_empty();
        Some(json!({
            "ok": true,
            "frames": batch.iter().map(OutFrame::to_json).collect::<Vec<_>>(),
            "closed": closed,
            "more": more,
        }))
    }
}

/// Daemon-scoped registry of live HTTP transport sessions.
#[derive(Clone, Default)]
pub struct HttpTransportRegistry {
    sessions: Arc<Mutex<HashMap<String, Arc<HttpTransportSession>>>>,
}

impl HttpTransportRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, sid: &str) -> Option<Arc<HttpTransportSession>> {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(sid)
            .cloned()
    }

    /// Register a session, enforcing the concurrent-session cap atomically.
    pub fn register(
        &self,
        sid: String,
        session: Arc<HttpTransportSession>,
    ) -> Result<(), ()> {
        let mut g = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if g.len() >= MAX_SESSIONS {
            return Err(());
        }
        g.insert(sid, session);
        Ok(())
    }

    pub fn remove(&self, sid: &str) -> Option<Arc<HttpTransportSession>> {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(sid)
    }

    pub fn len(&self) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Remove sessions idle longer than `idle`, or finished longer than 30s,
    /// dropping their inbound sender and waking pollers.
    pub fn sweep_idle(&self, idle: Duration) -> usize {
        let now = Instant::now();
        let mut removed = Vec::new();
        {
            let mut g = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            g.retain(|_, s| {
                let idle_expired = now.saturating_duration_since(s.last_seen()) > idle;
                let finished_expired = s
                    .finished_at()
                    .map(|t| now.saturating_duration_since(t) > FINISHED_TTL)
                    .unwrap_or(false);
                if idle_expired || finished_expired {
                    removed.push(s.clone());
                    false
                } else {
                    true
                }
            });
        }
        for s in &removed {
            s.finish();
        }
        removed.len()
    }
}

/// Collector task: drains the session outbox into the HTTP queue.
async fn collect_outbox(session: Arc<HttpTransportSession>, out_rx: &mut OutboxReceiver) {
    loop {
        match out_rx.recv().await {
            Some(WsFrame::Text(s)) => {
                if !session.push(OutFrame::Text(s)) {
                    return;
                }
            }
            Some(WsFrame::Binary(b)) => {
                if !session.push(OutFrame::Bin(b)) {
                    return;
                }
            }
            Some(WsFrame::Close { code, reason }) => {
                if !session.push(OutFrame::Close { code, reason }) {
                    return;
                }
                session.finish();
                return;
            }
            None => {
                if !session.is_finished() {
                    let _ = session.push(OutFrame::Close {
                        code: 1000,
                        reason: "session closed".into(),
                    });
                    session.finish();
                }
                return;
            }
        }
    }
}

#[derive(Deserialize, Default)]
struct TransportQuery {
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    sid: Option<String>,
    #[serde(default)]
    wait_ms: Option<String>,
    #[serde(default)]
    max_frames: Option<String>,
    #[serde(default)]
    max_bytes: Option<String>,
}

pub fn routes() -> Router<DaemonState> {
    // Slightly above `MAX_SEND_BODY_BYTES` so the handler itself reports a
    // consistent 400 `bad_request` for oversized bodies.
    let body_limit = MAX_SEND_BODY_BYTES + 64 * 1024;
    Router::new()
        .route("/api/v2/transport/open", post(api_transport_open))
        .route("/api/v2/transport/send", post(api_transport_send))
        .route("/api/v2/transport/poll", get(api_transport_poll))
        .route("/api/v2/transport/close", post(api_transport_close))
        .layer(DefaultBodyLimit::max(body_limit))
}

fn error_json(status: StatusCode, code: &str, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "ok": false, "code": code, "error": msg.into() }))).into_response()
}

fn bad_request(msg: impl Into<String>) -> Response {
    error_json(StatusCode::BAD_REQUEST, "bad_request", msg)
}

fn not_found() -> Response {
    error_json(
        StatusCode::NOT_FOUND,
        "not_found",
        "unknown http transport session",
    )
}

fn json_no_store(val: Value) -> Response {
    (
        StatusCode::OK,
        [(CACHE_CONTROL, "no-store")],
        Json(val),
    )
        .into_response()
}

fn authenticate(
    st: &DaemonState,
    headers: &HeaderMap,
    is_uds: IsLocalUds,
    peer_cred: Option<Extension<Option<UdsPeerCred>>>,
    q_token: Option<&str>,
) -> Result<AuthContext, Response> {
    let cred = peer_cred.and_then(|e| e.0);
    authenticate_request(st, headers, is_uds, cred, q_token).map_err(|e| {
        let status = StatusCode::from_u16(e.status).unwrap_or(StatusCode::UNAUTHORIZED);
        let code = if status == StatusCode::UNAUTHORIZED {
            "unauthorized"
        } else {
            "bad_request"
        };
        error_json(status, code, e.message)
    })
}

fn lookup_session(
    st: &DaemonState,
    auth: &AuthContext,
    sid: Option<&str>,
) -> Result<Arc<HttpTransportSession>, Response> {
    let Some(sid) = sid.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(not_found());
    };
    let Some(session) = st.http_transports.get(sid) else {
        return Err(not_found());
    };
    if !session.matches_identity(&auth.identity) {
        return Err(not_found());
    }
    Ok(session)
}

fn clamp_q(raw: Option<&str>, default: u64, min: u64, max: u64) -> u64 {
    match raw.and_then(|s| s.trim().parse::<i128>().ok()) {
        Some(v) => v.clamp(min as i128, max as i128) as u64,
        None => default,
    }
}

async fn api_transport_open(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    peer_cred: Option<Extension<Option<UdsPeerCred>>>,
    headers: HeaderMap,
    Query(q): Query<TransportQuery>,
    body: AxumBytes,
) -> Response {
    let auth = match authenticate(&st, &headers, is_uds, peer_cred, q.token.as_deref()) {
        Ok(a) => a,
        Err(r) => return r,
    };
    if body.len() > MAX_OPEN_BODY_BYTES {
        return bad_request("hello body too large (max 64 KiB)");
    }
    let hello_text = match std::str::from_utf8(&body) {
        Ok(s) => s.to_string(),
        Err(_) => return bad_request("hello body must be UTF-8 JSON"),
    };
    let hello_val: Value = match serde_json::from_str(&hello_text) {
        Ok(v) => v,
        Err(e) => return bad_request(format!("invalid JSON: {e}")),
    };
    let Some(obj) = hello_val.as_object() else {
        return bad_request("hello body must be a JSON object");
    };
    if obj.get("t").and_then(Value::as_str) != Some("hello") {
        return bad_request("first frame must be {\"t\":\"hello\"}");
    }

    let sid = uuid::Uuid::new_v4().simple().to_string();
    let (in_tx, in_rx) = mpsc::channel::<WsFrame>(INBOUND_CAPACITY);
    let (outbox, mut out_rx) = PriorityOutbox::new();
    // `hello` is the mandatory first inbound frame for the session driver.
    if in_tx.try_send(WsFrame::Text(hello_text)).is_err() {
        return error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "failed to enqueue hello frame",
        );
    }
    let session = Arc::new(HttpTransportSession::new(auth.identity.clone(), in_tx));
    if st.http_transports.register(sid.clone(), session.clone()).is_err() {
        return error_json(
            StatusCode::SERVICE_UNAVAILABLE,
            "too_many_sessions",
            "too many HTTP transport sessions",
        );
    }
    tokio::spawn(run_ws_session_bounded(st.clone(), auth, in_rx, outbox));
    tokio::spawn(async move {
        collect_outbox(session, &mut out_rx).await;
    });

    (StatusCode::OK, Json(json!({ "ok": true, "sid": sid }))).into_response()
}

async fn api_transport_send(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    peer_cred: Option<Extension<Option<UdsPeerCred>>>,
    headers: HeaderMap,
    Query(q): Query<TransportQuery>,
    body: AxumBytes,
) -> Response {
    let auth = match authenticate(&st, &headers, is_uds, peer_cred, q.token.as_deref()) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let session = match lookup_session(&st, &auth, q.sid.as_deref()) {
        Ok(s) => s,
        Err(r) => return r,
    };
    session.touch();
    if body.len() > MAX_SEND_BODY_BYTES {
        return bad_request("send body too large (max 8 MiB)");
    }
    let val: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return bad_request(format!("invalid JSON: {e}")),
    };
    let Some(obj) = val.as_object() else {
        return bad_request("body must be a JSON object");
    };
    let Some(arr) = obj.get("frames").and_then(Value::as_array) else {
        return bad_request("missing frames array");
    };
    if arr.len() > MAX_SEND_FRAMES {
        return bad_request("too many frames (max 512)");
    }
    let mut frames = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(o) = item.as_object() else {
            return bad_request("frame must be an object");
        };
        let t = o.get("t").and_then(Value::as_str);
        let d = o.get("d").and_then(Value::as_str);
        match (t, d) {
            (Some("text"), Some(d)) => frames.push(WsFrame::Text(d.to_string())),
            (Some("bin"), Some(d)) => match B64.decode(d) {
                Ok(bytes) => frames.push(WsFrame::Binary(Bytes::from(bytes))),
                Err(_) => return bad_request("invalid base64 in bin frame"),
            },
            _ => {
                return bad_request(
                    "frame must be {\"t\":\"text\"|\"bin\",\"d\":\"...\"}",
                );
            }
        }
    }
    let Some(tx) = session.sender() else {
        return error_json(
            StatusCode::GONE,
            "session_closed",
            "http transport session closed",
        );
    };
    let mut accepted = 0usize;
    for frame in frames {
        match tokio::time::timeout(SEND_TIMEOUT, tx.send(frame)).await {
            Ok(Ok(())) => accepted += 1,
            Ok(Err(_)) => {
                return error_json(
                    StatusCode::GONE,
                    "session_closed",
                    "http transport session closed",
                );
            }
            Err(_) => {
                return error_json(
                    StatusCode::TOO_MANY_REQUESTS,
                    "busy",
                    "http transport busy",
                );
            }
        }
    }
    (StatusCode::OK, Json(json!({ "ok": true, "accepted": accepted }))).into_response()
}

async fn api_transport_poll(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    peer_cred: Option<Extension<Option<UdsPeerCred>>>,
    headers: HeaderMap,
    Query(q): Query<TransportQuery>,
) -> Response {
    let auth = match authenticate(&st, &headers, is_uds, peer_cred, q.token.as_deref()) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let session = match lookup_session(&st, &auth, q.sid.as_deref()) {
        Ok(s) => s,
        Err(r) => return r,
    };
    session.touch();
    let wait_ms = clamp_q(
        q.wait_ms.as_deref(),
        POLL_DEFAULT_WAIT_MS,
        0,
        POLL_MAX_WAIT_MS,
    );
    let max_frames = clamp_q(
        q.max_frames.as_deref(),
        POLL_DEFAULT_MAX_FRAMES,
        POLL_MIN_FRAMES,
        POLL_MAX_FRAMES,
    ) as usize;
    let max_bytes = clamp_q(
        q.max_bytes.as_deref(),
        POLL_DEFAULT_MAX_BYTES,
        POLL_MIN_BYTES,
        POLL_MAX_BYTES,
    ) as usize;

    let deadline = tokio::time::Instant::now() + Duration::from_millis(wait_ms);
    loop {
        let notified = session.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if let Some(resp) = session.take_batch(max_frames, max_bytes) {
            return json_no_store(resp);
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let remaining = deadline.saturating_duration_since(now);
        if tokio::time::timeout(remaining, notified).await.is_err() {
            break;
        }
    }
    let resp = session
        .take_batch(max_frames, max_bytes)
        .unwrap_or_else(|| {
            json!({ "ok": true, "frames": [], "closed": false, "more": false })
        });
    json_no_store(resp)
}

async fn api_transport_close(
    State(st): State<DaemonState>,
    Extension(is_uds): Extension<IsLocalUds>,
    peer_cred: Option<Extension<Option<UdsPeerCred>>>,
    headers: HeaderMap,
    Query(q): Query<TransportQuery>,
) -> Response {
    let auth = match authenticate(&st, &headers, is_uds, peer_cred, q.token.as_deref()) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let session = match lookup_session(&st, &auth, q.sid.as_deref()) {
        Ok(s) => s,
        Err(r) => return r,
    };
    if let Some(sid) = q.sid.as_deref() {
        st.http_transports.remove(sid.trim());
    }
    session.finish();
    (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ws::outbox::ControlSendError;
    use kore_proto::object_model::PrincipalIdentity;

    fn counter(name: &str) -> u64 {
        crate::metrics::global().render_json(&[], &[])["counters"][name]
            .as_u64()
            .unwrap_or(0)
    }

    fn labeled_counter(name: &str, label: &str, value: &str) -> u64 {
        crate::metrics::global().render_json(&[], &[])["counters"][name][label][value]
            .as_u64()
            .unwrap_or(0)
    }

    fn test_identity() -> PrincipalIdentity {
        PrincipalIdentity::Token {
            token_id: "transport-test".into(),
        }
    }

    #[tokio::test]
    async fn http_queue_overflow_closes_1008_with_shared_reason_and_counts_metrics() {
        let (in_tx, _in_rx) = mpsc::channel::<WsFrame>(1);
        let session = HttpTransportSession::with_queue_limit(test_identity(), in_tx, 64);

        let longpoll_before = counter("kore_longpoll_overflow_total");
        let outbox_before = labeled_counter("kore_outbox_dropped_total", "reason", "overflow");

        assert!(session.push(OutFrame::Text("a".repeat(32))));
        assert!(session.push(OutFrame::Text("b".repeat(20))));
        // 32 + 20 + 20 = 72 > 64: overflow clears the 2 queued frames and rejects this one.
        assert!(!session.push(OutFrame::Text("c".repeat(20))));
        assert!(session.is_finished());

        let batch = session
            .take_batch(128, 1_048_576)
            .expect("overflow must leave the close frame for the poller");
        assert_eq!(batch["ok"], true);
        assert_eq!(batch["closed"], true);
        assert_eq!(batch["more"], false);
        let frames = batch["frames"].as_array().expect("frames array");
        assert_eq!(frames.len(), 1, "overflow must clear queued frames: {batch}");
        assert_eq!(frames[0]["t"], "close");
        assert_eq!(frames[0]["code"], 1008);
        assert_eq!(frames[0]["reason"], BACKLOG_EXCEEDED_REASON);
        assert_eq!(frames[0]["reason"], "event backlog exceeded");

        assert!(counter("kore_longpoll_overflow_total") >= longpoll_before + 1);
        assert!(
            labeled_counter("kore_outbox_dropped_total", "reason", "overflow")
                >= outbox_before + 3,
            "2 cleared queued frames + 1 rejected incoming frame must be counted"
        );

        // A finished session rejects further pushes without counting another overflow.
        let longpoll_after = counter("kore_longpoll_overflow_total");
        assert!(!session.push(OutFrame::Text("d".into())));
        assert_eq!(counter("kore_longpoll_overflow_total"), longpoll_after);
    }

    #[tokio::test]
    async fn http_and_ws_backlog_overflow_report_identical_1008_close() {
        // /ws Control Lane overflow.
        let (ws_tx, mut ws_rx) = PriorityOutbox::with_backlog_limit(8);
        assert_eq!(
            ws_tx.send_control(WsFrame::Text("0123456789".into())),
            Err(ControlSendError::BacklogExceeded)
        );
        let ws_close = ws_rx.recv().await.expect("ws close frame");
        let (ws_code, ws_reason) = match ws_close {
            WsFrame::Close { code, reason } => (code, reason),
            other => panic!("expected ws Close, got {other:?}"),
        };

        // HTTP outbound queue overflow.
        let (in_tx, _in_rx) = mpsc::channel::<WsFrame>(1);
        let session = HttpTransportSession::with_queue_limit(test_identity(), in_tx, 16);
        assert!(session.push(OutFrame::Text("x".repeat(10))));
        assert!(!session.push(OutFrame::Bin(Bytes::from(vec![7u8; 10]))));
        let batch = session.take_batch(16, 1_048_576).expect("overflow batch");
        let frame = &batch["frames"][0];
        assert_eq!(frame["t"], "close");
        assert_eq!(frame["code"].as_u64(), Some(ws_code as u64));
        assert_eq!(frame["code"], 1008);
        assert_eq!(frame["reason"].as_str(), Some(ws_reason.as_str()));
        assert_eq!(ws_reason, "event backlog exceeded");
        assert_eq!(batch["closed"], true);

        // Once the close frame drains, the finished session still reports `closed`.
        let drained = session
            .take_batch(16, 1_048_576)
            .expect("finished session still reports closed");
        assert_eq!(drained["frames"].as_array().map(Vec::len), Some(0));
        assert_eq!(drained["closed"], true);
    }
}
