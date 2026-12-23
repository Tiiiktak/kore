//! Unified Kore v2.1 WebSocket Multiplexer session driver (`/ws` & `kore-relay` tunnels).
//!
//! Speaks:
//! - Mandatory v2.1 control handshake (`ControlHello` within 5s -> `ControlWelcome` on Control Lane).
//! - Ordered control RPCs (`RequestFrame` -> `ResponseFrame`) and gapless `EventFrame` stream.
//! - Retained v2.0 terminal data messages (`sub` with `ticket`/`subprotocol`/`snapshot_format`,
//!   `unsub`, `focus`, `term_pause`, `term_resume`, `term_input`, `resize`, `ping`) and
//!   12-byte `!BBHQ` binary frames (`0x01`–`0x0C`) with `KORESNP1` / `GHOSTSNP` dual-track snapshots,
//!   4-tier + Control Lane + DRR `BytesQueue` outbox, and `(InputDedupKey, block_id)` dedup.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use bytes::Bytes;
use kore_proto::model::PaneSize;
use kore_proto::object_model::{
    close_code, ClientId, ControlHello, ErrorCode, InputDedupKey, RequestFrame,
    REMOVED_V2_0_CLIENT_MESSAGES,
};
use kore_proto::wire::ScrollbackRequest;
use serde_json::{json, Value};
use tokio::sync::{mpsc, Semaphore};
use tokio::task::JoinHandle;

use crate::api::rpc::{dispatch_ws_request, is_ordered_method};
use crate::auth::AuthContext;
use crate::server::DaemonState;
use crate::ws::input_queue::AckTarget;
use crate::ws::outbox::{OutboxTier, PriorityOutbox, WsFrame};
use crate::ws::pump::{emit_attach_payload, spawn_local_pump};
use crate::ws::remote_bridge::RemoteBridge;
use crate::ws::{
    pack_frame, unpack_frame, FTYPE_PING_PONG, FTYPE_TERM_INPUT, FTYPE_TERM_RESIZE,
    FTYPE_TERM_SCROLLBACK, FTYPE_TERM_SCROLLBACK_REQ,
};

/// Mandatory client `hello` deadline after `/ws` upgrade (`PROTOCOL_V2.md` §Handshake).
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CONCURRENT_UNORDERED_RPCS: usize = 64;
const MAX_ORDERED_RPC_QUEUE: usize = 128;
const MAX_SUBS_PER_CONN: usize = 1024;

enum InboundRx {
    Bounded(mpsc::Receiver<WsFrame>),
    Unbounded(mpsc::UnboundedReceiver<WsFrame>),
}

impl InboundRx {
    async fn recv(&mut self) -> Option<WsFrame> {
        match self {
            InboundRx::Bounded(rx) => rx.recv().await,
            InboundRx::Unbounded(rx) => rx.recv().await,
        }
    }
}

enum SubBackend {
    Local {
        block_id: String,
        prefer_ghostsnp: bool,
        paused: Arc<AtomicBool>,
        last_sent_seq: Arc<AtomicU64>,
        task: JoinHandle<()>,
    },
    Remote(RemoteBridge),
}

struct SubEntry {
    sub_id: u16,
    backend: SubBackend,
}

impl SubEntry {
    async fn shutdown(&mut self) {
        match &mut self.backend {
            SubBackend::Local { task, .. } => {
                // Only abort the output pump; the daemon-scoped `(client_id, block_id)`
                // input queue keeps draining reserved items in strict FIFO order (F1/F2).
                task.abort();
            }
            SubBackend::Remote(bridge) => bridge.shutdown().await,
        }
    }
}

struct OrderedRpcJob {
    id: String,
    method: String,
    payload: Option<Value>,
}

struct SessionCtx {
    st: DaemonState,
    auth: AuthContext,
    client_id: ClientId,
    conn_id: u64,
    dedup_key: InputDedupKey,
    client_supports_ghostsnp: bool,
    outbox: PriorityOutbox,
    focused: Arc<AtomicU16>,
    subs_by_id: HashMap<String, SubEntry>,
    num_to_id: HashMap<u16, String>,
    next_auto_sub: u16,
    ordered_tx: Option<mpsc::Sender<OrderedRpcJob>>,
    input_rpc_tx: Option<mpsc::Sender<OrderedRpcJob>>,
    unordered_sem: Arc<Semaphore>,
}

/// True when a WS RPC mutates PTY input and therefore must preserve wire FIFO
/// order per connection without blocking control-plane `ordered_tx` mutations.
fn is_terminal_input_rpc(method: &str, payload: Option<&Value>) -> bool {
    if matches!(
        method,
        "kore.terminal.write"
            | "kore.terminal.send_key"
            | "com.superlogical.terminal.write"
            | "com.superlogical.terminal.send_key"
    ) {
        return true;
    }
    if method == "block.method" {
        if let Some(m) = payload
            .and_then(|v| v.get("method"))
            .and_then(Value::as_str)
        {
            return matches!(
                m,
                "write"
                    | "send_key"
                    | "kore.terminal.write"
                    | "kore.terminal.send_key"
                    | "com.superlogical.terminal.write"
                    | "com.superlogical.terminal.send_key"
            );
        }
    }
    false
}

