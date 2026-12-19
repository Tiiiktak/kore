//! Real 4-tier priority WebSocket outbox (`Tier 0 > Tier 1 > Tier 2 > Tier 3`)
//! with strict per-`sub_id` FIFO across `focus` transitions and explicit
//! `seq_gap` resync signaling on terminal frame eviction.
//!
//! Ensures keystroke ACKs, Pongs, Hello, UiPrompt, and OpenUrl (Tier 0) and the
//! currently focused terminal pane (Tier 1) ALWAYS preempt flooding background
//! panes (Tier 2) and bulk lazy scrollback chunks (Tier 3), while guaranteeing:
//! 1. All queued frames for any `sub_id` live in a single tier at all times so
//!    `focus` switches NEVER let live `TERM_DATA` overtake `geom`/`TERM_VIEWPORT`
//!    or `TERM_RESUME_ACK` + delta `TERM_DATA`.
//! 2. Overflowing a bounded terminal tier (256 frames) never silently drops
//!    stream bytes: it purges stale frames of the evicted `sub_id`, suppresses
//!    further `TERM_DATA` for that `sub_id`, and wakes its pump to emit an
//!    explicit `seq_gap(reason="outbox_overflow")` + fresh `TERM_VIEWPORT`.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use serde_json::Value;
use tokio::sync::Notify;

pub const TIER_CAPS: [usize; 4] = [256, 256, 256, 64];

#[repr(usize)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxTier {
    /// Critical control frames: `term_input_ack`, `pong`, `hello`, `err`, `ui_prompt`, `open_url`.
    Critical = 0,
    /// Active focused pane: `TERM_DATA`, `TERM_VIEWPORT`, `TERM_RESUME_ACK`, `TERM_EVENT`, `TERM_RESIZE`, `geom`.
    Active = 1,
    /// Background panes + `roster`, `layout_sync`, `activity`, `undo_close`.
    Background = 2,
    /// Lazy scrollback chunks: `TERM_SCROLLBACK`.
    Bulk = 3,
}

/// Transport-neutral WebSocket frame delivered by `PriorityOutbox`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsFrame {
    Text(String),
    Binary(Bytes),
}

struct QueuedFrame {
    sub_id: Option<u16>,
    frame: WsFrame,
}

struct OutboxInner {
    queues: [VecDeque<QueuedFrame>; 4],
    focused_sub: u16,
    /// Subscriptions that experienced a terminal frame eviction and must have
    /// `TERM_DATA` suppressed until their pump emits `seq_gap` + `TERM_VIEWPORT`.
    pending_resync: HashSet<u16>,
    closed: bool,
    dropped: [u64; 4],
}

struct OutboxShared {
    inner: Mutex<OutboxInner>,
    notify: Notify,
    resync_notify: Notify,
}

#[derive(Clone)]
pub struct PriorityOutbox {
    shared: Arc<OutboxShared>,
}

pub struct OutboxReceiver {
    shared: Arc<OutboxShared>,
}

impl PriorityOutbox {
    pub fn new() -> (Self, OutboxReceiver) {
        let shared = Arc::new(OutboxShared {
            inner: Mutex::new(OutboxInner {
                queues: [
                    VecDeque::with_capacity(64),
                    VecDeque::with_capacity(64),
                    VecDeque::with_capacity(64),
                    VecDeque::with_capacity(16),
                ],
                focused_sub: 0,
                pending_resync: HashSet::new(),
                closed: false,
                dropped: [0; 4],
            }),
            notify: Notify::new(),
            resync_notify: Notify::new(),
        });
        (
            Self {
                shared: Arc::clone(&shared),
            },
            OutboxReceiver { shared },
        )
    }

    fn tier_idx_for_sub(focused_sub: u16, sub_id: u16) -> usize {
        if focused_sub == sub_id && sub_id != 0 {
            OutboxTier::Active as usize
        } else {
            OutboxTier::Background as usize
        }
    }

