//! Daemon-scoped FIFO input queues keyed by `(InputDedupKey, block_id)`.
//!
//! Keeping input queues on `DaemonState` (rather than per-subscription) guarantees:
//! - Strict `client_seq` FIFO ordering across WS reconnects (F1): new input on
//!   session B queues behind session A's already-reserved items instead of
//!   overtaking them on rollback.
//! - Per-item `AckTarget` with fallback only to the key's latest subscription
//!   bound in `handle_subscribe` (F2 / N2): a late frame from a stale connection
//!   never steals ACKs from the active connection.
//! - Transient `in_flight` backpressure for queue-full, per-key byte budget
//!   (8 MiB), and shared per-block byte budget (32 MiB) across all `client_id`s
//!   (N1 / N3 / N4): while a key is backpressured, later sequenced frames also
//!   receive `in_flight` so nothing overtakes earlier retries, and the daemon
//!   clears backpressure automatically as soon as queue/block room returns.
//! - One per-key `submit_lock` serializes dedup `reserve`, backpressure check,
//!   and `try_send`, with a one-shot respawn retry on idle-worker `Closed` (N5).
//! - Exact `fetch_add` / `fetch_sub` byte accounting avoids `AtomicUsize::fetch_update` (F6).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use kore_proto::object_model::{ErrorCode, InputDedupKey, InputVerdict, RpcError};
use serde_json::json;
use tokio::sync::{mpsc, oneshot};

use crate::server::DaemonState;
use crate::ws::outbox::{OutboxTier, PriorityOutbox};

/// Bounded FIFO input queue per `(InputDedupKey, block_id)` (>= Apple client's 256-item window).
pub const LOCAL_SUB_INPUT_CAP: usize = 256;
/// Bounded byte budget per `(InputDedupKey, block_id)` input queue (8 MiB).
pub const LOCAL_SUB_INPUT_MAX_BYTES: usize = 8 * 1024 * 1024;
/// Shared byte budget per `block_id` across ALL `client_id`s (32 MiB) so
/// disconnected clients cannot accumulate unbounded memory on a stalled block (N4).
pub const BLOCK_INPUT_MAX_BYTES: usize = 32 * 1024 * 1024;
const IDLE_WORKER_TIMEOUT: Duration = Duration::from_secs(60);

enum InputAck {
    Ws(AckTarget),
    Rpc(oneshot::Sender<Result<u64, RpcError>>),
}

struct QueuedInput {
    client_seq: u64,
    bytes: Bytes,
    ack: InputAck,
}

#[derive(Clone)]
pub struct AckTarget {
    pub sub_key: String,
    pub sub_id: u16,
    pub outbox: PriorityOutbox,
}

impl AckTarget {
    fn send_ack(
        &self,
        client_seq: u64,
        ok: bool,
        deduped: bool,
        error: Option<&str>,
    ) -> bool {
        let mut msg = json!({
            "t": "term_input_ack",
            "id": self.sub_key,
            "sub_id": self.sub_id,
            "client_seq": client_seq,
            "ok": ok,
            "deduped": deduped,
        });
        if let Some(err) = error {
            msg["error"] = json!(err);
        }
        self.outbox.send_json(OutboxTier::Critical, &msg)
    }
}

fn deliver_ack(
    ack: InputAck,
    fallback: &Mutex<Option<AckTarget>>,
    client_seq: u64,
    bytes_written: u64,
    ok: bool,
    deduped: bool,
    error: Option<&str>,
) {
    match ack {
        InputAck::Rpc(tx) => {
            if ok {
                let _ = tx.send(Ok(if deduped { 0 } else { bytes_written }));
            } else {
                let msg = error.unwrap_or("terminal write failed");
                let code = if msg == "in_flight" {
                    ErrorCode::Conflict
                } else {
                    ErrorCode::Internal
                };
                let _ = tx.send(Err(RpcError::new(code, msg)));
            }
        }
        InputAck::Ws(item_target) => {
            let latest = fallback.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(ref latest) = latest {
                // Same WS connection (e.g. same-conn resubscribe with a new sub_id): route to latest sub.
                if item_target.outbox.same_channel(&latest.outbox) {
                    let _ = latest.send_ack(client_seq, ok, deduped, error);
                    return;
                }
            }
            // Otherwise prefer the exact subscription that enqueued this item; fall back
            // to the key's latest subscription only if that connection's outbox closed.
            if !item_target.send_ack(client_seq, ok, deduped, error) {
                if let Some(latest) = latest {
                    let _ = latest.send_ack(client_seq, ok, deduped, error);
                }
            }
        }
    }
}