/// Drive one unified WS v2.1 multiplexed session with a bounded inbound channel
/// (production `/ws` and `kore-relay` paths) and the standard 5-second `hello` timeout.
pub async fn run_ws_session_bounded(
    st: DaemonState,
    auth: AuthContext,
    inbound_rx: mpsc::Receiver<WsFrame>,
    outbox: PriorityOutbox,
) {
    run_ws_session_inner(
        st,
        auth,
        InboundRx::Bounded(inbound_rx),
        outbox,
        HELLO_TIMEOUT,
    )
    .await;
}

/// Drive one unified WS v2.1 multiplexed session with the standard 5-second `hello` timeout.
pub async fn run_ws_session(
    st: DaemonState,
    auth: AuthContext,
    inbound_rx: mpsc::UnboundedReceiver<WsFrame>,
    outbox: PriorityOutbox,
) {
    run_ws_session_with_hello_timeout(st, auth, inbound_rx, outbox, HELLO_TIMEOUT).await;
}

/// Drive one unified WS v2.1 multiplexed session with a custom `hello` timeout (for tests).
pub async fn run_ws_session_with_hello_timeout(
    st: DaemonState,
    auth: AuthContext,
    inbound_rx: mpsc::UnboundedReceiver<WsFrame>,
    outbox: PriorityOutbox,
    hello_timeout: Duration,
) {
    run_ws_session_inner(
        st,
        auth,
        InboundRx::Unbounded(inbound_rx),
        outbox,
        hello_timeout,
    )
    .await;
}

async fn run_ws_session_inner(
    st: DaemonState,
    auth: AuthContext,
    mut inbound_rx: InboundRx,
    outbox: PriorityOutbox,
    hello_timeout: Duration,
) {
    // Phase 1: mandatory `ControlHello` as the very first frame within `hello_timeout`.
    let first_frame = match tokio::time::timeout(hello_timeout, inbound_rx.recv()).await {
        Ok(Some(frame)) => frame,
        Ok(None) => {
            outbox.close();
            return;
        }
        Err(_) => {
            outbox.close_with(close_code::POLICY, "hello timeout");
            return;
        }
    };

    let hello = match first_frame {
        WsFrame::Text(txt) => match parse_first_hello(&txt) {
            Ok(h) => h,
            Err(reason) => {
                outbox.close_with(close_code::POLICY, reason);
                return;
            }
        },
        WsFrame::Binary(_) | WsFrame::Close { .. } => {
            outbox.close_with(close_code::POLICY, "expected hello");
            return;
        }
    };

    let hs = match st.event_bus.accept_hello(
        hello,
        &auth,
        &outbox,
        &st.identity.host_id,
        &st.identity.node_id,
        &st.boot_id,
    ) {
        Ok(hs) => hs,
        Err(_) => return, // outbox already closed with 1008
    };

    // Dedicated bounded sequential worker for `MethodSpec::ordered` requests (Ordering Rule 6).
    let (ordered_tx, mut ordered_rx) = mpsc::channel::<OrderedRpcJob>(MAX_ORDERED_RPC_QUEUE);
    let ord_st = st.clone();
    let ord_auth = auth.clone();
    let ord_cid = hs.client_id.clone();
    let ord_conn = hs.conn_id;
    let ord_dedup = hs.dedup_key.clone();
    let ordered_worker = tokio::spawn(async move {
        while let Some(job) = ordered_rx.recv().await {
            dispatch_ws_request(
                &ord_st,
                &ord_auth,
                &ord_cid,
                ord_conn,
                &ord_dedup,
                job.id,
                &job.method,
                job.payload.as_ref(),
            )
            .await;
        }
    });

    // Dedicated bounded sequential worker for terminal input RPCs (`kore.terminal.write` /
    // `send_key`) so pipelined WS writes preserve strict wire FIFO order without blocking
    // control-plane `ordered_tx` layout mutations or read RPCs.
    let (input_rpc_tx, mut input_rpc_rx) = mpsc::channel::<OrderedRpcJob>(MAX_ORDERED_RPC_QUEUE);
    let inp_st = st.clone();
    let inp_auth = auth.clone();
    let inp_cid = hs.client_id.clone();
    let inp_conn = hs.conn_id;
    let inp_dedup = hs.dedup_key.clone();
    let input_rpc_worker = tokio::spawn(async move {
        while let Some(job) = input_rpc_rx.recv().await {
            dispatch_ws_request(
                &inp_st,
                &inp_auth,
                &inp_cid,
                inp_conn,
                &inp_dedup,
                job.id,
                &job.method,
                job.payload.as_ref(),
            )
            .await;
        }
    });

    let mut ctx = SessionCtx {
        st: st.clone(),
        auth,
        client_id: hs.client_id.clone(),
        conn_id: hs.conn_id,
        dedup_key: hs.dedup_key,
        client_supports_ghostsnp: hs.client_supports_ghostsnp,
        outbox: outbox.clone(),
        focused: Arc::new(AtomicU16::new(0)),
        subs_by_id: HashMap::new(),
        num_to_id: HashMap::new(),
        next_auto_sub: 1,
        ordered_tx: Some(ordered_tx),
        input_rpc_tx: Some(input_rpc_tx),
        unordered_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_UNORDERED_RPCS)),
    };

    while let Some(frame) = inbound_rx.recv().await {
        // Confirm token rotation AND immediately stop reading if this connection
        // was taken over by a newer reconnect.
        if !ctx.st.event_bus.confirm_connection(&ctx.client_id, ctx.conn_id) {
            break;
        }
        match frame {
            WsFrame::Binary(raw) => ctx.handle_binary(&raw),
            WsFrame::Text(txt) => ctx.handle_text(txt).await,
            WsFrame::Close { .. } => break,
        }
    }

    ctx.ordered_tx.take();
    ctx.input_rpc_tx.take();
    let _ = tokio::time::timeout(Duration::from_millis(200), ordered_worker).await;
    let _ = tokio::time::timeout(Duration::from_millis(200), input_rpc_worker).await;
    ctx.cleanup().await;
    ctx.st.event_bus.on_disconnect(&ctx.client_id, ctx.conn_id);
    // Fail any in-flight `client.perform` calls addressed to this client if it is now Lost,
    // replacing their events in the replay ring with `call_ended` tombstones (§Resume).
    if !ctx.st.event_bus.is_client_connected(&ctx.client_id) {
        let ended = ctx.st.runtime.fail_performs_for_client(&ctx.client_id);
        for call_id in ended {
            ctx.st.event_bus.mark_call_ended(&ctx.client_id, &call_id);
        }
    }
    ctx.outbox.close();
}