    /// Atomically update the focused `sub_id` and migrate queued frames between
    /// `Active` and `Background` so every `sub_id` remains strictly FIFO across
    /// focus transitions.
    pub fn set_focused_sub(&self, new_sub: u16) {
        let mut g = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.focused_sub == new_sub {
            return;
        }
        g.focused_sub = new_sub;

        // 1. Demote any frames in `Active` belonging to another `sub_id` to the
        //    FRONT of `Background` (preserving their FIFO order ahead of any
        //    future Background frames for that old sub_id).
        let active_idx = OutboxTier::Active as usize;
        let bg_idx = OutboxTier::Background as usize;
        let mut demoted = Vec::new();
        let mut kept_active = VecDeque::with_capacity(g.queues[active_idx].len());
        while let Some(item) = g.queues[active_idx].pop_front() {
            if item.sub_id.is_some() && item.sub_id != Some(new_sub) {
                demoted.push(item);
            } else {
                kept_active.push_back(item);
            }
        }
        g.queues[active_idx] = kept_active;
        for item in demoted.into_iter().rev() {
            g.queues[bg_idx].push_front(item);
        }

        // 2. Promote any frames in `Background` belonging to `new_sub` to `Active`
        //    in strict FIFO order (ahead of any future frames for `new_sub`).
        if new_sub != 0 {
            let mut kept_bg = VecDeque::with_capacity(g.queues[bg_idx].len());
            while let Some(item) = g.queues[bg_idx].pop_front() {
                if item.sub_id == Some(new_sub) {
                    g.queues[active_idx].push_back(item);
                } else {
                    kept_bg.push_back(item);
                }
            }
            g.queues[bg_idx] = kept_bg;
        }
        drop(g);
        self.shared.notify.notify_one();
    }

    /// Remove all queued frames and pending resync flags for a closed/replaced `sub_id`.
    pub fn clear_sub(&self, sub_id: u16) {
        let mut g = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.pending_resync.remove(&sub_id);
        for q in &mut g.queues {
            q.retain(|item| item.sub_id != Some(sub_id));
        }
    }

    fn push_locked(g: &mut OutboxInner, idx: usize, sub_id: Option<u16>, frame: WsFrame) -> bool {
        let mut trigger_resync = false;
        if g.queues[idx].len() >= TIER_CAPS[idx] {
            if let Some(evicted) = g.queues[idx].pop_front() {
                g.dropped[idx] = g.dropped[idx].saturating_add(1);
                // If a terminal stream frame in Active/Background is evicted, purge all
                // remaining stale queued frames for that `sub_id` and flag it for an
                // explicit `seq_gap` + fresh `TERM_VIEWPORT` resync instead of silently
                // leaving a hole in the VT byte stream.
                if (idx == OutboxTier::Active as usize || idx == OutboxTier::Background as usize)
                    && evicted.sub_id.is_some()
                {
                    if let Some(ev_sub) = evicted.sub_id {
                        let before = g.queues[idx].len();
                        g.queues[idx].retain(|item| item.sub_id != Some(ev_sub));
                        let extra_purged = (before - g.queues[idx].len()) as u64;
                        g.dropped[idx] = g.dropped[idx].saturating_add(extra_purged);
                        g.pending_resync.insert(ev_sub);
                        trigger_resync = true;
                        // If the evicted sub is the same sub we are currently pushing for,
                        // do NOT enqueue this post-gap frame — wait for resync snapshot.
                        if sub_id == Some(ev_sub) {
                            return trigger_resync;
                        }
                    }
                }
            }
        }
        g.queues[idx].push_back(QueuedFrame { sub_id, frame });
        trigger_resync
    }

    /// Enqueue a non-subscription frame at `tier` (e.g. Critical ACKs, roster, Bulk scrollback).
    pub fn send(&self, tier: OutboxTier, frame: WsFrame) -> bool {
        let idx = tier as usize;
        let trigger_resync = {
            let mut g = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.closed {
                return false;
            }
            Self::push_locked(&mut g, idx, None, frame)
        };
        self.shared.notify.notify_one();
        if trigger_resync {
            self.shared.resync_notify.notify_waiters();
        }
        true
    }

    pub fn send_json(&self, tier: OutboxTier, val: &Value) -> bool {
        match serde_json::to_string(val) {
            Ok(s) => self.send(tier, WsFrame::Text(s)),
            Err(_) => false,
        }
    }

    pub fn send_binary(&self, tier: OutboxTier, bytes: Bytes) -> bool {
        self.send(tier, WsFrame::Binary(bytes))
    }

    /// Enqueue a terminal subscription frame in the tier currently assigned to `sub_id`
    /// (`Active` if focused, `Background` otherwise), preserving strict per-`sub_id` FIFO
    /// across focus changes and suppressing frames while `sub_id` awaits overflow resync.
    pub fn send_sub(&self, sub_id: u16, frame: WsFrame) -> bool {
        let trigger_resync = {
            let mut g = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.closed {
                return false;
            }
            let idx = Self::tier_idx_for_sub(g.focused_sub, sub_id);
            if g.pending_resync.contains(&sub_id) {
                g.dropped[idx] = g.dropped[idx].saturating_add(1);
                return true;
            }
            Self::push_locked(&mut g, idx, Some(sub_id), frame)
        };
        self.shared.notify.notify_one();
        if trigger_resync {
            self.shared.resync_notify.notify_waiters();
        }
        true
    }

