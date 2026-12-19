//! Daemon-scoped FIFO input queues keyed by `(client_id, block_id)`.
//!
//! Keeping input queues on `DaemonState` (rather than per-subscription) guarantees:
//! - Strict `client_seq` FIFO ordering across WS reconnects (F1): new input on
//!   session B queues behind session A's already-reserved items instead of
//!   overtaking them on rollback.
//! - Same-connection resubscribe never cancels in-flight writes and routes
//!   subsequent `term_input_ack` frames to the latest active subscription outbox (F2).
//! - A per-key rejection barrier prevents smaller later seqs from overtaking an
//!   earlier seq rejected for byte-budget or queue-full backpressure (F3).
//! - Exact `fetch_add` / `fetch_sub` byte accounting avoids `AtomicUsize::fetch_update` (F6).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use serde_json::json;
use tokio::sync::mpsc;

use crate::server::DaemonState;
use crate::ws::dedup::ReserveVerdict;
use crate::ws::outbox::{OutboxTier, PriorityOutbox};

/// Bounded FIFO input queue per `(client_id, block_id)` (>= Apple client's 256-item window).
pub const LOCAL_SUB_INPUT_CAP: usize = 256;
/// Bounded byte budget per `(client_id, block_id)` input queue (8 MiB).
pub const LOCAL_SUB_INPUT_MAX_BYTES: usize = 8 * 1024 * 1024;
const IDLE_WORKER_TIMEOUT: Duration = Duration::from_secs(60);

struct QueuedInput {
    client_seq: u64,
    bytes: Bytes,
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
    ) {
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
        self.outbox.send_json(OutboxTier::Critical, &msg);
    }
}

struct QueueHandle {
    gen: u64,
    tx: mpsc::Sender<QueuedInput>,
    queued_bytes: Arc<AtomicUsize>,
    ack_target: Arc<Mutex<AckTarget>>,
    /// If a sequenced item was rejected due to byte-budget or queue-full backpressure,
    /// stores `(rejected_seq, reason)` so no higher seq can overtake it until
    /// `<= rejected_seq` is accepted (or the queue drains completely).
    rejected_barrier: Arc<Mutex<Option<(u64, &'static str)>>>,
}

/// Thread-safe registry of active `(client_id, block_id)` FIFO input queues.
#[derive(Clone, Default)]
pub struct KeyedInputQueues {
    inner: Arc<Mutex<HashMap<(String, String), QueueHandle>>>,
    next_gen: Arc<AtomicU64>,
}

impl KeyedInputQueues {
    pub fn new() -> Self {
        Self::default()
    }

    /// Update the active ACK target for an existing `(client_id, block_id)` queue
    /// (called on `sub` / resubscribe / reconnect so in-flight writes deliver their
    /// `term_input_ack` to the newest subscription outbox).
    pub fn bind_ack_target(&self, client_id: &str, block_id: &str, target: AckTarget) {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(handle) = g.get(&(client_id.to_string(), block_id.to_string())) {
            *handle.ack_target.lock().unwrap_or_else(|e| e.into_inner()) = target;
        }
    }

