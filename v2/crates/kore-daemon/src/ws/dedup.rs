//! Bounded `(InputDedupKey, block_id)` input sequence deduplication cache for
//! `TERM_INPUT`, `term_input`, `kore.terminal.write`, and `block.event`
//! (`PROTOCOL_V2.md` §2.1.1 & §Input dedup identity).
//!
//! Backed directly by [`kore_proto::object_model::InputDedupWindow`] so every
//! input path shares one reserve/commit/rollback state machine:
//! - `client_seq == 0`: unsequenced, always `Write` (never recorded).
//! - Already committed `client_seq > 0`: `Duplicate` (`ok: true, deduped: true`).
//! - Still in-flight `client_seq > 0` (or all 512 slots in-flight): `InFlight`
//!   (`ok: false, deduped: false, error: "in_flight"` on data; `conflict/"in_flight"` on RPC).
//! - Keyed by structured [`InputDedupKey`] (`(PrincipalIdentity, instance_id)` or `ClientId`)
//!   so cross-reconnect dedup survives new `client_id`s without ever colliding across principals.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use kore_proto::object_model::{InputDedupKey, InputDedupWindow, InputVerdict};

const MAX_KEYS: usize = 4096;
const ENTRY_TTL: Duration = Duration::from_secs(300);

struct CacheEntry {
    window: InputDedupWindow,
    last_used: Instant,
}

impl CacheEntry {
    fn new(now: Instant) -> Self {
        Self {
            window: InputDedupWindow::default(),
            last_used: now,
        }
    }
}

/// Thread-safe (wrap in `Mutex`) bounded LRU + TTL cache keyed by `(InputDedupKey, block_id)`.
#[derive(Default)]
pub struct InputDedupCache {
    entries: HashMap<(InputDedupKey, String), CacheEntry>,
}