    pub fn send_binary_sub(&self, sub_id: u16, bytes: Bytes) -> bool {
        self.send_sub(sub_id, WsFrame::Binary(bytes))
    }

    pub fn send_json_sub(&self, sub_id: u16, val: &Value) -> bool {
        match serde_json::to_string(val) {
            Ok(s) => self.send_sub(sub_id, WsFrame::Text(s)),
            Err(_) => false,
        }
    }

    /// Enqueue a batch of attach/resync frames (e.g. `seq_gap` + `TERM_VIEWPORT`)
    /// atomically under the outbox lock, clearing `pending_resync` for `sub_id`
    /// and purging any stale older frames for `sub_id` first.
    pub fn send_resync_frames(&self, sub_id: u16, frames: Vec<WsFrame>) -> bool {
        let trigger_resync = {
            let mut g = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.closed {
                return false;
            }
            g.pending_resync.remove(&sub_id);
            let idx = Self::tier_idx_for_sub(g.focused_sub, sub_id);
            g.queues[OutboxTier::Active as usize].retain(|item| item.sub_id != Some(sub_id));
            g.queues[OutboxTier::Background as usize].retain(|item| item.sub_id != Some(sub_id));
            let mut trig = false;
            for f in frames {
                trig |= Self::push_locked(&mut g, idx, Some(sub_id), f);
            }
            trig
        };
        self.shared.notify.notify_one();
        if trigger_resync {
            self.shared.resync_notify.notify_waiters();
        }
        true
    }

    /// Wait until `sub_id` needs an explicit `seq_gap` resync (or the outbox closes).
    /// Returns `true` if `sub_id` is marked for resync, `false` if the outbox closed.
    pub async fn wait_resync(&self, sub_id: u16) -> bool {
        loop {
            let notified = self.shared.resync_notify.notified();
            {
                let g = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
                if g.closed {
                    return false;
                }
                if g.pending_resync.contains(&sub_id) {
                    return true;
                }
            }
            notified.await;
        }
    }

    /// Check without blocking whether `sub_id` currently awaits an overflow resync.
    pub fn needs_resync(&self, sub_id: u16) -> bool {
        self.shared
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending_resync
            .contains(&sub_id)
    }

    pub fn close(&self) {
        {
            let mut g = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.closed = true;
        }
        self.shared.notify.notify_one();
        self.shared.notify.notify_waiters();
        self.shared.resync_notify.notify_waiters();
    }

    pub fn is_closed(&self) -> bool {
        self.shared
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed
    }

    pub fn dropped_counts(&self) -> [u64; 4] {
        self.shared
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .dropped
    }
}

