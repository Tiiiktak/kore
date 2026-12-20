//! Bounded `(client_id, block_id)` input sequence deduplication cache for `TERM_INPUT`.
//!
//! Guarantees at-most-once PTY write semantics across same-connection retries AND
//! WebSocket reconnects (when the client presents its stable `client_id` via `hello`),
//! while allowing unsequenced writes (`client_seq == 0`) and cleanly isolating fresh
//! client restarts (new `client_id`) and failed writes (not recorded on error).

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

const MAX_SEQS_PER_KEY: usize = 512;
const MAX_KEYS: usize = 4096;
const ENTRY_TTL: Duration = Duration::from_secs(300);

/// Outcome of atomically reserving a `client_seq` in `InputDedupCache`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReserveVerdict {
    /// Fresh sequence number: caller now owns the reservation and MUST call
    /// `commit` after the write completes or `rollback` if it fails/is cancelled
    /// before reaching the PTY writer.
    Accept,
    /// Already committed within the 512-entry window: reply `ok:true, deduped:true`.
    Duplicate,
    /// Currently reserved and in-flight (or all 512 slots are in-flight): reply
    /// `ok:false, deduped:false, error:"in_flight"` per PROTOCOL_V2 §2.1.1 so the
    /// client keeps and retries it rather than discarding un-written input.
    InFlight,
}

struct DedupWindow {
    order: VecDeque<u64>,
    committed: HashSet<u64>,
    in_flight: HashSet<u64>,
    last_used: Instant,
}

impl DedupWindow {
    fn new(now: Instant) -> Self {
        Self {
            order: VecDeque::with_capacity(64),
            committed: HashSet::with_capacity(64),
            in_flight: HashSet::with_capacity(16),
            last_used: now,
        }
    }

    fn contains_committed(&self, seq: u64) -> bool {
        self.committed.contains(&seq)
    }

    fn commit(&mut self, seq: u64, now: Instant) {
        self.last_used = now;
        self.in_flight.remove(&seq);
        if self.committed.insert(seq) {
            self.order.push_back(seq);
            while self.order.len() > MAX_SEQS_PER_KEY {
                if let Some(old) = self.order.pop_front() {
                    self.committed.remove(&old);
                }
            }
        }
    }
}

/// Thread-safe (wrap in `Mutex`) bounded LRU + TTL cache keyed by `(client_id, block_id)`.
#[derive(Default)]
pub struct InputDedupCache {
    entries: HashMap<(String, String), DedupWindow>,
}

