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

struct DedupWindow {
    order: VecDeque<u64>,
    seen: HashSet<u64>,
    last_used: Instant,
}

impl DedupWindow {
    fn new(now: Instant) -> Self {
        Self {
            order: VecDeque::with_capacity(64),
            seen: HashSet::with_capacity(64),
            last_used: now,
        }
    }

    fn contains(&self, seq: u64) -> bool {
        self.seen.contains(&seq)
    }

    fn insert(&mut self, seq: u64, now: Instant) {
        self.last_used = now;
        if self.seen.insert(seq) {
            self.order.push_back(seq);
            while self.order.len() > MAX_SEQS_PER_KEY {
                if let Some(old) = self.order.pop_front() {
                    self.seen.remove(&old);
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
            if now.duration_since(win.last_used) > ENTRY_TTL {
                self.entries.remove(&key);
                return false;
            }
            if win.contains(client_seq) {
                win.last_used = now;
                return true;
            }
        }
        false
    }

    /// Atomically check and reserve a non-zero `client_seq` for `(client_id, block_id)`.
    ///
    /// Returns `true` if newly reserved (caller should proceed with PTY write and call
    /// `rollback` on write error), or `false` if already seen/in-flight (duplicate!).
    /// Always returns `true` for `client_seq == 0` without recording.
    pub fn try_reserve(&mut self, client_id: &str, block_id: &str, client_seq: u64) -> bool {
        if client_seq == 0 || client_id.is_empty() || block_id.is_empty() {
            return true;
        }
        let now = Instant::now();
        let key = (client_id.to_string(), block_id.to_string());
        if let Some(win) = self.entries.get_mut(&key) {
            if now.duration_since(win.last_used) > ENTRY_TTL {
                self.entries.remove(&key);
            } else if win.contains(client_seq) {
                win.last_used = now;
                return false;
            }
        }
        if self.entries.len() >= MAX_KEYS {
            self.evict_stale(now);
        }
        let win = self.entries.entry(key).or_insert_with(|| DedupWindow::new(now));
        win.insert(client_seq, now);
        true
    }

    /// Remove a previously reserved `client_seq` after a failed PTY write so the
    /// client can retry cleanly once the block recovers or wakes.
    pub fn rollback(&mut self, client_id: &str, block_id: &str, client_seq: u64) {
        if client_seq == 0 || client_id.is_empty() || block_id.is_empty() {
            return;
        }
        let key = (client_id.to_string(), block_id.to_string());
        if let Some(win) = self.entries.get_mut(&key) {
            if win.seen.remove(&client_seq) {
                if let Some(pos) = win.order.iter().position(|&s| s == client_seq) {
                    win.order.remove(pos);
                }
            }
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
        win.insert(client_seq, now);
    }

    /// Remove all dedup windows for a killed block so dead IDs never linger.
    pub fn purge_block(&mut self, block_id: &str) {
        self.entries.retain(|(_, bid), _| bid != block_id);
    }

    fn evict_stale(&mut self, now: Instant) {
        self.entries.retain(|_, w| now.duration_since(w.last_used) <= ENTRY_TTL);
        while self.entries.len() >= MAX_KEYS {
            let Some(oldest_key) = self
                .entries
                .iter()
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
    fn try_reserve_and_rollback_prevent_concurrent_double_write() {
        let mut c = InputDedupCache::new();
        assert!(c.try_reserve("cli-a", "blk-1", 42));
        // Second concurrent attempt with same seq is rejected atomically.
        assert!(!c.try_reserve("cli-a", "blk-1", 42));
        // Rollback after failed PTY write allows clean retry.
        c.rollback("cli-a", "blk-1", 42);
        assert!(c.try_reserve("cli-a", "blk-1", 42));
        // Seq 0 always succeeds without recording.
        assert!(c.try_reserve("cli-a", "blk-1", 0));
        assert!(c.try_reserve("cli-a", "blk-1", 0));
    }
}