    /// Submit one `TERM_INPUT` frame for `(client_id, block_id)`.
    ///
    /// Performs atomic `InputDedupCache::reserve`, checks the F3 ordering barrier
    /// and byte/count limits, and enqueues onto the daemon-scoped FIFO worker for
    /// `(client_id, block_id)`. Sends immediate ACKs for empty, duplicate,
    /// in-flight, or rejected frames.
    pub fn submit(
        &self,
        st: &DaemonState,
        client_id: &str,
        block_id: &str,
        target: AckTarget,
        client_seq: u64,
        bytes: Bytes,
    ) {
        if bytes.is_empty() {
            target.send_ack(client_seq, true, false, None);
            return;
        }

        // Always update the active ACK sink first so any in-flight items from a
        // prior subscription/connection deliver their ACKs here (F1/F2).
        self.bind_ack_target(client_id, block_id, target.clone());

        let verdict = st
            .input_dedup
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reserve(client_id, block_id, client_seq);
        match verdict {
            ReserveVerdict::Duplicate => {
                target.send_ack(client_seq, true, true, None);
                return;
            }
            ReserveVerdict::InFlight => {
                target.send_ack(client_seq, false, false, Some("in_flight"));
                return;
            }
            ReserveVerdict::Accept => {}
        }

        let (tx, queued_bytes, rejected_barrier) =
            self.get_or_spawn(st, client_id, block_id, target.clone());

        let byte_len = bytes.len();
        let mut barrier_guard = rejected_barrier.lock().unwrap_or_else(|e| e.into_inner());
        if client_seq > 0 {
            if let Some((blocked_seq, reason)) = *barrier_guard {
                if client_seq > blocked_seq {
                    drop(barrier_guard);
                    st.input_dedup
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .rollback(client_id, block_id, client_seq);
                    target.send_ack(client_seq, false, false, Some(reason));
                    return;
                }
            }
        }

        let prev_bytes = queued_bytes.fetch_add(byte_len, Ordering::Relaxed);
        let over_budget =
            prev_bytes > 0 && prev_bytes.saturating_add(byte_len) > LOCAL_SUB_INPUT_MAX_BYTES;
        let send_err = if over_budget {
            Some("input queue byte budget exceeded")
        } else {
            match tx.try_send(QueuedInput { client_seq, bytes }) {
                Ok(()) => {
                    if client_seq > 0 {
                        if let Some((blocked_seq, _)) = *barrier_guard {
                            if client_seq <= blocked_seq {
                                *barrier_guard = None;
                            }
                        }
                    }
                    return;
                }
                Err(mpsc::error::TrySendError::Full(_)) => Some("input queue full"),
                Err(mpsc::error::TrySendError::Closed(_)) => Some("subscription input closed"),
            }
        };

        let err_msg = send_err.unwrap();
        queued_bytes.fetch_sub(byte_len, Ordering::Relaxed);
        if client_seq > 0 && matches!(err_msg, "input queue byte budget exceeded" | "input queue full") {
            let next_blocked = match *barrier_guard {
                Some((cur, _)) => cur.min(client_seq),
                None => client_seq,
            };
            *barrier_guard = Some((next_blocked, err_msg));
        }
        drop(barrier_guard);

        st.input_dedup
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rollback(client_id, block_id, client_seq);
        target.send_ack(client_seq, false, false, Some(err_msg));
    }