struct WorkerHandle {
    gen: u64,
    tx: mpsc::Sender<QueuedInput>,
}

struct QueueSlot {
    /// Serializes `dedup.reserve` + backpressure check + `try_send` for one
    /// `(client_id, block_id)` key so two connections sharing the same key can
    /// never invert reserve vs enqueue order (N5).
    /// Lock ordering: ALWAYS `slot.submit_lock` -> `st.input_dedup` (never reverse).
    submit_lock: Mutex<()>,
    queued_bytes: Arc<AtomicUsize>,
    block_bytes: Arc<AtomicUsize>,
    backpressured: Arc<AtomicBool>,
    fallback_ack: Arc<Mutex<Option<AckTarget>>>,
    worker: Mutex<Option<WorkerHandle>>,
}

/// Thread-safe registry of active `(InputDedupKey, block_id)` FIFO input queues.
#[derive(Clone, Default)]
pub struct KeyedInputQueues {
    inner: Arc<Mutex<HashMap<(InputDedupKey, String), Arc<QueueSlot>>>>,
    block_bytes: Arc<Mutex<HashMap<String, Arc<AtomicUsize>>>>,
    next_gen: Arc<AtomicU64>,
}

impl KeyedInputQueues {
    pub fn new() -> Self {
        Self::default()
    }