/// Strictly parse the first WS text frame as a Kore `ControlHello`.
/// Rejects non-JSON, Rex frames (`type` instead of `t`), legacy v2.0 hellos
/// (`client_id`/`protocol_version` without `api_revision`) with explicit
/// `"legacy hello"`, unknown fields (`#[serde(deny_unknown_fields)]`), and any `t != "hello"`.
fn parse_first_hello(txt: &str) -> Result<ControlHello, &'static str> {
    let v: Value = serde_json::from_str(txt).map_err(|_| "invalid hello JSON")?;
    if v.get("t").and_then(Value::as_str) != Some("hello") {
        return Err("expected hello");
    }
    if (v.get("client_id").is_some() || v.get("protocol_version").is_some())
        && v.get("api_revision").is_none()
    {
        return Err("legacy hello");
    }
    match serde_json::from_value::<kore_proto::object_model::ClientFrame>(v) {
        Ok(kore_proto::object_model::ClientFrame::Hello(h)) => Ok(h),
        _ => Err("malformed hello"),
    }
}

impl SessionCtx {
    async fn cleanup(&mut self) {
        let mut entries: Vec<SubEntry> = self.subs_by_id.drain().map(|(_, entry)| entry).collect();
        for entry in &mut entries {
            entry.shutdown().await;
        }
    }

    fn send_err(&self, id: &str, error: impl Into<String>, code: Option<ErrorCode>) {
        let mut msg = json!({
            "t": "err",
            "id": id,
            "error": error.into(),
        });
        if let Some(c) = code {
            if let Ok(cv) = serde_json::to_value(c) {
                msg["code"] = cv;
            }
        }
        self.outbox.send_json(OutboxTier::Critical, &msg);
    }

    fn alloc_sub_id(&mut self, requested: u16) -> Option<u16> {
        if requested > 0 {
            if !self.num_to_id.contains_key(&requested) && self.num_to_id.len() >= MAX_SUBS_PER_CONN {
                return None;
            }
            return Some(requested);
        }
        if self.num_to_id.len() >= MAX_SUBS_PER_CONN {
            return None;
        }
        for _ in 0..u16::MAX {
            let cand = self.next_auto_sub;
            self.next_auto_sub = self.next_auto_sub.wrapping_add(1).max(1);
            if !self.num_to_id.contains_key(&cand) {
                return Some(cand);
            }
        }
        None
    }

    fn resolve_sub_key(&self, v: &Value) -> Option<String> {
        if let Some(id) = v["id"].as_str().filter(|s| !s.is_empty()) {
            return Some(id.to_string());
        }
        let num = v["sub_id"]
            .as_u64()
            .or_else(|| v["sub_num"].as_u64())
            .and_then(|n| u16::try_from(n).ok())?;
        self.num_to_id.get(&num).cloned()
    }

    async fn remove_sub(&mut self, id: &str) {
        if let Some(mut old) = self.subs_by_id.remove(id) {
            old.shutdown().await;
            self.outbox.clear_sub(old.sub_id);
            if self.num_to_id.get(&old.sub_id).map(String::as_str) == Some(id) {
                self.num_to_id.remove(&old.sub_id);
            }
            if self.focused.load(Ordering::Relaxed) == old.sub_id {
                let next_focus = self.num_to_id.keys().copied().next().unwrap_or(0);
                self.focused.store(next_focus, Ordering::Relaxed);
                self.outbox.set_focused_sub(next_focus);
            }
        }
    }

    /// Execute `TERM_INPUT` locally with `(InputDedupKey, block_id, client_seq)`
    /// reserve/commit/rollback deduplication (`PROTOCOL_V2.md` §2.1.1 & §Input dedup identity).
    /// Writes go through the daemon-scoped FIFO input queue (PR #12): acked
    /// bytes are never dropped, and queue-full or byte-budget saturation answers
    /// retryable `in_flight`, which the daemon clears itself (section 2.1.1).
    fn write_local_input(
        &self,
        sub_key: &str,
        sub_id: u16,
        block_id: &str,
        client_seq: u64,
        bytes: Bytes,
    ) {
        if !self.auth.data_access().allows_input() {
            self.outbox.send_json(
                OutboxTier::Critical,
                &json!({
                    "t": "term_input_ack",
                    "id": sub_key,
                    "sub_id": sub_id,
                    "client_seq": client_seq,
                    "ok": false,
                    "deduped": false,
                    "error": "refused",
                }),
            );
            return;
        }
        if bytes.is_empty() {
            self.outbox.send_json(
                OutboxTier::Critical,
                &json!({
                    "t": "term_input_ack",
                    "id": sub_key,
                    "sub_id": sub_id,
                    "client_seq": client_seq,
                    "ok": true,
                    "deduped": false,
                }),
            );
            return;
        }

        self.st.input_queues.submit(
            &self.st,
            &self.dedup_key,
            block_id,
            AckTarget {
                sub_key: sub_key.to_string(),
                sub_id,
                outbox: self.outbox.clone(),
            },
            client_seq,
            bytes,
        );
    }