impl InputDedupCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Check whether a non-zero `client_seq` has already been successfully written
    /// for `(client_id, block_id)`. Always returns `false` for `client_seq == 0`.
    pub fn is_duplicate(&mut self, client_id: &str, block_id: &str, client_seq: u64) -> bool {
        if client_seq == 0 || client_id.is_empty() || block_id.is_empty() {
            return false;
        }
        let now = Instant::now();
        let key = (client_id.to_string(), block_id.to_string());
        if let Some(win) = self.entries.get_mut(&key) {
            if now.duration_since(win.last_used) > ENTRY_TTL && win.in_flight.is_empty() {
                self.entries.remove(&key);
                return false;
            }
            if win.contains_committed(client_seq) {
                win.last_used = now;
                return true;
            }
        }
        false
    }

    /// Atomically reserve a non-zero `client_seq` for `(client_id, block_id)`.
    ///
    /// - Returns `ReserveVerdict::Accept` when newly reserved (caller MUST call
    ///   `commit` after `write_input_acked` succeeds, or `rollback` on failure/cancel).
    /// - Returns `ReserveVerdict::Duplicate` ONLY after `commit` has succeeded.
    /// - Returns `ReserveVerdict::InFlight` while the original attempt is still in-flight
    ///   (or if all 512 slots are currently in-flight), preventing false `deduped:true`
    ///   acknowledgements before bytes are committed.
    /// - Always returns `ReserveVerdict::Accept` for `client_seq == 0` without recording.
    pub fn reserve(&mut self, client_id: &str, block_id: &str, client_seq: u64) -> ReserveVerdict {
        if client_seq == 0 || client_id.is_empty() || block_id.is_empty() {
            return ReserveVerdict::Accept;
        }
        let now = Instant::now();
        let key = (client_id.to_string(), block_id.to_string());
        if let Some(win) = self.entries.get_mut(&key) {
            if now.duration_since(win.last_used) > ENTRY_TTL && win.in_flight.is_empty() {
                self.entries.remove(&key);
            } else if win.contains_committed(client_seq) {
                win.last_used = now;
                return ReserveVerdict::Duplicate;
            } else if win.in_flight.contains(&client_seq)
                || win.in_flight.len() >= MAX_SEQS_PER_KEY
            {
                win.last_used = now;
                return ReserveVerdict::InFlight;
            }
        }
        if self.entries.len() >= MAX_KEYS {
            self.evict_stale(now);
        }
        let win = self.entries.entry(key).or_insert_with(|| DedupWindow::new(now));
        win.last_used = now;
        win.in_flight.insert(client_seq);
        ReserveVerdict::Accept
    }

    /// Commit a previously reserved `client_seq` after the PTY write succeeded.
    pub fn commit(&mut self, client_id: &str, block_id: &str, client_seq: u64) {
        if client_seq == 0 || client_id.is_empty() || block_id.is_empty() {
            return;
        }
        let now = Instant::now();
        let key = (client_id.to_string(), block_id.to_string());
        if let Some(win) = self.entries.get_mut(&key) {
            win.commit(client_seq, now);
        }
    }

    /// Remove an in-flight reservation after a failed or cancelled PTY write so the
    /// client can retry cleanly. Never removes an already-committed `client_seq`.
    pub fn rollback(&mut self, client_id: &str, block_id: &str, client_seq: u64) {
        if client_seq == 0 || client_id.is_empty() || block_id.is_empty() {
            return;
        }
        let key = (client_id.to_string(), block_id.to_string());
        if let Some(win) = self.entries.get_mut(&key) {
            win.in_flight.remove(&client_seq);
        }
    }

    /// Record a successfully executed non-zero `client_seq` for `(client_id, block_id)`.
    /// Call ONLY after `pty.write_input(...)` succeeds so transient failures can be retried.
    #[allow(dead_code)]
    pub fn record_success(&mut self, client_id: &str, block_id: &str, client_seq: u64) {
        if client_seq == 0 || client_id.is_empty() || block_id.is_empty() {
            return;
        }
        let now = Instant::now();
        if self.entries.len() >= MAX_KEYS {
            self.evict_stale(now);
        }
        let key = (client_id.to_string(), block_id.to_string());
        let win = self.entries.entry(key).or_insert_with(|| DedupWindow::new(now));
        win.commit(client_seq, now);
    }

    /// Remove all dedup windows for a killed block so dead IDs never linger.
    pub fn purge_block(&mut self, block_id: &str) {
        self.entries.retain(|(_, bid), _| bid != block_id);
    }

    fn evict_stale(&mut self, now: Instant) {
        self.entries
            .retain(|_, w| !w.in_flight.is_empty() || now.duration_since(w.last_used) <= ENTRY_TTL);
        while self.entries.len() >= MAX_KEYS {
            let Some(oldest_key) = self
                .entries
                .iter()
                .filter(|(_, w)| w.in_flight.is_empty())
                .min_by_key(|(_, w)| w.last_used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.entries.remove(&oldest_key);
        }
    }
}