    fn block_counter(&self, block_id: &str) -> Arc<AtomicUsize> {
        let mut g = self.block_bytes.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            g.entry(block_id.to_string())
                .or_insert_with(|| Arc::new(AtomicUsize::new(0))),
        )
    }

    fn get_or_create_slot(
        &self,
        dedup_key: &InputDedupKey,
        block_id: &str,
        initial_target: Option<&AckTarget>,
    ) -> Arc<QueueSlot> {
        let key = (dedup_key.clone(), block_id.to_string());
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = g.get(&key) {
            // Never overwrite `fallback_ack` here: only `bind_ack_target` (called
            // from `handle_subscribe`) updates the fallback sink (N2).
            return Arc::clone(existing);
        }
        let block_bytes = self.block_counter(block_id);
        let slot = Arc::new(QueueSlot {
            submit_lock: Mutex::new(()),
            queued_bytes: Arc::new(AtomicUsize::new(0)),
            block_bytes,
            backpressured: Arc::new(AtomicBool::new(false)),
            fallback_ack: Arc::new(Mutex::new(initial_target.cloned())),
            worker: Mutex::new(None),
        });
        g.insert(key, Arc::clone(&slot));
        slot
    }

    /// Update the fallback ACK target for an existing `(InputDedupKey, block_id)` queue
    /// (called ONLY on `sub` / resubscribe / reconnect so in-flight writes whose
    /// original subscription ended deliver their `term_input_ack` to the newest sub).
    pub fn bind_ack_target(&self, dedup_key: &InputDedupKey, block_id: &str, target: AckTarget) {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = g.get(&(dedup_key.clone(), block_id.to_string())) {
            *slot.fallback_ack.lock().unwrap_or_else(|e| e.into_inner()) = Some(target);
        }
    }

    fn ensure_worker(
        &self,
        st: &DaemonState,
        dedup_key: &InputDedupKey,
        block_id: &str,
        slot: &Arc<QueueSlot>,
    ) -> mpsc::Sender<QueuedInput> {
        let mut wg = slot.worker.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref existing) = *wg {
            if !existing.tx.is_closed() {
                return existing.tx.clone();
            }
        }
        let gen = self.next_gen.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = mpsc::channel::<QueuedInput>(LOCAL_SUB_INPUT_CAP);
        *wg = Some(WorkerHandle {
            gen,
            tx: tx.clone(),
        });
        drop(wg);

        let registry = self.clone();
        let st_bg = st.clone();
        let cid = dedup_key.clone();
        let bid = block_id.to_string();
        let slot_bg = Arc::clone(slot);
        tokio::spawn(async move {
            run_keyed_input_worker(registry, gen, st_bg, cid, bid, rx, slot_bg).await;
        });
        tx
    }

    /// Submit one `TERM_INPUT` frame for `(InputDedupKey, block_id)`.
    ///
    /// Serializes `InputDedupCache::reserve`, transient backpressure checks,
    /// per-key & per-block byte budgets, and `try_send` under one per-key lock.
    /// Queue-full and byte-budget saturation answer retryable `in_flight` and
    /// clear automatically once room returns.
    pub fn submit(
        &self,
        st: &DaemonState,
        dedup_key: &InputDedupKey,
        block_id: &str,
        target: AckTarget,
        client_seq: u64,
        bytes: Bytes,
    ) {
        if bytes.is_empty() {
            let _ = target.send_ack(client_seq, true, false, None);
            return;
        }

        let slot = self.get_or_create_slot(dedup_key, block_id, Some(&target));
        let _submit_guard = slot.submit_lock.lock().unwrap_or_else(|e| e.into_inner());

        let verdict = st
            .input_dedup
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reserve(dedup_key, block_id, client_seq);
        match verdict {
            InputVerdict::Duplicate => {
                drop(_submit_guard);
                let _ = target.send_ack(client_seq, true, true, None);
                return;
            }
            InputVerdict::InFlight => {
                drop(_submit_guard);
                let _ = target.send_ack(client_seq, false, false, Some("in_flight"));
                return;
            }
            InputVerdict::Write => {}
        }

        let byte_len = bytes.len();
        let mut pending_item = Some(QueuedInput {
            client_seq,
            bytes,
            ack: InputAck::Ws(target.clone()),
        });

        for attempt in 0..2 {
            let tx = self.ensure_worker(st, dedup_key, block_id, &slot);

            // Auto-clear transient backpressure once the queue/block has room (N1):
            // the daemon never waits forever for a specific rejected seq to be resent.
            if slot.backpressured.load(Ordering::Acquire) {
                let kb = slot.queued_bytes.load(Ordering::Relaxed);
                let bb = slot.block_bytes.load(Ordering::Relaxed);
                let has_room = (kb == 0
                    && (bb == 0 || bb.saturating_add(byte_len) <= BLOCK_INPUT_MAX_BYTES))
                    || (kb <= LOCAL_SUB_INPUT_MAX_BYTES / 2
                        && bb <= BLOCK_INPUT_MAX_BYTES / 2
                        && tx.capacity() >= LOCAL_SUB_INPUT_CAP / 2);
                if has_room {
                    slot.backpressured.store(false, Ordering::Release);
                }
            }

            // While this key is waiting on backpressure, later sequenced frames
            // also answer `in_flight` so small later seqs never overtake earlier retries.
            if client_seq > 0 && slot.backpressured.load(Ordering::Acquire) {
                st.input_dedup
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .rollback(dedup_key, block_id, client_seq);
                drop(_submit_guard);
                let _ = target.send_ack(client_seq, false, false, Some("in_flight"));
                return;
            }

            let prev_key = slot.queued_bytes.fetch_add(byte_len, Ordering::Relaxed);
            let prev_block = slot.block_bytes.fetch_add(byte_len, Ordering::Relaxed);
            let key_over =
                prev_key > 0 && prev_key.saturating_add(byte_len) > LOCAL_SUB_INPUT_MAX_BYTES;
            let block_over =
                prev_block > 0 && prev_block.saturating_add(byte_len) > BLOCK_INPUT_MAX_BYTES;
            if key_over || block_over {
                slot.queued_bytes.fetch_sub(byte_len, Ordering::Relaxed);
                slot.block_bytes.fetch_sub(byte_len, Ordering::Relaxed);
                if client_seq > 0 {
                    slot.backpressured.store(true, Ordering::Release);
                }
                st.input_dedup
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .rollback(dedup_key, block_id, client_seq);
                drop(_submit_guard);
                let _ = target.send_ack(client_seq, false, false, Some("in_flight"));
                return;
            }

            let item = pending_item.take().unwrap();
            match tx.try_send(item) {
                Ok(()) => return,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    slot.queued_bytes.fetch_sub(byte_len, Ordering::Relaxed);
                    slot.block_bytes.fetch_sub(byte_len, Ordering::Relaxed);
                    if client_seq > 0 {
                        slot.backpressured.store(true, Ordering::Release);
                    }
                    st.input_dedup
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .rollback(dedup_key, block_id, client_seq);
                    drop(_submit_guard);
                    let _ = target.send_ack(client_seq, false, false, Some("in_flight"));
                    return;
                }
                Err(mpsc::error::TrySendError::Closed(returned)) => {
                    slot.queued_bytes.fetch_sub(byte_len, Ordering::Relaxed);
                    slot.block_bytes.fetch_sub(byte_len, Ordering::Relaxed);
                    // Clear stale worker handle and retry once (covers 60s idle-exit race, N5).
                    *slot.worker.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    if attempt == 0 {
                        pending_item = Some(returned);
                        continue;
                    }
                    st.input_dedup
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .rollback(dedup_key, block_id, client_seq);
                    drop(_submit_guard);
                    let _ = target.send_ack(
                        client_seq,
                        false,
                        false,
                        Some("subscription input closed"),
                    );
                    return;
                }
            }
        }
    }

    /// Submit an RPC terminal write (`kore.terminal.write` / `send_key`) through
    /// the exact same per-`(InputDedupKey, block_id)` FIFO queue, byte budgets, and
    /// reliable shim backpressure worker as binary `TERM_INPUT`, so RPC writes never
    /// overtake in-flight binary input or silently drop bytes.
    pub async fn submit_rpc(
        &self,
        st: &DaemonState,
        dedup_key: &InputDedupKey,
        block_id: &str,
        client_seq: u64,
        bytes: Bytes,
    ) -> Result<u64, RpcError> {
        if bytes.is_empty() {
            return Ok(0);
        }

        let rx_res = {
            let slot = self.get_or_create_slot(dedup_key, block_id, None);
            let _submit_guard = slot.submit_lock.lock().unwrap_or_else(|e| e.into_inner());

            let verdict = st
                .input_dedup
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .reserve(dedup_key, block_id, client_seq);
            match verdict {
                InputVerdict::Duplicate => return Ok(0),
                InputVerdict::InFlight => {
                    return Err(RpcError::new(ErrorCode::Conflict, "in_flight"));
                }
                InputVerdict::Write => {}
            }

            let byte_len = bytes.len();
            let (ack_tx, ack_rx) = oneshot::channel();
            let mut pending_item = Some(QueuedInput {
                client_seq,
                bytes,
                ack: InputAck::Rpc(ack_tx),
            });

            let mut result_rx: Option<oneshot::Receiver<Result<u64, RpcError>>> = None;
            for attempt in 0..2 {
                let tx = self.ensure_worker(st, dedup_key, block_id, &slot);

                if slot.backpressured.load(Ordering::Acquire) {
                    let kb = slot.queued_bytes.load(Ordering::Relaxed);
                    let bb = slot.block_bytes.load(Ordering::Relaxed);
                    let has_room = (kb == 0
                        && (bb == 0 || bb.saturating_add(byte_len) <= BLOCK_INPUT_MAX_BYTES))
                        || (kb <= LOCAL_SUB_INPUT_MAX_BYTES / 2
                            && bb <= BLOCK_INPUT_MAX_BYTES / 2
                            && tx.capacity() >= LOCAL_SUB_INPUT_CAP / 2);
                    if has_room {
                        slot.backpressured.store(false, Ordering::Release);
                    }
                }

                if client_seq > 0 && slot.backpressured.load(Ordering::Acquire) {
                    st.input_dedup
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .rollback(dedup_key, block_id, client_seq);
                    return Err(RpcError::new(ErrorCode::Conflict, "in_flight"));
                }

                let prev_key = slot.queued_bytes.fetch_add(byte_len, Ordering::Relaxed);
                let prev_block = slot.block_bytes.fetch_add(byte_len, Ordering::Relaxed);
                let key_over =
                    prev_key > 0 && prev_key.saturating_add(byte_len) > LOCAL_SUB_INPUT_MAX_BYTES;
                let block_over =
                    prev_block > 0 && prev_block.saturating_add(byte_len) > BLOCK_INPUT_MAX_BYTES;
                if key_over || block_over {
                    slot.queued_bytes.fetch_sub(byte_len, Ordering::Relaxed);
                    slot.block_bytes.fetch_sub(byte_len, Ordering::Relaxed);
                    if client_seq > 0 {
                        slot.backpressured.store(true, Ordering::Release);
                    }
                    st.input_dedup
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .rollback(dedup_key, block_id, client_seq);
                    return Err(RpcError::new(ErrorCode::Conflict, "in_flight"));
                }

                let item = pending_item.take().unwrap();
                match tx.try_send(item) {
                    Ok(()) => {
                        result_rx = Some(ack_rx);
                        break;
                    }
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        slot.queued_bytes.fetch_sub(byte_len, Ordering::Relaxed);
                        slot.block_bytes.fetch_sub(byte_len, Ordering::Relaxed);
                        if client_seq > 0 {
                            slot.backpressured.store(true, Ordering::Release);
                        }
                        st.input_dedup
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .rollback(dedup_key, block_id, client_seq);
                        return Err(RpcError::new(ErrorCode::Conflict, "in_flight"));
                    }
                    Err(mpsc::error::TrySendError::Closed(returned)) => {
                        slot.queued_bytes.fetch_sub(byte_len, Ordering::Relaxed);
                        slot.block_bytes.fetch_sub(byte_len, Ordering::Relaxed);
                        *slot.worker.lock().unwrap_or_else(|e| e.into_inner()) = None;
                        if attempt == 0 {
                            pending_item = Some(returned);
                            continue;
                        }
                        st.input_dedup
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .rollback(dedup_key, block_id, client_seq);
                        return Err(RpcError::new(
                            ErrorCode::Internal,
                            "subscription input closed",
                        ));
                    }
                }
            }
            result_rx
        };

        match rx_res {
            Some(rx) => rx.await.unwrap_or_else(|_| {
                Err(RpcError::new(ErrorCode::Internal, "input worker cancelled"))
            }),
            None => Err(RpcError::new(ErrorCode::Internal, "input queue unavailable")),
        }
    }

    /// Remove all queues and shared byte counters targeting a killed block,
    /// detaching worker handles immediately so idle workers exit without waiting 60s.
    pub fn purge_block(&self, block_id: &str) {
        let removed: Vec<Arc<QueueSlot>> = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let keys: Vec<(InputDedupKey, String)> = g
                .keys()
                .filter(|(_, bid)| bid == block_id)
                .cloned()
                .collect();
            keys.into_iter().filter_map(|k| g.remove(&k)).collect()
        };
        for slot in removed {
            *slot.worker.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        {
            let mut bg = self.block_bytes.lock().unwrap_or_else(|e| e.into_inner());
            bg.remove(block_id);
        }
    }

    fn detach_worker_if_gen(&self, key: &(InputDedupKey, String), slot: &Arc<QueueSlot>, gen: u64) {
        let mut wg = slot.worker.lock().unwrap_or_else(|e| e.into_inner());
        let matches = wg.as_ref().is_some_and(|w| w.gen == gen);
        if matches {
            *wg = None;
        }
        drop(wg);
        if matches {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.get(key).is_some_and(|s| Arc::ptr_eq(s, slot)) {
                g.remove(key);
            }
        }
    }
}