    fn handle_binary(&mut self, raw: &[u8]) {
        let Some((ftype, sub_id, seq, payload)) = unpack_frame(raw) else {
            return;
        };
        if ftype == FTYPE_PING_PONG {
            self.outbox.send_binary(
                OutboxTier::Critical,
                pack_frame(FTYPE_PING_PONG, sub_id, seq, payload),
            );
            return;
        }
        let Some(id) = self.num_to_id.get(&sub_id).cloned() else {
            return;
        };
        let Some(entry) = self.subs_by_id.get(&id) else {
            return;
        };
        match (ftype, &entry.backend) {
            (FTYPE_TERM_INPUT, SubBackend::Local { block_id, .. }) => {
                let bid = block_id.clone();
                self.write_local_input(&id, sub_id, &bid, seq, Bytes::copy_from_slice(payload));
            }
            (FTYPE_TERM_RESIZE, SubBackend::Local { block_id, .. }) => {
                if !self.auth.data_access().allows_input() {
                    self.send_err(&id, "read-only share connection", Some(ErrorCode::Refused));
                    return;
                }
                if let Ok(v) = serde_json::from_slice::<Value>(payload) {
                    let cols = u16::try_from(v["cols"].as_u64().unwrap_or(0)).unwrap_or(0);
                    let rows = u16::try_from(v["rows"].as_u64().unwrap_or(0)).unwrap_or(0);
                    let pw = u16::try_from(v["pixel_w"].as_u64().unwrap_or(0)).unwrap_or(0);
                    let ph = u16::try_from(v["pixel_h"].as_u64().unwrap_or(0)).unwrap_or(0);
                    // Per §Size and ownership: `lease` field is ignored; applies as this
                    // client's size request under the owner rule.
                    if cols > 0 && rows > 0 {
                        let sz = PaneSize::clamped(cols, rows, pw, ph);
                        let _ = self.st.pty.request_resize(block_id, self.client_id.as_str(), sz);
                    }
                }
            }
            (FTYPE_TERM_SCROLLBACK_REQ, SubBackend::Local { block_id, .. }) => {
                let req: ScrollbackRequest = serde_json::from_slice(payload).unwrap_or(
                    ScrollbackRequest {
                        before_line: None,
                        count: 200,
                        epoch: None,
                    },
                );
                let count = req.count.clamp(1, 2000);
                if let Ok(chunk) =
                    self.st
                        .pty
                        .scrollback_slice(block_id, req.before_line, count, req.epoch)
                {
                    if let Ok(pl) = serde_json::to_vec(&chunk) {
                        self.outbox.send_binary(
                            OutboxTier::Bulk,
                            pack_frame(FTYPE_TERM_SCROLLBACK, sub_id, 0, &pl),
                        );
                    }
                }
            }
            (
                FTYPE_TERM_INPUT | FTYPE_TERM_RESIZE | FTYPE_TERM_SCROLLBACK_REQ,
                SubBackend::Remote(b),
            ) => {
                if matches!(ftype, FTYPE_TERM_INPUT | FTYPE_TERM_RESIZE)
                    && !self.auth.data_access().allows_input()
                {
                    if ftype == FTYPE_TERM_INPUT {
                        self.outbox.send_json(
                            OutboxTier::Critical,
                            &json!({
                                "t": "term_input_ack",
                                "id": id,
                                "sub_id": sub_id,
                                "client_seq": seq,
                                "ok": false,
                                "deduped": false,
                                "error": "refused",
                            }),
                        );
                    } else {
                        self.send_err(&id, "read-only share connection", Some(ErrorCode::Refused));
                    }
                    return;
                }
                if let Err(err) = b.forward_binary(raw) {
                    if ftype == FTYPE_TERM_INPUT {
                        self.outbox.send_json(
                            OutboxTier::Critical,
                            &json!({
                                "t": "term_input_ack",
                                "id": id,
                                "sub_id": sub_id,
                                "client_seq": seq,
                                "ok": false,
                                "deduped": false,
                                "error": err,
                            }),
                        );
                    } else {
                        self.send_err(&id, err, None);
                    }
                }
            }
            _ => {}
        }
    }