    /// Remove all queues targeting a killed block.
    pub fn purge_block(&self, block_id: &str) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|(_, bid), _| bid != block_id);
    }

    fn get_or_spawn(
        &self,
        st: &DaemonState,
        client_id: &str,
        block_id: &str,
        target: AckTarget,
    ) -> (
        mpsc::Sender<QueuedInput>,
        Arc<AtomicUsize>,
        Arc<Mutex<Option<(u64, &'static str)>>>,
    ) {
        let key = (client_id.to_string(), block_id.to_string());
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = g.get(&key) {
            if !existing.tx.is_closed() {
                *existing.ack_target.lock().unwrap_or_else(|e| e.into_inner()) = target;
                return (
                    existing.tx.clone(),
                    Arc::clone(&existing.queued_bytes),
                    Arc::clone(&existing.rejected_barrier),
                );
            }
        }

        let gen = self.next_gen.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = mpsc::channel::<QueuedInput>(LOCAL_SUB_INPUT_CAP);
        let queued_bytes = Arc::new(AtomicUsize::new(0));
        let ack_target = Arc::new(Mutex::new(target));
        let rejected_barrier = Arc::new(Mutex::new(None));

        g.insert(
            key.clone(),
            QueueHandle {
                gen,
                tx: tx.clone(),
                queued_bytes: Arc::clone(&queued_bytes),
                ack_target: Arc::clone(&ack_target),
                rejected_barrier: Arc::clone(&rejected_barrier),
            },
        );
        drop(g);

        let registry = self.clone();
        let st_bg = st.clone();
        let cid = client_id.to_string();
        let bid = block_id.to_string();
        let qb_bg = Arc::clone(&queued_bytes);
        let ack_bg = Arc::clone(&ack_target);
        let bar_bg = Arc::clone(&rejected_barrier);

        tokio::spawn(async move {
            run_keyed_input_worker(registry, gen, st_bg, cid, bid, rx, qb_bg, ack_bg, bar_bg).await;
        });

        (tx, queued_bytes, rejected_barrier)
    }

    fn remove_if_gen(&self, key: &(String, String), gen: u64) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.get(key).is_some_and(|h| h.gen == gen) {
            g.remove(key);
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_keyed_input_worker(
    registry: KeyedInputQueues,
    gen: u64,
    st: DaemonState,
    client_id: String,
    block_id: String,
    mut rx: mpsc::Receiver<QueuedInput>,
    queued_bytes: Arc<AtomicUsize>,
    ack_target: Arc<Mutex<AckTarget>>,
    rejected_barrier: Arc<Mutex<Option<(u64, &'static str)>>>,
) {
    let key = (client_id.clone(), block_id.clone());

    loop {
        let item = match tokio::time::timeout(IDLE_WORKER_TIMEOUT, rx.recv()).await {
            Ok(Some(item)) => item,
            Ok(None) => break,
            Err(_) => {
                // Idle timeout: remove from map only if nothing raced into the channel.
                let mut g = registry.inner.lock().unwrap_or_else(|e| e.into_inner());
                if let Ok(raced) = rx.try_recv() {
                    drop(g);
                    raced
                } else {
                    if g.get(&key).is_some_and(|h| h.gen == gen) {
                        g.remove(&key);
                    }
                    break;
                }
            }
        };

        let item_len = item.bytes.len();
        let enq_res = st.pty.enqueue_input(&block_id, item.bytes).await;
        queued_bytes.fetch_sub(item_len, Ordering::Relaxed);

        let pending = match enq_res {
            Ok(p) => p,
            Err(e) => {
                let err_str = e.to_string();
                st.input_dedup
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .rollback(&client_id, &block_id, item.client_seq);
                let target = ack_target.lock().unwrap_or_else(|e| e.into_inner()).clone();
                target.send_ack(item.client_seq, false, false, Some(&err_str));
                // Block is dead/unavailable: drain remaining queued items and exit cleanly.
                registry.remove_if_gen(&key, gen);
                rx.close();
                let mut dedup = st.input_dedup.lock().unwrap_or_else(|e| e.into_inner());
                while let Ok(rem) = rx.try_recv() {
                    queued_bytes.fetch_sub(rem.bytes.len(), Ordering::Relaxed);
                    dedup.rollback(&client_id, &block_id, rem.client_seq);
                    target.send_ack(rem.client_seq, false, false, Some(&err_str));
                }
                *rejected_barrier.lock().unwrap_or_else(|e| e.into_inner()) = None;
                return;
            }
        };

        let wait_res = pending.wait().await;
        {
            let mut dedup = st.input_dedup.lock().unwrap_or_else(|e| e.into_inner());
            if wait_res.is_ok() {
                dedup.commit(&client_id, &block_id, item.client_seq);
            } else {
                dedup.rollback(&client_id, &block_id, item.client_seq);
            }
        }

        let target = ack_target.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match wait_res {
            Ok(()) => target.send_ack(item.client_seq, true, false, None),
            Err(e) => {
                let err_str = e.to_string();
                target.send_ack(item.client_seq, false, false, Some(&err_str));
                registry.remove_if_gen(&key, gen);
                rx.close();
                let mut dedup = st.input_dedup.lock().unwrap_or_else(|e| e.into_inner());
                while let Ok(rem) = rx.try_recv() {
                    queued_bytes.fetch_sub(rem.bytes.len(), Ordering::Relaxed);
                    dedup.rollback(&client_id, &block_id, rem.client_seq);
                    target.send_ack(rem.client_seq, false, false, Some(&err_str));
                }
                *rejected_barrier.lock().unwrap_or_else(|e| e.into_inner()) = None;
                return;
            }
        }
    }

    registry.remove_if_gen(&key, gen);
}