impl OutboxReceiver {
    /// Drain the highest-priority available frame strictly in order `0 -> 1 -> 2 -> 3`.
    pub async fn recv(&mut self) -> Option<WsFrame> {
        loop {
            {
                let mut g = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
                for q in &mut g.queues {
                    if let Some(item) = q.pop_front() {
                        return Some(item.frame);
                    }
                }
                if g.closed {
                    return None;
                }
            }
            self.shared.notify.notified().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn tier0_preempts_saturated_tier2_and_tier3() {
        let (tx, mut rx) = PriorityOutbox::new();

        // Completely saturate Tier 2 (256) and Tier 3 (64), plus overflow to exercise eviction
        for i in 0..300u32 {
            tx.send(OutboxTier::Background, WsFrame::Text(format!("bg-{i}")));
        }
        for i in 0..90u32 {
            tx.send(OutboxTier::Bulk, WsFrame::Text(format!("bulk-{i}")));
        }

        // Now enqueue Tier 1 (active pane) and Tier 0 (critical ACKs/Pong) AFTER saturation
        tx.send(OutboxTier::Active, WsFrame::Text("active-1".into()));
        tx.send(OutboxTier::Active, WsFrame::Text("active-2".into()));
        tx.send(OutboxTier::Critical, WsFrame::Text("ack-1".into()));
        tx.send(OutboxTier::Critical, WsFrame::Text("pong-2".into()));
        tx.send(OutboxTier::Critical, WsFrame::Text("ui-3".into()));

        // Strictly Tier 0 first, then Tier 1, then Tier 2, then Tier 3!
        assert_eq!(rx.recv().await, Some(WsFrame::Text("ack-1".into())));
        assert_eq!(rx.recv().await, Some(WsFrame::Text("pong-2".into())));
        assert_eq!(rx.recv().await, Some(WsFrame::Text("ui-3".into())));
        assert_eq!(rx.recv().await, Some(WsFrame::Text("active-1".into())));
        assert_eq!(rx.recv().await, Some(WsFrame::Text("active-2".into())));

        // Verify Tier 2 bounded capacity (256) retained the newest 256 entries (44..300)
        assert_eq!(rx.recv().await, Some(WsFrame::Text("bg-44".into())));
        for _ in 1..256 {
            let f = rx.recv().await.unwrap();
            assert!(matches!(f, WsFrame::Text(ref s) if s.starts_with("bg-")));
        }

        // Finally Tier 3 (64 newest entries: 26..90)
        assert_eq!(rx.recv().await, Some(WsFrame::Text("bulk-26".into())));
        for _ in 1..64 {
            let f = rx.recv().await.unwrap();
            assert!(matches!(f, WsFrame::Text(ref s) if s.starts_with("bulk-")));
        }

        let dropped = tx.dropped_counts();
        assert_eq!(dropped[0], 0);
        assert_eq!(dropped[1], 0);
        assert_eq!(dropped[2], 44);
        assert_eq!(dropped[3], 26);

        tx.close();
        assert_eq!(rx.recv().await, None);
    }

    #[tokio::test]
    async fn focus_promotion_preserves_strict_per_sub_fifo() {
        let (tx, mut rx) = PriorityOutbox::new();
        tx.set_focused_sub(1);

        // sub 1 is Active; sub 2 attaches in Background with geom -> viewport -> delta
        tx.send_sub(1, WsFrame::Text("s1-active-0".into()));
        tx.send_sub(2, WsFrame::Text("s2-geom".into()));
        tx.send_sub(2, WsFrame::Text("s2-viewport".into()));
        tx.send_sub(2, WsFrame::Text("s2-delta-1".into()));

        // Focus switches to sub 2 BEFORE Background is drained, then live data arrives for sub 2
        // and another frame arrives for sub 1.
        tx.set_focused_sub(2);
        tx.send_sub(2, WsFrame::Text("s2-live-2".into()));
        tx.send_sub(1, WsFrame::Text("s1-bg-1".into()));

        // Sub 2's attach frames MUST still precede s2-live-2 (and all run in Active ahead of sub 1).
        assert_eq!(rx.recv().await, Some(WsFrame::Text("s2-geom".into())));
        assert_eq!(rx.recv().await, Some(WsFrame::Text("s2-viewport".into())));
        assert_eq!(rx.recv().await, Some(WsFrame::Text("s2-delta-1".into())));
        assert_eq!(rx.recv().await, Some(WsFrame::Text("s2-live-2".into())));
        // Sub 1's demoted active frame MUST precede its later background frame.
        assert_eq!(rx.recv().await, Some(WsFrame::Text("s1-active-0".into())));
        assert_eq!(rx.recv().await, Some(WsFrame::Text("s1-bg-1".into())));
    }

    #[tokio::test]
    async fn terminal_overflow_flags_resync_and_suppresses_post_gap_frames() {
        let (tx, mut rx) = PriorityOutbox::new();
        tx.set_focused_sub(1);

        // Fill Active (cap 256) with sub 1 frames, then overflow by 10 frames.
        for i in 0..(TIER_CAPS[1] + 10) {
            tx.send_sub(1, WsFrame::Text(format!("s1-data-{i}")));
        }

        // Sub 1 must be flagged for explicit resync and all stale post-gap frames purged.
        assert!(tx.needs_resync(1));
        assert!(tx.wait_resync(1).await);

        // Emit explicit seq_gap + fresh viewport via send_resync_frames.
        tx.send_resync_frames(
            1,
            vec![
                WsFrame::Text("s1-seq-gap".into()),
                WsFrame::Text("s1-fresh-viewport".into()),
            ],
        );
        assert!(!tx.needs_resync(1));

        // Subsequent live data resumes cleanly AFTER the fresh viewport.
        tx.send_sub(1, WsFrame::Text("s1-live-after-resync".into()));

        assert_eq!(rx.recv().await, Some(WsFrame::Text("s1-seq-gap".into())));
        assert_eq!(rx.recv().await, Some(WsFrame::Text("s1-fresh-viewport".into())));
        assert_eq!(rx.recv().await, Some(WsFrame::Text("s1-live-after-resync".into())));
        tx.close();
        assert_eq!(rx.recv().await, None);
    }

    #[tokio::test]
    async fn close_wakes_blocked_receiver() {
        let (tx, mut rx) = PriorityOutbox::new();
        let handle = tokio::spawn(async move { rx.recv().await });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        tx.close();
        assert_eq!(handle.await.unwrap(), None);
    }
}
