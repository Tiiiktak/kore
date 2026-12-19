//! Real 4-tier priority WebSocket outbox (`Tier 0 > Tier 1 > Tier 2 > Tier 3`).
//!
//! Ensures keystroke ACKs, Pongs, Hello, UiPrompt, and OpenUrl (Tier 0) and the
//! currently focused terminal pane (Tier 1) ALWAYS preempt flooding background
//! panes (Tier 2) and bulk lazy scrollback chunks (Tier 3).

use std::collections::VecDeque;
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
    /// Active focused pane: `TERM_DATA`, `TERM_VIEWPORT`, `TERM_RESUME_ACK`, `TERM_EVENT`.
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

struct OutboxInner {
    queues: [VecDeque<WsFrame>; 4],
    closed: bool,
    dropped: [u64; 4],
}

struct OutboxShared {
    inner: Mutex<OutboxInner>,
    notify: Notify,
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
                closed: false,
                dropped: [0; 4],
            }),
            notify: Notify::new(),
        });
        (
            Self {
                shared: Arc::clone(&shared),
            },
            OutboxReceiver { shared },
        )
    }

    /// Enqueue a frame at `tier`. If that tier's bounded queue is full, evicts its
    /// oldest entry so higher-priority tiers are never blocked and fresh state wins.
    pub fn send(&self, tier: OutboxTier, frame: WsFrame) -> bool {
        let idx = tier as usize;
        {
            let mut g = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.closed {
                return false;
            }
            if g.queues[idx].len() >= TIER_CAPS[idx] {
                g.queues[idx].pop_front();
                g.dropped[idx] = g.dropped[idx].saturating_add(1);
            }
            g.queues[idx].push_back(frame);
        }
        self.shared.notify.notify_one();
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

    pub fn close(&self) {
        {
            let mut g = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.closed = true;
        }
        self.shared.notify.notify_one();
        self.shared.notify.notify_waiters();
    }

    pub fn same_channel(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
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
                    if let Some(frame) = q.pop_front() {
                        return Some(frame);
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
    async fn close_wakes_blocked_receiver() {
        let (tx, mut rx) = PriorityOutbox::new();
        let handle = tokio::spawn(async move { rx.recv().await });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        tx.close();
        assert_eq!(handle.await.unwrap(), None);
    }
}