    async fn handle_text(&mut self, txt: String) {
        let Ok(v) = serde_json::from_str::<Value>(&txt) else {
            self.send_err("", "invalid control JSON", Some(ErrorCode::BadRequest));
            return;
        };
        let t = v["t"].as_str().unwrap_or("");
        if REMOVED_V2_0_CLIENT_MESSAGES.contains(&t) {
            self.send_err(
                "",
                format!("message {t:?} was removed in v2.1"),
                Some(ErrorCode::BadRequest),
            );
            return;
        }
        match t {
            "request" => {
                let raw_id = v
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                let req: RequestFrame = match serde_json::from_value(v) {
                    Ok(r) => r,
                    Err(e) => {
                        if let Some(id) = raw_id {
                            let _ = self.st.event_bus.send_response(
                                &self.client_id,
                                self.conn_id,
                                id,
                                Err(kore_proto::object_model::RpcError::new(
                                    ErrorCode::BadRequest,
                                    format!("invalid request frame: {e}"),
                                )),
                            );
                        } else {
                            self.send_err(
                                "",
                                format!("invalid request frame: {e}"),
                                Some(ErrorCode::BadRequest),
                            );
                        }
                        return;
                    }
                };
                if is_ordered_method(&req.method) {
                    if let Some(ref tx) = self.ordered_tx {
                        let _ = tx
                            .send(OrderedRpcJob {
                                id: req.id,
                                method: req.method,
                                payload: req.payload,
                            })
                            .await;
                    }
                } else if is_terminal_input_rpc(&req.method, req.payload.as_ref()) {
                    if let Some(ref tx) = self.input_rpc_tx {
                        let _ = tx
                            .send(OrderedRpcJob {
                                id: req.id,
                                method: req.method,
                                payload: req.payload,
                            })
                            .await;
                    }
                } else {
                    let Ok(permit) = Arc::clone(&self.unordered_sem).acquire_owned().await else {
                        return;
                    };
                    let st = self.st.clone();
                    let auth = self.auth.clone();
                    let cid = self.client_id.clone();
                    let conn = self.conn_id;
                    let dedup = self.dedup_key.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        dispatch_ws_request(
                            &st,
                            &auth,
                            &cid,
                            conn,
                            &dedup,
                            req.id,
                            &req.method,
                            req.payload.as_ref(),
                        )
                        .await;
                    });
                }
            }
            "hello" => {
                self.send_err("", "hello already completed", Some(ErrorCode::BadRequest));
            }
            "ping" => {
                self.outbox.send_json(
                    OutboxTier::Critical,
                    &json!({ "t": "pong", "ts": v["ts"].as_u64().unwrap_or(0) }),
                );
            }
            "focus" => {
                if let Some(id) = self.resolve_sub_key(&v) {
                    if let Some(e) = self.subs_by_id.get(&id) {
                        self.focused.store(e.sub_id, Ordering::Relaxed);
                        self.outbox.set_focused_sub(e.sub_id);
                    }
                }
            }
            "sub" | "subscribe" => self.handle_subscribe(&v).await,
            "unsub" | "unsubscribe" => {
                if let Some(id) = self.resolve_sub_key(&v) {
                    self.remove_sub(&id).await;
                }
            }
            "term_pause" | "pause" => {
                if let Some(id) = self.resolve_sub_key(&v) {
                    if let Some(e) = self.subs_by_id.get(&id) {
                        match &e.backend {
                            SubBackend::Local { paused, .. } => {
                                paused.store(true, Ordering::Relaxed)
                            }
                            SubBackend::Remote(b) => {
                                b.set_paused(true);
                                let _ = b.forward_text(txt);
                            }
                        }
                    }
                }
            }
            "term_resume" | "resume" => {
                if let Some(id) = self.resolve_sub_key(&v) {
                    self.handle_resume(&id, v["since_seq"].as_u64().unwrap_or(0));
                }
            }
            "term_input" | "in" => self.handle_text_input(&v, txt),
            "resize" => self.handle_text_resize(&v, txt),
            _ => {}
        }
    }

    async fn handle_subscribe(&mut self, v: &Value) {
        let req_sub = v["sub_id"]
            .as_u64()
            .or_else(|| v["sub_num"].as_u64())
            .and_then(|n| u16::try_from(n).ok())
            .unwrap_or(0);
        let Some(sub_id) = self.alloc_sub_id(req_sub) else {
            let fallback_id = v["id"].as_str().unwrap_or("sub-limit");
            self.send_err(
                fallback_id,
                format!("too many concurrent subscriptions (max {MAX_SUBS_PER_CONN})"),
                Some(ErrorCode::TooLarge),
            );
            return;
        };
        let id = v["id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| format!("sub-{sub_id}"));
        let explicit_node_ip = v["node_ip"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mut node_ip = explicit_node_ip
            .unwrap_or(&self.st.self_ip)
            .to_string();
        // Prefer canonical `block_id` over display `name` when both are provided.
        let mut name = v["block_id"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| v["name"].as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let since_seq = v["since_seq"].as_u64().unwrap_or(0);
        let want_sb = v["want_scrollback"].as_bool().unwrap_or(false);
        let prefer_ghostsnp = self.client_supports_ghostsnp
            && v["snapshot_format"].as_str() == Some("ghostsnp");
        let mut remote_requested = !node_ip.is_empty() && node_ip != self.st.self_ip;
        let mut federated_ws: Option<(String, String)> = None;

        if name.is_empty() {
            self.send_err(&id, "missing block name", Some(ErrorCode::BadRequest));
            return;
        }

        // Auto-route federated v2.1 blocks even when the client omitted `node_ip`
        // (using `RuntimeState::remote_blocks` populated at create/boot time).
        if !remote_requested {
            let bid = kore_proto::object_model::BlockId::new(&name);
            if let Some(route) = self.st.runtime.remote_block_route(&bid) {
                remote_requested = true;
                node_ip = route.peer_node_ip.clone();
                name = route.peer_block_id.0.clone();
                let base = route.peer_base_url.trim_end_matches('/');
                let ws_base = if let Some(rest) = base.strip_prefix("https://") {
                    format!("wss://{rest}")
                } else if let Some(rest) = base.strip_prefix("http://") {
                    format!("ws://{rest}")
                } else {
                    format!("ws://{base}")
                };
                federated_ws = Some((format!("{ws_base}/ws"), route.peer_token.clone()));
            }
        }

        if let Some(ref share) = self.auth.share_scope {
            if remote_requested {
                self.send_err(
                    &id,
                    "share link cannot subscribe to remote node",
                    Some(ErrorCode::Refused),
                );
                return;
            }
            let resolved = self.st.pty.resolve_block_id(&name);
            if resolved.as_deref() != Some(share.block_id.as_str()) && name != share.block_id.as_str()
            {
                self.send_err(
                    &id,
                    "share link is restricted to its shared block",
                    Some(ErrorCode::Refused),
                );
                return;
            }
        }

        self.remove_sub(&id).await;
        if let Some(prev_id) = self.num_to_id.get(&sub_id).cloned() {
            self.remove_sub(&prev_id).await;
        }

        if remote_requested {
            let (ws_url, peer_token) = if let Some(pair) = federated_ws {
                pair
            } else {
                let peer = match self.st.cluster.resolve_peer(
                    &node_ip,
                    &self.st.self_ip,
                    &self.st.label,
                    &self.st.identity.host_id.0,
                    &self.st.identity.node_id.0,
                ) {
                    crate::cluster::PeerMatch::Remote(p) => p,
                    crate::cluster::PeerMatch::Ambiguous(cands) => {
                        self.send_err(
                            &id,
                            format!("ambiguous remote node {node_ip:?}: {}", cands.join(", ")),
                            Some(ErrorCode::BadRequest),
                        );
                        return;
                    }
                    _ => {
                        self.send_err(
                            &id,
                            format!("unknown remote node: {node_ip}"),
                            Some(ErrorCode::NotFound),
                        );
                        return;
                    }
                };
                (peer.ws_v2_url(), peer.token)
            };
            if self.focused.load(Ordering::Relaxed) == 0 {
                self.focused.store(sub_id, Ordering::Relaxed);
                self.outbox.set_focused_sub(sub_id);
            }
            let bridge = RemoteBridge::spawn(
                ws_url,
                peer_token,
                self.st.identity.node_id.0.clone(),
                self.dedup_key.forwarded_instance_id(),
                id.clone(),
                sub_id,
                node_ip,
                name,
                since_seq,
                want_sb,
                self.outbox.clone(),
            );
            self.num_to_id.insert(sub_id, id.clone());
            self.subs_by_id.insert(
                id,
                SubEntry {
                    sub_id,
                    backend: SubBackend::Remote(bridge),
                },
            );
            return;
        }

        let block_id = match self.st.pty.resolve_block_id_checked(&name) {
            Ok(bid) => bid,
            Err(kore_pty::ResolveBlockError::Ambiguous { candidates, .. }) => {
                let ids: Vec<&str> = candidates.iter().map(|b| b.id.as_str()).collect();
                self.send_err(
                    &id,
                    format!("ambiguous block target {name:?}: matches {}", ids.join(", ")),
                    Some(ErrorCode::Conflict),
                );
                return;
            }
            Err(kore_pty::ResolveBlockError::NotFound(_)) => {
                let non_terminal_flavor = self.st.model_store.read_locked(|store| {
                    store
                        .blocks
                        .iter()
                        .find(|b| b.block_id.as_str() == name)
                        .filter(|b| !kore_proto::object_model::is_terminal_block(&b.creator_name, &b.flavor))
                        .map(|b| b.flavor.clone())
                });
                if let Some(flavor) = non_terminal_flavor {
                    self.send_err(
                        &id,
                        format!("block {name} (flavor {flavor:?}) is not a terminal panel"),
                        Some(ErrorCode::BadRequest),
                    );
                } else {
                    self.send_err(
                        &id,
                        format!("session not found: {name}"),
                        Some(ErrorCode::NotFound),
                    );
                }
                return;
            }
        };
        let attach = match self.st.pty.attach_for_sub(&block_id, since_seq, prefer_ghostsnp) {
            Ok(a) => a,
            Err(e) => {
                self.send_err(&id, e.to_string(), None);
                return;
            }
        };
        if self.focused.load(Ordering::Relaxed) == 0 {
            self.focused.store(sub_id, Ordering::Relaxed);
            self.outbox.set_focused_sub(sub_id);
        }

        let init_seq = emit_attach_payload(
            &self.st,
            Some(&id),
            &block_id,
            sub_id,
            want_sb,
            prefer_ghostsnp,
            false,
            &attach,
            &self.outbox,
        );

        let paused = Arc::new(AtomicBool::new(false));
        let last_sent_seq = Arc::new(AtomicU64::new(init_seq));
        let task = spawn_local_pump(
            &self.st,
            id.clone(),
            sub_id,
            block_id.clone(),
            prefer_ghostsnp,
            attach.rx,
            Arc::clone(&paused),
            Arc::clone(&last_sent_seq),
            self.outbox.clone(),
        );
        // Re-bind the daemon-scoped `(client_id, block_id)` input queue's ACK sink
        // to this new subscription so any in-flight writes from a prior sub/reconnect
        // deliver their `term_input_ack` here (F1/F2).
        self.st.input_queues.bind_ack_target(
            &self.dedup_key,
            &block_id,
            AckTarget {
                sub_key: id.clone(),
                sub_id,
                outbox: self.outbox.clone(),
            },
        );
        self.num_to_id.insert(sub_id, id.clone());
        self.subs_by_id.insert(
            id,
            SubEntry {
                sub_id,
                backend: SubBackend::Local {
                    block_id,
                    prefer_ghostsnp,
                    paused,
                    last_sent_seq,
                    task,
                },
            },
        );
    }

    fn handle_resume(&mut self, id: &str, explicit_since: u64) {
        let Some(entry) = self.subs_by_id.get_mut(id) else {
            return;
        };
        let sub_id = entry.sub_id;
        match &mut entry.backend {
            SubBackend::Remote(b) => {
                if let Err(err) = b.resume(id, explicit_since) {
                    self.outbox.send_json(
                        OutboxTier::Critical,
                        &json!({ "t": "err", "id": id, "error": err }),
                    );
                }
            }
            SubBackend::Local {
                block_id,
                prefer_ghostsnp,
                paused,
                last_sent_seq,
                task,
            } => {
                task.abort();
                paused.store(false, Ordering::Relaxed);
                let overflowed = self.outbox.needs_resync(sub_id);
                let queued_seq = last_sent_seq.load(Ordering::Relaxed);
                let eff_since = if overflowed {
                    0
                } else {
                    // When `!overflowed`, all frames up to `queued_seq` are still
                    // intact in FIFO order inside `self.outbox`. Advancing
                    // `eff_since` to at least `queued_seq` guarantees the appended
                    // delta never duplicates queued-but-undelivered `TERM_DATA`.
                    explicit_since.max(queued_seq)
                };
                let Ok(att) = self.st.pty.attach_for_sub(block_id, eff_since, *prefer_ghostsnp) else {
                    return;
                };
                let new_seq = emit_attach_payload(
                    &self.st,
                    None,
                    block_id,
                    sub_id,
                    false,
                    *prefer_ghostsnp,
                    overflowed,
                    &att,
                    &self.outbox,
                );
                last_sent_seq.store(new_seq, Ordering::Relaxed);
                *task = spawn_local_pump(
                    &self.st,
                    id.to_string(),
                    sub_id,
                    block_id.clone(),
                    *prefer_ghostsnp,
                    att.rx,
                    Arc::clone(paused),
                    Arc::clone(last_sent_seq),
                    self.outbox.clone(),
                );
            }
        }
    }

    fn handle_text_input(&mut self, v: &Value, raw_txt: String) {
        let client_seq = v["client_seq"].as_u64().unwrap_or(0);
        let raw_bytes = if let Some(b64) = v["data_b64"].as_str() {
            B64.decode(b64).unwrap_or_default()
        } else {
            v["data"].as_str().unwrap_or("").as_bytes().to_vec()
        };
        let Some(id) = self.resolve_sub_key(v) else {
            return;
        };
        if let Some(entry) = self.subs_by_id.get(&id) {
            match &entry.backend {
                SubBackend::Local { block_id, .. } => {
                    self.write_local_input(
                        &id,
                        entry.sub_id,
                        block_id,
                        client_seq,
                        Bytes::from(raw_bytes),
                    );
                }
                SubBackend::Remote(b) => {
                    if !self.auth.data_access().allows_input() {
                        self.outbox.send_json(
                            OutboxTier::Critical,
                            &json!({
                                "t": "term_input_ack",
                                "id": id,
                                "sub_id": entry.sub_id,
                                "client_seq": client_seq,
                                "ok": false,
                                "deduped": false,
                                "error": "refused",
                            }),
                        );
                        return;
                    }
                    if let Err(err) = b.forward_text(raw_txt) {
                        self.outbox.send_json(
                            OutboxTier::Critical,
                            &json!({
                                "t": "term_input_ack",
                                "id": id,
                                "sub_id": entry.sub_id,
                                "client_seq": client_seq,
                                "ok": false,
                                "deduped": false,
                                "error": err,
                            }),
                        );
                    }
                }
            }
        }
    }

    fn handle_text_resize(&mut self, v: &Value, raw_txt: String) {
        let cols = u16::try_from(v["cols"].as_u64().unwrap_or(0)).unwrap_or(0);
        let rows = u16::try_from(v["rows"].as_u64().unwrap_or(0)).unwrap_or(0);
        if cols == 0 || rows == 0 {
            return;
        }
        let pw = u16::try_from(v["pixel_w"].as_u64().unwrap_or(0)).unwrap_or(0);
        let ph = u16::try_from(v["pixel_h"].as_u64().unwrap_or(0)).unwrap_or(0);
        let Some(id) = self.resolve_sub_key(v) else {
            return;
        };
        if !self.auth.data_access().allows_input() {
            self.send_err(&id, "read-only share connection", Some(ErrorCode::Refused));
            return;
        }
        if let Some(entry) = self.subs_by_id.get(&id) {
            match &entry.backend {
                SubBackend::Local { block_id, .. } => {
                    let _ = self.st.pty.request_resize(
                        block_id,
                        self.client_id.as_str(),
                        PaneSize::clamped(cols, rows, pw, ph),
                    );
                }
                SubBackend::Remote(b) => {
                    let _ = b.forward_text(raw_txt);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kore_proto::object_model::{CONTROL_PROTOCOL, FEATURE_SNAPSHOT_GHOSTTY_V1};

    fn make_test_state() -> (DaemonState, std::path::PathBuf) {
        let rdir = std::env::temp_dir().join(format!(
            "kore-ws-v21-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        kore_proto::fs_sec::ensure_private_dir(&rdir).unwrap();
        let pty = Arc::new(
            kore_pty::PtyManager::with_shim_binary_for_test(
                "host".into(),
                rdir.clone(),
                std::path::PathBuf::from("/bin/false"),
            )
            .unwrap(),
        );
        let st = DaemonState::new(
            "host".into(),
            "host".into(),
            "test-host".into(),
            "127.0.0.1".into(),
            0,
            "token".into(),
            None,
            None,
            pty,
            &rdir,
        );
        (st, rdir)
    }

    #[tokio::test]
    async fn hello_timeout_closes_with_1008() {
        let (st, rdir) = make_test_state();
        let (in_tx, in_rx) = mpsc::unbounded_channel();
        let (outbox, mut out_rx) = PriorityOutbox::new();
        let task = tokio::spawn(run_ws_session_with_hello_timeout(
            st,
            AuthContext::local_current_user(None),
            in_rx,
            outbox,
            Duration::from_millis(60),
        ));
        let frame = out_rx.recv().await;
        assert_eq!(
            frame,
            Some(WsFrame::Close {
                code: close_code::POLICY,
                reason: "hello timeout".into(),
            })
        );
        drop(in_tx);
        task.await.unwrap();
        let _ = std::fs::remove_dir_all(&rdir);
    }

    #[tokio::test]
    async fn rex_frame_or_non_hello_first_frame_closes_with_1008() {
        let (st, rdir) = make_test_state();
        for bad in [
            WsFrame::Text(json!({ "type": "hello", "api_revision": 1 }).to_string()),
            WsFrame::Text(json!({ "t": "ping", "ts": 1 }).to_string()),
            WsFrame::Binary(Bytes::from_static(b"\x01\x09\x00\x00\x00\x00\x00\x00\x00\x00\x00\x01")),
        ] {
            let (in_tx, in_rx) = mpsc::unbounded_channel();
            let (outbox, mut out_rx) = PriorityOutbox::new();
            let task = tokio::spawn(run_ws_session(
                st.clone(),
                AuthContext::local_current_user(None),
                in_rx,
                outbox,
            ));
            in_tx.send(bad).unwrap();
            let frame = out_rx.recv().await;
            assert!(
                matches!(frame, Some(WsFrame::Close { code: 1008, .. })),
                "expected 1008 close, got {frame:?}"
            );
            drop(in_tx);
            task.await.unwrap();
        }
        let _ = std::fs::remove_dir_all(&rdir);
    }

    #[tokio::test]
    async fn valid_hello_answers_welcome_with_features_and_rejects_removed_v2_0_msgs() {
        let (st, rdir) = make_test_state();
        let (in_tx, in_rx) = mpsc::unbounded_channel();
        let (outbox, mut out_rx) = PriorityOutbox::new();
        let task = tokio::spawn(run_ws_session(
            st,
            AuthContext::local_current_user(None),
            in_rx,
            outbox,
        ));

        in_tx
            .send(WsFrame::Text(
                json!({
                    "t": "hello",
                    "api_revision": 1,
                    "api_min_revision": 1,
                    "features": [FEATURE_SNAPSHOT_GHOSTTY_V1],
                    "client": {
                        "kind": "app",
                        "platform": "macos",
                        "instance_id": "mac-tab-1",
                    }
                })
                .to_string(),
            ))
            .unwrap();

        let WsFrame::Text(welcome_txt) = out_rx.recv().await.unwrap() else {
            panic!("expected welcome text frame");
        };
        let welcome: Value = serde_json::from_str(&welcome_txt).unwrap();
        assert_eq!(welcome["t"], "welcome");
        assert_eq!(welcome["protocol"], CONTROL_PROTOCOL);
        assert!(welcome["features"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == FEATURE_SNAPSHOT_GHOSTTY_V1));

        // Removed v2.0 messages return explicit `err` with `bad_request`
        in_tx
            .send(WsFrame::Text(json!({ "t": "roster_sub" }).to_string()))
            .unwrap();
        let WsFrame::Text(err_txt) = out_rx.recv().await.unwrap() else {
            panic!("expected err text frame");
        };
        let err: Value = serde_json::from_str(&err_txt).unwrap();
        assert_eq!(err["t"], "err");
        assert_eq!(err["code"], "bad_request");

        // Control RPC `server.whoami` works over /ws
        in_tx
            .send(WsFrame::Text(
                json!({ "t": "request", "id": "req-1", "method": "server.whoami" }).to_string(),
            ))
            .unwrap();
        let WsFrame::Text(resp_txt) = out_rx.recv().await.unwrap() else {
            panic!("expected response text frame");
        };
        let resp: Value = serde_json::from_str(&resp_txt).unwrap();
        assert_eq!(resp["t"], "response");
        assert_eq!(resp["id"], "req-1");
        assert_eq!(resp["payload"]["principal"]["kind"], "peer");

        drop(in_tx);
        task.await.unwrap();
        let _ = std::fs::remove_dir_all(&rdir);
    }
}