impl InputDedupCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Atomically inspect and reserve `client_seq` for `(key, block_id)`.
    ///
    /// Call [`Self::commit`] once the PTY write succeeds, or [`Self::rollback`]
    /// if the write fails or is cancelled.
    pub fn reserve(
        &mut self,
        key: &InputDedupKey,
        block_id: &str,
        client_seq: u64,
    ) -> InputVerdict {
        if client_seq == 0 || block_id.is_empty() {
            return InputVerdict::Write;
        }
        let now = Instant::now();
        let cache_key = (key.clone(), block_id.to_string());
        if let Some(entry) = self.entries.get_mut(&cache_key) {
            // An entry holding a write still in flight is never expired: its
            // reservation must outlive the write (PR #12, section 2.1.1).
            if now.duration_since(entry.last_used) > ENTRY_TTL && !entry.window.has_in_flight() {
                self.entries.remove(&cache_key);
            } else {
                entry.last_used = now;
                return entry.window.reserve(client_seq);
            }
        }
        if self.entries.len() >= MAX_KEYS {
            self.evict_stale(now);
        }
        let entry = self
            .entries
            .entry(cache_key)
            .or_insert_with(|| CacheEntry::new(now));
        entry.last_used = now;
        entry.window.reserve(client_seq)
    }

    /// Mark a previously reserved `client_seq` as durably written.
    pub fn commit(&mut self, key: &InputDedupKey, block_id: &str, client_seq: u64) {
        if client_seq == 0 || block_id.is_empty() {
            return;
        }
        let cache_key = (key.clone(), block_id.to_string());
        if let Some(entry) = self.entries.get_mut(&cache_key) {
            entry.last_used = Instant::now();
            entry.window.commit(client_seq);
        }
    }

    /// Release a previously reserved (uncommitted) `client_seq` after a failed write
    /// so the client's retry executes cleanly.
    pub fn rollback(&mut self, key: &InputDedupKey, block_id: &str, client_seq: u64) {
        if client_seq == 0 || block_id.is_empty() {
            return;
        }
        let cache_key = (key.clone(), block_id.to_string());
        if let Some(entry) = self.entries.get_mut(&cache_key) {
            entry.window.rollback(client_seq);
        }
    }

    /// Remove all dedup windows for a closed block so dead IDs never linger.
    pub fn purge_block(&mut self, block_id: &str) {
        self.entries.retain(|(_, bid), _| bid != block_id);
    }

    fn evict_stale(&mut self, now: Instant) {
        self.entries
            .retain(|_, e| e.window.has_in_flight() || now.duration_since(e.last_used) <= ENTRY_TTL);
        while self.entries.len() >= MAX_KEYS {
            // LRU never drops a reservation still in flight, or a replay of
            // it would be written twice.
            let Some(oldest_key) = self
                .entries
                .iter()
                .filter(|(_, e)| !e.window.has_in_flight())
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.entries.remove(&oldest_key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kore_proto::object_model::{input_dedup_key, ClientId, PrincipalIdentity};

    #[test]
    fn dedup_scopes_by_principal_and_instance_and_distinguishes_in_flight() {
        let mut c = InputDedupCache::new();
        let p_alice = PrincipalIdentity::Token {
            token_id: "tok-a".into(),
        };
        let p_bob = PrincipalIdentity::Token {
            token_id: "tok-b".into(),
        };
        let k_alice = input_dedup_key(&p_alice, Some("tab-1"), &ClientId::new("client:1"));
        let k_alice_reconn = input_dedup_key(&p_alice, Some("tab-1"), &ClientId::new("client:2"));
        let k_bob = input_dedup_key(&p_bob, Some("tab-1"), &ClientId::new("client:3"));

        // Unsequenced (0) always writes
        assert_eq!(c.reserve(&k_alice, "block:1", 0), InputVerdict::Write);
        assert_eq!(c.reserve(&k_alice, "block:1", 0), InputVerdict::Write);

        // First reserve -> Write; concurrent duplicate before commit -> InFlight!
        assert_eq!(c.reserve(&k_alice, "block:1", 7), InputVerdict::Write);
        assert_eq!(
            c.reserve(&k_alice_reconn, "block:1", 7),
            InputVerdict::InFlight
        );
        // Same instance_id under different principal is completely isolated
        assert_eq!(c.reserve(&k_bob, "block:1", 7), InputVerdict::Write);
        c.commit(&k_bob, "block:1", 7);

        // Rollback allows retry; commit makes subsequent attempts Duplicate across new client_id
        c.rollback(&k_alice, "block:1", 7);
        assert_eq!(
            c.reserve(&k_alice_reconn, "block:1", 7),
            InputVerdict::Write
        );
        c.commit(&k_alice_reconn, "block:1", 7);
        assert_eq!(c.reserve(&k_alice, "block:1", 7), InputVerdict::Duplicate);
        assert_eq!(
            c.reserve(&k_alice_reconn, "block:1", 7),
            InputVerdict::Duplicate
        );

        // Different block is independent
        assert_eq!(c.reserve(&k_alice, "block:2", 7), InputVerdict::Write);

        // Purge clears block
        c.purge_block("block:1");
        assert_eq!(c.reserve(&k_alice, "block:1", 7), InputVerdict::Write);
    }

    #[test]
    fn sliding_window_evicts_committed_beyond_512_entries() {
        let mut c = InputDedupCache::new();
        let k = InputDedupKey::Client(ClientId::new("client:1"));
        for seq in 1..=600 {
            assert_eq!(c.reserve(&k, "block:1", seq), InputVerdict::Write);
            c.commit(&k, "block:1", seq);
        }
        assert_eq!(c.reserve(&k, "block:1", 600), InputVerdict::Duplicate);
        assert_eq!(c.reserve(&k, "block:1", 600 - 511), InputVerdict::Duplicate);
        assert_eq!(c.reserve(&k, "block:1", 1), InputVerdict::Write);
    }

    #[test]
    fn rv2_lru_eviction_keeps_in_flight_reservation() {
        let mut c = InputDedupCache::new();
        let old = InputDedupKey::Client(ClientId::new("client:old"));
        assert_eq!(c.reserve(&old, "block:1", 7), InputVerdict::Write);
        std::thread::sleep(std::time::Duration::from_millis(2));
        for i in 0..MAX_KEYS {
            let k = InputDedupKey::Client(ClientId::new(format!("client:{i}")));
            let _ = c.reserve(&k, "block:x", 1);
            c.commit(&k, "block:x", 1);
        }
        // seq 7 is still being written; a replay must not be written again.
        assert_eq!(c.reserve(&old, "block:1", 7), InputVerdict::InFlight);
    }

    #[test]
    fn rv2_lru_eviction_with_all_in_flight_keys_preserves_oldest() {
        let mut c = InputDedupCache::new();
        let old = InputDedupKey::Client(ClientId::new("client:old"));
        assert_eq!(c.reserve(&old, "block:1", 7), InputVerdict::Write);
        std::thread::sleep(std::time::Duration::from_millis(2));
        for i in 0..MAX_KEYS {
            let k = InputDedupKey::Client(ClientId::new(format!("client:{i}")));
            let _ = c.reserve(&k, "block:x", 1);
        }
        assert_eq!(c.reserve(&old, "block:1", 7), InputVerdict::InFlight);
    }
}