/// Validate a client-supplied `client_id` / `reconnect_token` before binding it to a WS session.
pub fn sanitize_client_id(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 128 {
        return None;
    }
    if s.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
    {
        Some(s.to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedup_scopes_by_client_and_block_and_ignores_zero() {
        let mut c = InputDedupCache::new();
        // seq 0 is unsequenced -> never deduped
        assert!(!c.is_duplicate("cli-a", "blk-1", 0));
        c.record_success("cli-a", "blk-1", 0);
        assert!(!c.is_duplicate("cli-a", "blk-1", 0));

        // Same client + same block -> deduped after record_success
        assert!(!c.is_duplicate("cli-a", "blk-1", 7));
        c.record_success("cli-a", "blk-1", 7);
        assert!(c.is_duplicate("cli-a", "blk-1", 7));

        // Different client (restart / another device) -> NOT deduped
        assert!(!c.is_duplicate("cli-b", "blk-1", 7));
        // Different block -> NOT deduped
        assert!(!c.is_duplicate("cli-a", "blk-2", 7));

        // Purging killed block clears its entries
        c.purge_block("blk-1");
        assert!(!c.is_duplicate("cli-a", "blk-1", 7));
    }

    #[test]
    fn sliding_window_evicts_beyond_512_entries() {
        let mut c = InputDedupCache::new();
        for seq in 1..=600 {
            c.record_success("cli-a", "blk-1", seq);
        }
        assert!(!c.is_duplicate("cli-a", "blk-1", 1));
        assert!(c.is_duplicate("cli-a", "blk-1", 600));
        assert!(c.is_duplicate("cli-a", "blk-1", 600 - 511));
    }

    #[test]
    fn sanitize_client_id_rejects_empty_long_and_control_chars() {
        assert_eq!(sanitize_client_id("mac-app:8f3a_1.0"), Some("mac-app:8f3a_1.0".into()));
        assert_eq!(sanitize_client_id(""), None);
        assert_eq!(sanitize_client_id("bad id with space"), None);
        assert_eq!(sanitize_client_id(&"a".repeat(129)), None);
    }

    #[test]
    fn reserve_in_flight_commit_and_rollback_semantics() {
        let mut c = InputDedupCache::new();
        assert_eq!(c.reserve("cli-a", "blk-1", 42), ReserveVerdict::Accept);
        // Replay while still in-flight MUST return InFlight (never Duplicate).
        assert_eq!(c.reserve("cli-a", "blk-1", 42), ReserveVerdict::InFlight);
        // Rollback after failed/cancelled write allows clean retry.
        c.rollback("cli-a", "blk-1", 42);
        assert_eq!(c.reserve("cli-a", "blk-1", 42), ReserveVerdict::Accept);
        // Commit transitions to Duplicate; subsequent rollback is a no-op.
        c.commit("cli-a", "blk-1", 42);
        assert_eq!(c.reserve("cli-a", "blk-1", 42), ReserveVerdict::Duplicate);
        c.rollback("cli-a", "blk-1", 42);
        assert_eq!(c.reserve("cli-a", "blk-1", 42), ReserveVerdict::Duplicate);
        // Seq 0 always succeeds without recording.
        assert_eq!(c.reserve("cli-a", "blk-1", 0), ReserveVerdict::Accept);
        assert_eq!(c.reserve("cli-a", "blk-1", 0), ReserveVerdict::Accept);
    }

    #[test]
    fn rv2_lru_eviction_drops_in_flight_reservation() {
        let mut c = InputDedupCache::new();
        assert_eq!(c.reserve("cli-old", "blk-1", 7), ReserveVerdict::Accept);
        std::thread::sleep(std::time::Duration::from_millis(2));
        for i in 0..MAX_KEYS {
            let _ = c.reserve(&format!("cli-{i}"), "blk-x", 1);
            c.commit(&format!("cli-{i}"), "blk-x", 1);
        }
        // Original seq 7 is still being written; a replay must not be Accept.
        let replay = c.reserve("cli-old", "blk-1", 7);
        c.commit("cli-old", "blk-1", 7);
        assert_ne!(
            replay,
            ReserveVerdict::Accept,
            "in-flight seq evicted; replay accepted -> double write"
        );
    }

    #[test]
    fn rv2_lru_eviction_with_all_in_flight_keys_preserves_oldest() {
        let mut c = InputDedupCache::new();
        assert_eq!(c.reserve("cli-old", "blk-1", 7), ReserveVerdict::Accept);
        std::thread::sleep(std::time::Duration::from_millis(2));
        for i in 0..MAX_KEYS {
            let _ = c.reserve(&format!("cli-{i}"), "blk-x", 1);
        }
        let replay = c.reserve("cli-old", "blk-1", 7);
        c.commit("cli-old", "blk-1", 7);
        assert_eq!(replay, ReserveVerdict::InFlight);
    }
}