fn maybe_clear_backpressure(slot: &QueueSlot, rx_len: usize) {
    if !slot.backpressured.load(Ordering::Acquire) {
        return;
    }
    let kb = slot.queued_bytes.load(Ordering::Relaxed);
    let bb = slot.block_bytes.load(Ordering::Relaxed);
    if kb == 0
        || (kb <= LOCAL_SUB_INPUT_MAX_BYTES / 2
            && bb <= BLOCK_INPUT_MAX_BYTES / 2
            && rx_len <= LOCAL_SUB_INPUT_CAP / 2)
    {
        slot.backpressured.store(false, Ordering::Release);
    }
}

async fn run_keyed_input_worker(
    registry: KeyedInputQueues,
    gen: u64,
    st: DaemonState,
    dedup_key: InputDedupKey,
    block_id: String,
    mut rx: mpsc::Receiver<QueuedInput>,
    slot: Arc<QueueSlot>,
) {
    let key = (dedup_key.clone(), block_id.clone());

    loop {
        let item = match tokio::time::timeout(IDLE_WORKER_TIMEOUT, rx.recv()).await {
            Ok(Some(item)) => item,
            Ok(None) => break,
            Err(_) => {
                // Idle timeout: detach only if no submit raced into the channel.
                let mut wg = slot.worker.lock().unwrap_or_else(|e| e.into_inner());
                if let Ok(raced) = rx.try_recv() {
                    drop(wg);
                    raced
                } else {
                    let matches = wg.as_ref().is_some_and(|w| w.gen == gen);
                    if matches {
                        *wg = None;
                    }
                    drop(wg);
                    if matches {
                        let mut g = registry.inner.lock().unwrap_or_else(|e| e.into_inner());
                        if g.get(&key).is_some_and(|s| Arc::ptr_eq(s, &slot)) {
                            g.remove(&key);
                        }
                    }
                    break;
                }
            }
        };

        let item_len = item.bytes.len();
        let enq_res = st.pty.enqueue_input(&block_id, item.bytes).await;

        let pending = match enq_res {
            Ok(p) => p,
            Err(e) => {
                slot.queued_bytes.fetch_sub(item_len, Ordering::Relaxed);
                slot.block_bytes.fetch_sub(item_len, Ordering::Relaxed);
                let err_str = e.to_string();
                st.input_dedup
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .rollback(&dedup_key, &block_id, item.client_seq);
                deliver_ack(
                    item.ack,
                    &slot.fallback_ack,
                    item.client_seq,
                    item_len as u64,
                    false,
                    false,
                    Some(&err_str),
                );
                // Block is dead/unavailable: drain remaining queued items and exit cleanly.
                registry.detach_worker_if_gen(&key, &slot, gen);
                rx.close();
                let mut dedup = st.input_dedup.lock().unwrap_or_else(|e| e.into_inner());
                while let Ok(rem) = rx.try_recv() {
                    let rem_len = rem.bytes.len();
                    slot.queued_bytes.fetch_sub(rem_len, Ordering::Relaxed);
                    slot.block_bytes.fetch_sub(rem_len, Ordering::Relaxed);
                    dedup.rollback(&dedup_key, &block_id, rem.client_seq);
                    deliver_ack(
                        rem.ack,
                        &slot.fallback_ack,
                        rem.client_seq,
                        rem_len as u64,
                        false,
                        false,
                        Some(&err_str),
                    );
                }
                slot.backpressured.store(false, Ordering::Release);
                return;
            }
        };

        let wait_res = pending.wait().await;
        slot.queued_bytes.fetch_sub(item_len, Ordering::Relaxed);
        slot.block_bytes.fetch_sub(item_len, Ordering::Relaxed);
        maybe_clear_backpressure(&slot, rx.len());

        {
            let mut dedup = st.input_dedup.lock().unwrap_or_else(|e| e.into_inner());
            if wait_res.is_ok() {
                dedup.commit(&dedup_key, &block_id, item.client_seq);
            } else {
                dedup.rollback(&dedup_key, &block_id, item.client_seq);
            }
        }

        match wait_res {
            Ok(()) => deliver_ack(
                item.ack,
                &slot.fallback_ack,
                item.client_seq,
                item_len as u64,
                true,
                false,
                None,
            ),
            Err(e) => {
                let err_str = e.to_string();
                deliver_ack(
                    item.ack,
                    &slot.fallback_ack,
                    item.client_seq,
                    item_len as u64,
                    false,
                    false,
                    Some(&err_str),
                );
                registry.detach_worker_if_gen(&key, &slot, gen);
                rx.close();
                let mut dedup = st.input_dedup.lock().unwrap_or_else(|e| e.into_inner());
                while let Ok(rem) = rx.try_recv() {
                    let rem_len = rem.bytes.len();
                    slot.queued_bytes.fetch_sub(rem_len, Ordering::Relaxed);
                    slot.block_bytes.fetch_sub(rem_len, Ordering::Relaxed);
                    dedup.rollback(&dedup_key, &block_id, rem.client_seq);
                    deliver_ack(
                        rem.ack,
                        &slot.fallback_ack,
                        rem.client_seq,
                        rem_len as u64,
                        false,
                        false,
                        Some(&err_str),
                    );
                }
                slot.backpressured.store(false, Ordering::Release);
                return;
            }
        }
    }

    slot.backpressured.store(false, Ordering::Release);
    registry.detach_worker_if_gen(&key, &slot, gen);
}
