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
use kore_proto::object_model::{close_code, EVENT_BACKLOG_MAX_BYTES};
use serde_json::Value;
use tokio::sync::Notify;

use super::{
    FTYPE_TERM_DATA, FTYPE_TERM_RESUME_ACK, FTYPE_TERM_VIEWPORT, WIRE_VERSION,
};

pub const TIER_CAPS: [usize; 4] = [256, 256, 256, 64];
/// Maximum queued `Lifecycle` (`TERM_EVENT` / `TERM_RESIZE` / `geom`) frames per
/// subscription in `Active`/`Background` before oldest non-critical lifecycle
/// frames for that subscription are evicted and a resync is flagged.
/// Sized above Rex's 64-record `program_status` cap + root clear + resize/progress
/// events so a full status snapshot never self-triggers eviction.
pub const MAX_LIFECYCLE_PER_SUB: usize = 96;
/// Deficit Round Robin quantum (64 KiB) shared between `BytesQueue` (`0x0A BYTES_DATA`)
/// and Tiers 2+3 (`Background` + `Bulk`) per PROTOCOL_V2.md §Byte transfer.
pub const DRR_QUANTUM_BYTES: isize = 64 * 1024;
/// Close reason emitted with WebSocket status `1008` whenever the event backlog
/// exceeds its byte budget. Shared by the `/ws` Control Lane and the HTTP
/// long-poll outbound queue so both transports report an identical overflow close.
pub const BACKLOG_EXCEEDED_REASON: &str = "event backlog exceeded";

/// Record `count` dropped outbox frames in the daemon metrics registry.
fn note_outbox_drops(reason: &'static str, count: u64) {
    if count == 0 {
        return;
    }
    let metrics = crate::metrics::global();
    for _ in 0..count {
        metrics.inc_outbox_drop(reason);
    }
}

/// Error returned when enqueueing onto the non-evicting Control Lane fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlSendError {
    /// The outbox was already closed.
    Closed,
    /// Enqueueing this frame would exceed `event_backlog_max_bytes`; the outbox
    /// has been closed with WebSocket status 1008 (`event backlog exceeded`).
    BacklogExceeded,
}

/// Optional per-subscription coalescing key for state-snapshot lifecycle frames.
/// Enqueuing a newer frame with the same `(sub_id, CoalesceKey)` replaces any
/// older queued frame with that key subject to ordering barriers so rapid state
/// updates never grow the outbox without losing clears or reordering resizes
/// past terminal output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoalesceKey {
    /// Latest OSC 7501 `program_status` (non-clear) for a specific record ID.
    ProgramStatus(String),
    /// Non-coalescable OSC 7501 `program_status` clear: never coalesced away on
    /// normal enqueue, acts as a coalescing barrier for `ProgramStatus`, and is
    /// superseded atomically by `replace_sub_program_status` on overflow resync.
    ProgramStatusClear,
    /// Latest OSC 9;4 `progress` state.
    Progress,
    /// Latest binary `FTYPE_TERM_RESIZE`.
    TermResize,
    /// Latest `TERM_EVENT {"type":"resize"}`.
    ResizeEvent,
    /// Latest text `{"t":"geom"}`.
    Geom,
}

impl CoalesceKey {
    fn is_program_status(&self) -> bool {
        matches!(self, Self::ProgramStatus(_) | Self::ProgramStatusClear)
    }

    fn is_resize(&self) -> bool {
        matches!(self, Self::TermResize | Self::ResizeEvent | Self::Geom)
    }
}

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
    Close { code: u16, reason: String },
}

impl WsFrame {
    pub fn byte_len(&self) -> usize {
        match self {
            WsFrame::Text(s) => s.len(),
            WsFrame::Binary(b) => b.len(),
            WsFrame::Close { reason, .. } => 2 + reason.len(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DrrTurn {
    Bytes,
    TermBgBulk,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameKind {
    /// Replayable stream frames (`TERM_DATA`, `TERM_VIEWPORT`, `TERM_RESUME_ACK`)
    /// that may be evicted/suppressed on overflow in favor of an explicit `seq_gap` + fresh
    /// `TERM_VIEWPORT`.
    Discardable,
    /// Resync frames (`seq_gap` + `TERM_VIEWPORT` / `geom` / `TERM_RESUME_ACK`) emitted by
    /// `send_resync_frames`. Any newer `send_resync_frames` for the same `sub_id` supersedes
    /// the older pair atomically, and overflow eviction drops an entire resync pair cleanly
    /// if no `Discardable` frames remain.
    Resync,
    /// Non-replayable lifecycle/control events (`TERM_EVENT` such as `child_exited` or
    /// metadata notifications, `TERM_RESIZE`, non-resync control frames) that must NEVER be
    /// evicted or suppressed on overflow.
    Lifecycle,
}

struct QueuedFrame {
    sub_id: Option<u16>,
    kind: FrameKind,
    coalesce: Option<CoalesceKey>,
    critical: bool,
    frame: WsFrame,
}

fn is_critical_lifecycle_frame(frame: &WsFrame) -> bool {
    match frame {
        WsFrame::Binary(b) if b.len() > 12 && b[0] == WIRE_VERSION && b[1] == super::FTYPE_TERM_EVENT => {
            std::str::from_utf8(&b[12..])
                .map(|s| s.contains("\"child_exited\"") || s.contains("\"session_woken\""))
                .unwrap_or(false)
        }
        _ => false,
    }
}

fn frame_kind_for(frame: &WsFrame) -> FrameKind {
    match frame {
        WsFrame::Binary(b) if b.len() >= 2 && b[0] == WIRE_VERSION => {
            if matches!(
                b[1],
                FTYPE_TERM_DATA | FTYPE_TERM_VIEWPORT | FTYPE_TERM_RESUME_ACK
            ) {
                FrameKind::Discardable
            } else {
                FrameKind::Lifecycle
            }
        }
        WsFrame::Binary(_) => FrameKind::Discardable,
        WsFrame::Text(_) => FrameKind::Discardable,
        WsFrame::Close { .. } => FrameKind::Lifecycle,
    }
}

struct OutboxInner {
    queues: [VecDeque<QueuedFrame>; 4],
    /// Non-evicting Control Lane FIFO carrying `(frame, counted_backlog_bytes)`.
    /// `welcome` carries `counted_backlog_bytes = 0` so it never causes a fitting
    /// replay ring to exceed `event_backlog_max_bytes`.
    control_queue: VecDeque<(WsFrame, usize)>,
    control_bytes: usize,
    event_backlog_max_bytes: usize,
    /// Non-evicting byte transfer queue carrying `0x0A BYTES_DATA`, scheduled
    /// with 64 KiB Deficit Round Robin against Tiers 2+3.
    bytes_queue: VecDeque<WsFrame>,
    drr_turn: DrrTurn,
    drr_bytes_deficit: isize,
    drr_term_deficit: isize,
    /// Explicit policy/abort close frame emitted immediately before terminating
    /// `OutboxReceiver::recv()` (e.g. 1008 backlog exceeded / handshake / takeover).
    pending_close: Option<(u16, String)>,
    /// True once `close_with` / backlog overflow has aborted the stream (do not
    /// drain stale frames after emitting `pending_close`).
    aborted: bool,
    focused_sub: u16,
    /// Subscriptions that experienced a terminal frame eviction and must have
    /// discardable `TERM_DATA` suppressed until their pump emits `seq_gap` + `TERM_VIEWPORT`.
    pending_resync: HashSet<u16>,
    /// Edge-triggered wakeup flags for `wait_resync(sub_id)` so a paused or
    /// delayed consumer never busy-spins while `pending_resync` remains set.
    resync_edge: HashSet<u16>,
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
        Self::with_backlog_limit(EVENT_BACKLOG_MAX_BYTES)
    }

    pub fn with_backlog_limit(event_backlog_max_bytes: usize) -> (Self, OutboxReceiver) {
        let shared = Arc::new(OutboxShared {
            inner: Mutex::new(OutboxInner {
                queues: [
                    VecDeque::with_capacity(64),
                    VecDeque::with_capacity(64),
                    VecDeque::with_capacity(64),
                    VecDeque::with_capacity(16),
                ],
                control_queue: VecDeque::with_capacity(64),
                control_bytes: 0,
                event_backlog_max_bytes,
                bytes_queue: VecDeque::with_capacity(16),
                drr_turn: DrrTurn::Bytes,
                drr_bytes_deficit: 0,
                drr_term_deficit: 0,
                pending_close: None,
                aborted: false,
                focused_sub: 0,
                pending_resync: HashSet::new(),
                resync_edge: HashSet::new(),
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

    pub fn event_backlog_max_bytes(&self) -> usize {
        self.shared
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .event_backlog_max_bytes
    }

    /// Enqueue a frame onto the non-evicting Control Lane (`welcome`, `response`,
    /// `event`, `BYTES_CREDIT`, `BYTES_END`). If adding this frame would exceed
    /// `event_backlog_max_bytes` (8 MiB default), closes the outbox with
    /// WebSocket status 1008 (`event backlog exceeded`) and returns
    /// `Err(ControlSendError::BacklogExceeded)`.
    pub fn send_control(&self, frame: WsFrame) -> Result<(), ControlSendError> {
        let res = {
            let mut g = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.closed {
                note_outbox_drops("closed", 1);
                return Err(ControlSendError::Closed);
            }
            let sz = frame.byte_len();
            if g.control_bytes.saturating_add(sz) > g.event_backlog_max_bytes {
                let dropped = g.control_queue.len() as u64 + 1;
                g.control_queue.clear();
                g.control_bytes = 0;
                g.closed = true;
                g.aborted = true;
                g.pending_close = Some((close_code::POLICY, BACKLOG_EXCEEDED_REASON.into()));
                note_outbox_drops("overflow", dropped);
                Err(ControlSendError::BacklogExceeded)
            } else {
                g.control_bytes = g.control_bytes.saturating_add(sz);
                g.control_queue.push_back((frame, sz));
                Ok(())
            }
        };
        self.shared.notify.notify_one();
        if res.is_err() {
            self.shared.notify.notify_waiters();
            self.shared.resync_notify.notify_waiters();
        }
        res
    }

    /// Atomically enqueue a FIFO batch of Control Lane frames (e.g. `welcome`
    /// followed by replayed `event` frames). If the batch would exceed
    /// `event_backlog_max_bytes`, closes with 1008 (`event backlog exceeded`).
    pub fn send_control_batch(&self, frames: Vec<WsFrame>) -> Result<(), ControlSendError> {
        let res = {
            let mut g = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.closed {
                note_outbox_drops("closed", frames.len() as u64);
                return Err(ControlSendError::Closed);
            }
            let total: usize = frames.iter().map(WsFrame::byte_len).fold(0usize, |a, b| a.saturating_add(b));
            if g.control_bytes.saturating_add(total) > g.event_backlog_max_bytes {
                let dropped = g.control_queue.len() as u64 + frames.len() as u64;
                g.control_queue.clear();
                g.control_bytes = 0;
                g.closed = true;
                g.aborted = true;
                g.pending_close = Some((close_code::POLICY, BACKLOG_EXCEEDED_REASON.into()));
                note_outbox_drops("overflow", dropped);
                Err(ControlSendError::BacklogExceeded)
            } else {
                g.control_bytes = g.control_bytes.saturating_add(total);
                for frame in frames {
                    let sz = frame.byte_len();
                    g.control_queue.push_back((frame, sz));
                }
                Ok(())
            }
        };
        self.shared.notify.notify_one();
        if res.is_err() {
            self.shared.notify.notify_waiters();
            self.shared.resync_notify.notify_waiters();
        }
        res
    }

    /// Atomically enqueue a `ControlWelcome` followed by zero or more replayed
    /// `Event` frames onto the Control Lane.
    ///
    /// Exempts the `welcome` frame's own bytes from the `event_backlog_max_bytes`
    /// check so a replay ring that fits within `event_backlog_max_bytes` is never
    /// spuriously rejected on reconnect because of the ~500-byte welcome envelope.
    pub fn send_welcome_and_replay(
        &self,
        welcome: WsFrame,
        replay: Vec<WsFrame>,
    ) -> Result<(), ControlSendError> {
        let res = {
            let mut g = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.closed {
                note_outbox_drops("closed", replay.len() as u64 + 1);
                return Err(ControlSendError::Closed);
            }
            let replay_bytes: usize = replay
                .iter()
                .map(WsFrame::byte_len)
                .fold(0usize, |a, b| a.saturating_add(b));
            if g.control_bytes.saturating_add(replay_bytes) > g.event_backlog_max_bytes {
                let dropped = g.control_queue.len() as u64 + replay.len() as u64 + 1;
                g.control_queue.clear();
                g.control_bytes = 0;
                g.closed = true;
                g.aborted = true;
                g.pending_close = Some((close_code::POLICY, BACKLOG_EXCEEDED_REASON.into()));
                note_outbox_drops("overflow", dropped);
                Err(ControlSendError::BacklogExceeded)
            } else {
                // Track queued replay bytes; welcome is exempt from backlog budget.
                g.control_bytes = g.control_bytes.saturating_add(replay_bytes);
                g.control_queue.push_back((welcome, 0));
                for frame in replay {
                    let sz = frame.byte_len();
                    g.control_queue.push_back((frame, sz));
                }
                Ok(())
            }
        };
        self.shared.notify.notify_one();
        if res.is_err() {
            self.shared.notify.notify_waiters();
            self.shared.resync_notify.notify_waiters();
        }
        res
    }

    /// Enqueue a `0x0A BYTES_DATA` frame onto the non-evicting byte transfer queue,
    /// scheduled with 64 KiB Deficit Round Robin against Tiers 2+3.
    pub fn send_bytes_data(&self, bytes: Bytes) -> bool {
        {
            let mut g = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.closed {
                note_outbox_drops("closed", 1);
                return false;
            }
            g.bytes_queue.push_back(WsFrame::Binary(bytes));
        }
        self.shared.notify.notify_one();
        true
    }

    /// Close the outbox and emit an explicit WebSocket Close frame (`code`, `reason`)
    /// before terminating the writer task.
    pub fn close_with(&self, code: u16, reason: impl Into<String>) {
        {
            let mut g = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !g.aborted {
                g.closed = true;
                g.aborted = true;
                g.pending_close = Some((code, reason.into()));
            }
        }
        self.shared.notify.notify_one();
        self.shared.notify.notify_waiters();
        self.shared.resync_notify.notify_waiters();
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

        // 3. Enforce bounded TIER_CAPS on both Active and Background immediately
        //    after migration so rapid focus flips can never grow a tier past 256.
        let mut trigger_resync = Self::enforce_tier_cap(&mut g, bg_idx);
        trigger_resync |= Self::enforce_tier_cap(&mut g, active_idx);
        drop(g);
        self.shared.notify.notify_one();
        if trigger_resync {
            self.shared.resync_notify.notify_waiters();
        }
    }

    /// Remove all queued frames and pending resync flags for a closed/replaced `sub_id`.
    pub fn clear_sub(&self, sub_id: u16) {
        let mut g = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.pending_resync.remove(&sub_id);
        g.resync_edge.remove(&sub_id);
        for q in &mut g.queues {
            q.retain(|item| item.sub_id != Some(sub_id));
        }
    }

    /// Evict a discardable or resync frame from tier `idx`, preferring:
    /// 1. The `sub_id` with the largest `Discardable` backlog in `Active`/`Background`
    ///    (purging all remaining `Discardable`/`Resync` frames of that `sub_id` while
    ///    preserving its `Lifecycle` events and flagging it for resync);
    /// 2. Any non-sub `Discardable` frame in that tier;
    /// 3. The oldest `Resync` pair in `Active`/`Background` (purging the whole pair
    ///    for that `sub_id` atomically and re-flagging it for resync);
    /// 4. NEVER evicting `Lifecycle` frames (`child_exited`, metadata, resize) in
    ///    `Active`/`Background`.
    ///
    /// Returns `(evicted_sub, triggered_resync, evicted_any)`.
    fn evict_one_locked(g: &mut OutboxInner, idx: usize) -> (Option<u16>, bool, bool) {
        Self::evict_one_locked_skip_resync(g, idx, None)
    }

    fn evict_one_locked_skip_resync(
        g: &mut OutboxInner,
        idx: usize,
        skip_resync_sub: Option<u16>,
    ) -> (Option<u16>, bool, bool) {
        let is_term_tier =
            idx == OutboxTier::Active as usize || idx == OutboxTier::Background as usize;
        if is_term_tier {
            // 1. Largest-backlog Discardable subscription victim.
            let mut counts: std::collections::HashMap<u16, (usize, usize)> =
                std::collections::HashMap::new();
            for (pos, item) in g.queues[idx].iter().enumerate() {
                if item.kind == FrameKind::Discardable {
                    if let Some(sid) = item.sub_id {
                        counts
                            .entry(sid)
                            .and_modify(|(cnt, _)| *cnt += 1)
                            .or_insert((1, pos));
                    }
                }
            }
            if let Some((_, first_pos)) = counts
                .into_values()
                .max_by(|(c1, p1), (c2, p2)| c1.cmp(c2).then_with(|| p2.cmp(p1)))
            {
                if let Some(evicted) = g.queues[idx].remove(first_pos) {
                    g.dropped[idx] = g.dropped[idx].saturating_add(1);
                    if let Some(ev_sub) = evicted.sub_id {
                        let before = g.queues[idx].len();
                        g.queues[idx].retain(|item| {
                            item.sub_id != Some(ev_sub) || item.kind == FrameKind::Lifecycle
                        });
                        let extra_purged = (before - g.queues[idx].len()) as u64;
                        g.dropped[idx] = g.dropped[idx].saturating_add(extra_purged);
                        note_outbox_drops("overflow", 1 + extra_purged);
                        g.pending_resync.insert(ev_sub);
                        g.resync_edge.insert(ev_sub);
                        return (Some(ev_sub), true, true);
                    }
                    note_outbox_drops("overflow", 1);
                    return (None, false, true);
                }
            }

            // 2. Non-subscription discardable frame (e.g., roster/layout_sync in Background).
            if let Some(pos) = g.queues[idx]
                .iter()
                .position(|item| item.kind == FrameKind::Discardable)
            {
                let _ = g.queues[idx].remove(pos);
                g.dropped[idx] = g.dropped[idx].saturating_add(1);
                note_outbox_drops("overflow", 1);
                return (None, false, true);
            }

            // 3. Oldest Resync pair: evict the entire pair atomically and re-flag resync.
            //    When `skip_resync_sub == Some(sid)`, spare `sid`'s own freshly-enqueued
            //    Resync pair so `replace_sub_program_status` cannot evict its own resync
            //    and trigger a 0ms CPU livelock.
            if let Some(pos) = g.queues[idx].iter().position(|item| {
                item.kind == FrameKind::Resync && (skip_resync_sub.is_none() || item.sub_id != skip_resync_sub)
            }) {
                if let Some(evicted) = g.queues[idx].remove(pos) {
                    g.dropped[idx] = g.dropped[idx].saturating_add(1);
                    if let Some(ev_sub) = evicted.sub_id {
                        let before = g.queues[idx].len();
                        g.queues[idx].retain(|item| {
                            item.sub_id != Some(ev_sub) || item.kind == FrameKind::Lifecycle
                        });
                        let extra_purged = (before - g.queues[idx].len()) as u64;
                        g.dropped[idx] = g.dropped[idx].saturating_add(extra_purged);
                        note_outbox_drops("overflow", 1 + extra_purged);
                        g.pending_resync.insert(ev_sub);
                        g.resync_edge.insert(ev_sub);
                        return (Some(ev_sub), true, true);
                    }
                    note_outbox_drops("overflow", 1);
                    return (None, false, true);
                }
            }

            // 4. Only Lifecycle frames remain: enforce hard TIER_CAPS by evicting
            //    the oldest non-critical Lifecycle frame from the largest-backlog
            //    subscription (sparing critical frames like `child_exited` unless
            //    no non-critical Lifecycle frames exist) and flagging resync.
            let mut noncrit_counts: std::collections::HashMap<u16, (usize, usize)> =
                std::collections::HashMap::new();
            for (pos, item) in g.queues[idx].iter().enumerate() {
                if item.kind == FrameKind::Lifecycle && !item.critical {
                    if let Some(sid) = item.sub_id {
                        noncrit_counts
                            .entry(sid)
                            .and_modify(|(cnt, _)| *cnt += 1)
                            .or_insert((1, pos));
                    }
                }
            }
            if let Some((_, first_pos)) = noncrit_counts
                .into_values()
                .max_by(|(c1, p1), (c2, p2)| c1.cmp(c2).then_with(|| p2.cmp(p1)))
            {
                if let Some(evicted) = g.queues[idx].remove(first_pos) {
                    g.dropped[idx] = g.dropped[idx].saturating_add(1);
                    note_outbox_drops("overflow", 1);
                    if let Some(ev_sub) = evicted.sub_id {
                        g.pending_resync.insert(ev_sub);
                        g.resync_edge.insert(ev_sub);
                        return (Some(ev_sub), true, true);
                    }
                    return (None, false, true);
                }
            }

            // Fallback when all 256 frames are critical or non-sub Lifecycle frames:
            // evict oldest from largest-backlog sub (or queue head) so TIER_CAPS is
            // strictly never exceeded.
            let mut all_counts: std::collections::HashMap<u16, (usize, usize)> =
                std::collections::HashMap::new();
            for (pos, item) in g.queues[idx].iter().enumerate() {
                if let Some(sid) = item.sub_id {
                    all_counts
                        .entry(sid)
                        .and_modify(|(cnt, _)| *cnt += 1)
                        .or_insert((1, pos));
                }
            }
            let evict_pos = all_counts
                .into_values()
                .max_by(|(c1, p1), (c2, p2)| c1.cmp(c2).then_with(|| p2.cmp(p1)))
                .map(|(_, pos)| pos)
                .unwrap_or(0);
            if let Some(evicted) = g.queues[idx].remove(evict_pos) {
                g.dropped[idx] = g.dropped[idx].saturating_add(1);
                note_outbox_drops("overflow", 1);
                if let Some(ev_sub) = evicted.sub_id {
                    g.pending_resync.insert(ev_sub);
                    g.resync_edge.insert(ev_sub);
                    return (Some(ev_sub), true, true);
                }
                return (None, false, true);
            }
            return (None, false, false);
        }

        // Critical / Bulk tiers: oldest discardable if any, else FIFO head.
        let evict_pos = g.queues[idx]
            .iter()
            .position(|item| item.kind == FrameKind::Discardable)
            .unwrap_or(0);
        let Some(evicted) = g.queues[idx].remove(evict_pos) else {
            return (None, false, false);
        };
        g.dropped[idx] = g.dropped[idx].saturating_add(1);
        note_outbox_drops("overflow", 1);
        (evicted.sub_id, false, true)
    }

    fn enforce_tier_cap(g: &mut OutboxInner, idx: usize) -> bool {
        let mut trigger_resync = false;
        while g.queues[idx].len() > TIER_CAPS[idx] {
            let (_, trig, evicted_any) = Self::evict_one_locked(g, idx);
            trigger_resync |= trig;
            if !evicted_any {
                break;
            }
        }
        trigger_resync
    }

    /// Evict oldest Lifecycle frames belonging to `sub_id` in tier `idx` while its
    /// Lifecycle count is `>= MAX_LIFECYCLE_PER_SUB`, preferring non-critical frames.
    /// Returns `true` if any eviction occurred (flagging `sub_id` for resync).
    fn enforce_sub_lifecycle_cap(g: &mut OutboxInner, idx: usize, sub_id: u16) -> bool {
        let mut trig = false;
        loop {
            let mut count = 0usize;
            let mut oldest_noncrit: Option<usize> = None;
            let mut oldest_any: Option<usize> = None;
            for (pos, item) in g.queues[idx].iter().enumerate() {
                if item.sub_id == Some(sub_id) && item.kind == FrameKind::Lifecycle {
                    count += 1;
                    if oldest_any.is_none() {
                        oldest_any = Some(pos);
                    }
                    if !item.critical && oldest_noncrit.is_none() {
                        oldest_noncrit = Some(pos);
                    }
                }
            }
            if count < MAX_LIFECYCLE_PER_SUB {
                break;
            }
            let Some(evict_pos) = oldest_noncrit.or(oldest_any) else {
                break;
            };
            let _ = g.queues[idx].remove(evict_pos);
            g.dropped[idx] = g.dropped[idx].saturating_add(1);
            note_outbox_drops("overflow", 1);
            g.pending_resync.insert(sub_id);
            g.resync_edge.insert(sub_id);
            trig = true;
        }
        trig
    }

    /// Remove older coalescable frames matching `(sid, key)` in `q` while respecting
    /// ordering barriers:
    /// - `ProgramStatusClear` is never coalesced away (appended in FIFO order).
    /// - `ProgramStatus(id)` never coalesces across an intervening `ProgramStatusClear`
    ///   for `sid`, so a later `set(p)` cannot erase or leap past `clear(p)`.
    /// - Resize keys (`TermResize`, `ResizeEvent`, `Geom`) never coalesce across an
    ///   intervening `Discardable`/`Resync` frame (`TERM_DATA`/`TERM_VIEWPORT`) for
    ///   `sid`, so output drawn at an earlier geometry never precedes its resize.
    fn coalesce_in_queue(q: &mut VecDeque<QueuedFrame>, sid: u16, key: &CoalesceKey) {
        if matches!(key, CoalesceKey::ProgramStatusClear) {
            return;
        }
        let mut remove_indices = Vec::new();
        for (pos, item) in q.iter().enumerate().rev() {
            if item.sub_id != Some(sid) {
                continue;
            }
            if key.is_resize() && matches!(item.kind, FrameKind::Discardable | FrameKind::Resync) {
                break;
            }
            if matches!(key, CoalesceKey::ProgramStatus(_))
                && matches!(item.coalesce, Some(CoalesceKey::ProgramStatusClear))
            {
                break;
            }
            if item.coalesce.as_ref() == Some(key) {
                remove_indices.push(pos);
            }
        }
        for pos in remove_indices {
            let _ = q.remove(pos);
        }
    }

    /// Returns `(enqueued, trigger_resync)`.
    fn push_locked(
        g: &mut OutboxInner,
        idx: usize,
        sub_id: Option<u16>,
        kind: FrameKind,
        coalesce: Option<CoalesceKey>,
        critical: bool,
        frame: WsFrame,
    ) -> (bool, bool) {
        let mut trigger_resync = false;
        if kind == FrameKind::Lifecycle {
            if let Some(sid) = sub_id {
                if let Some(ref key) = coalesce {
                    Self::coalesce_in_queue(&mut g.queues[idx], sid, key);
                }
                trigger_resync |= Self::enforce_sub_lifecycle_cap(g, idx, sid);
            }
        }
        while g.queues[idx].len() >= TIER_CAPS[idx] {
            let (ev_sub, trig, evicted_any) = Self::evict_one_locked(g, idx);
            trigger_resync |= trig;
            // If we just evicted this same sub's stream frames and the incoming
            // frame is discardable, do NOT enqueue a post-gap stream frame.
            if kind == FrameKind::Discardable && ev_sub.is_some() && ev_sub == sub_id {
                note_outbox_drops("overflow", 1);
                return (false, trigger_resync);
            }
            if !evicted_any {
                break;
            }
        }
        g.queues[idx].push_back(QueuedFrame {
            sub_id,
            kind,
            coalesce,
            critical,
            frame,
        });
        (true, trigger_resync)
    }

    /// Enqueue a non-subscription frame at `tier` (e.g. Critical ACKs, roster, Bulk scrollback).
    pub fn send(&self, tier: OutboxTier, frame: WsFrame) -> bool {
        let idx = tier as usize;
        let (enqueued, trigger_resync) = {
            let mut g = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.closed {
                note_outbox_drops("closed", 1);
                return false;
            }
            let kind = frame_kind_for(&frame);
            Self::push_locked(&mut g, idx, None, kind, None, false, frame)
        };
        self.shared.notify.notify_one();
        if trigger_resync {
            self.shared.resync_notify.notify_waiters();
        }
        enqueued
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

    fn send_sub_inner(
        &self,
        sub_id: u16,
        kind: FrameKind,
        coalesce: Option<CoalesceKey>,
        critical: bool,
        frame: WsFrame,
    ) -> bool {
        let (enqueued, trigger_resync) = {
            let mut g = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.closed {
                note_outbox_drops("closed", 1);
                return false;
            }
            let idx = Self::tier_idx_for_sub(g.focused_sub, sub_id);
            if kind == FrameKind::Discardable && g.pending_resync.contains(&sub_id) {
                g.dropped[idx] = g.dropped[idx].saturating_add(1);
                note_outbox_drops("overflow", 1);
                return false;
            }
            Self::push_locked(&mut g, idx, Some(sub_id), kind, coalesce, critical, frame)
        };
        self.shared.notify.notify_one();
        if trigger_resync {
            self.shared.resync_notify.notify_waiters();
        }
        enqueued
    }

    /// Enqueue a terminal subscription frame in the tier currently assigned to `sub_id`
    /// (`Active` if focused, `Background` otherwise), preserving strict per-`sub_id` FIFO
    /// across focus changes. Discardable stream frames (`TERM_DATA`, `TERM_VIEWPORT`,
    /// `TERM_RESUME_ACK`) are suppressed while `sub_id` awaits overflow resync, whereas
    /// non-replayable frames (`TERM_EVENT`, `TERM_RESIZE`) are preserved up to the
    /// bounded per-sub and per-tier lifecycle caps.
    ///
    /// Returns `true` if the frame was enqueued, `false` if dropped due to `pending_resync`
    /// or closed outbox (callers should check `is_closed()` before terminating).
    pub fn send_sub(&self, sub_id: u16, frame: WsFrame) -> bool {
        let kind = frame_kind_for(&frame);
        let critical = kind == FrameKind::Lifecycle && is_critical_lifecycle_frame(&frame);
        self.send_sub_inner(sub_id, kind, None, critical, frame)
    }

    /// Enqueue a non-discardable lifecycle/control frame for `sub_id` with optional
    /// state-coalescing key and criticality flag.
    pub fn send_sub_lifecycle(
        &self,
        sub_id: u16,
        coalesce: Option<CoalesceKey>,
        critical: bool,
        frame: WsFrame,
    ) -> bool {
        self.send_sub_inner(sub_id, FrameKind::Lifecycle, coalesce, critical, frame)
    }

    /// Enqueue a non-discardable lifecycle/control frame for `sub_id` (survives overflow & `pending_resync`).
    pub fn send_sub_event(&self, sub_id: u16, frame: WsFrame) -> bool {
        let critical = is_critical_lifecycle_frame(&frame);
        self.send_sub_inner(sub_id, FrameKind::Lifecycle, None, critical, frame)
    }

    pub fn send_binary_sub(&self, sub_id: u16, bytes: Bytes) -> bool {
        self.send_sub(sub_id, WsFrame::Binary(bytes))
    }

    pub fn send_json_sub(&self, sub_id: u16, val: &Value) -> bool {
        match serde_json::to_string(val) {
            Ok(s) => self.send_sub_event(sub_id, WsFrame::Text(s)),
            Err(_) => false,
        }
    }

    /// Atomically enqueue a FIFO batch of frames for `sub_id` WITHOUT purging
    /// previously queued frames for `sub_id` (used for plain delta
    /// `TERM_RESUME_ACK` + `TERM_DATA` so queued-but-undelivered frames ahead of
    /// the resume watermark are never silently dropped).
    ///
    /// Returns `true` if the entire batch was enqueued, or `false` if the outbox
    /// is closed or `sub_id` hit overflow / `pending_resync`.
    pub fn send_sub_batch(&self, sub_id: u16, frames: Vec<WsFrame>) -> bool {
        let (enqueued, trigger_resync) = {
            let mut g = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.closed {
                note_outbox_drops("closed", frames.len() as u64);
                return false;
            }
            let idx = Self::tier_idx_for_sub(g.focused_sub, sub_id);
            if g.pending_resync.contains(&sub_id) {
                g.dropped[idx] = g.dropped[idx].saturating_add(frames.len() as u64);
                note_outbox_drops("overflow", frames.len() as u64);
                return false;
            }
            let mut trig = false;
            let target_len = TIER_CAPS[idx].saturating_sub(frames.len());
            while g.queues[idx].len() > target_len {
                let (ev_sub, t, evicted_any) = Self::evict_one_locked(&mut g, idx);
                trig |= t;
                if ev_sub == Some(sub_id) {
                    g.dropped[idx] = g.dropped[idx].saturating_add(frames.len() as u64);
                    note_outbox_drops("overflow", frames.len() as u64);
                    drop(g);
                    if trig {
                        self.shared.resync_notify.notify_waiters();
                    }
                    return false;
                }
                if !evicted_any {
                    break;
                }
            }
            for f in frames {
                let kind = frame_kind_for(&f);
                let critical = kind == FrameKind::Lifecycle && is_critical_lifecycle_frame(&f);
                g.queues[idx].push_back(QueuedFrame {
                    sub_id: Some(sub_id),
                    kind,
                    coalesce: None,
                    critical,
                    frame: f,
                });
            }
            (true, trig)
        };
        self.shared.notify.notify_one();
        if trigger_resync {
            self.shared.resync_notify.notify_waiters();
        }
        enqueued
    }

    /// Enqueue a batch of attach/resync frames (e.g. `seq_gap` + `TERM_VIEWPORT`)
    /// atomically under the outbox lock, clearing `pending_resync` for `sub_id`
    /// and purging any stale `Discardable` AND superseded `Resync` frames for
    /// `sub_id` first while preserving non-replayable `Lifecycle` events.
    pub fn send_resync_frames(&self, sub_id: u16, frames: Vec<WsFrame>) -> bool {
        let trigger_resync = {
            let mut g = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.closed {
                note_outbox_drops("closed", frames.len() as u64);
                return false;
            }
            g.pending_resync.remove(&sub_id);
            g.resync_edge.remove(&sub_id);
            let idx = Self::tier_idx_for_sub(g.focused_sub, sub_id);
            g.queues[OutboxTier::Active as usize]
                .retain(|item| item.sub_id != Some(sub_id) || item.kind == FrameKind::Lifecycle);
            g.queues[OutboxTier::Background as usize]
                .retain(|item| item.sub_id != Some(sub_id) || item.kind == FrameKind::Lifecycle);
            // Make room for the full resync batch BEFORE pushing so a resync pair can
            // never split itself or exceed TIER_CAPS.
            let mut trig = false;
            let target_len = TIER_CAPS[idx].saturating_sub(frames.len());
            while g.queues[idx].len() > target_len {
                let (_, t, evicted_any) = Self::evict_one_locked(&mut g, idx);
                trig |= t;
                if !evicted_any {
                    break;
                }
            }
            for f in frames {
                g.queues[idx].push_back(QueuedFrame {
                    sub_id: Some(sub_id),
                    kind: FrameKind::Resync,
                    coalesce: None,
                    critical: false,
                    frame: f,
                });
            }
            trig
        };
        self.shared.notify.notify_one();
        if trigger_resync {
            self.shared.resync_notify.notify_waiters();
        }
        true
    }

    /// Atomically replace all queued OSC 7501 `program_status` frames (including
    /// prior clears) for `sub_id` with an authoritative resync snapshot (root
    /// `clear("")` followed by all live records), without self-triggering a new
    /// `pending_resync` cycle on `sub_id`.
    pub fn replace_sub_program_status(
        &self,
        sub_id: u16,
        frames: Vec<(Option<CoalesceKey>, WsFrame)>,
    ) -> bool {
        let trigger_resync = {
            let mut g = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.closed {
                note_outbox_drops("closed", frames.len() as u64);
                return false;
            }
            let idx = Self::tier_idx_for_sub(g.focused_sub, sub_id);
            for q_idx in [OutboxTier::Active as usize, OutboxTier::Background as usize] {
                g.queues[q_idx].retain(|item| {
                    !(item.sub_id == Some(sub_id)
                        && item
                            .coalesce
                            .as_ref()
                            .is_some_and(CoalesceKey::is_program_status))
                });
            }
            let take_n = frames.len().min(MAX_LIFECYCLE_PER_SUB);
            let max_existing = MAX_LIFECYCLE_PER_SUB.saturating_sub(take_n);
            loop {
                let mut count = 0usize;
                let mut oldest_noncrit: Option<usize> = None;
                let mut oldest_any: Option<usize> = None;
                for (pos, item) in g.queues[idx].iter().enumerate() {
                    if item.sub_id == Some(sub_id) && item.kind == FrameKind::Lifecycle {
                        count += 1;
                        if oldest_any.is_none() {
                            oldest_any = Some(pos);
                        }
                        if !item.critical && oldest_noncrit.is_none() {
                            oldest_noncrit = Some(pos);
                        }
                    }
                }
                if count <= max_existing {
                    break;
                }
                let Some(evict_pos) = oldest_noncrit.or(oldest_any) else {
                    break;
                };
                let _ = g.queues[idx].remove(evict_pos);
                g.dropped[idx] = g.dropped[idx].saturating_add(1);
                note_outbox_drops("evict", 1);
            }
            let mut trig = false;
            let target_len = TIER_CAPS[idx].saturating_sub(take_n);
            while g.queues[idx].len() > target_len {
                let (_ev_sub, t, evicted_any) =
                    Self::evict_one_locked_skip_resync(&mut g, idx, Some(sub_id));
                trig |= t;
                if !evicted_any {
                    break;
                }
            }
            for (coalesce, frame) in frames.into_iter().take(take_n) {
                g.queues[idx].push_back(QueuedFrame {
                    sub_id: Some(sub_id),
                    kind: FrameKind::Lifecycle,
                    coalesce,
                    critical: false,
                    frame,
                });
            }
            trig
        };
        self.shared.notify.notify_one();
        if trigger_resync {
            self.shared.resync_notify.notify_waiters();
        }
        true
    }

    /// Edge-triggered wait until `sub_id` experiences a new overflow eviction
    /// (or the outbox closes). Returns `true` once per eviction edge (consuming
    /// the edge so a paused pump cannot busy-spin while `needs_resync(sub_id)`
    /// stays true), or `false` if the outbox closed.
    pub async fn wait_resync(&self, sub_id: u16) -> bool {
        loop {
            let notified = self.shared.resync_notify.notified();
            {
                let mut g = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
                if g.closed {
                    return false;
                }
                if g.resync_edge.remove(&sub_id) {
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
    fn pop_term_bg_or_bulk(g: &mut OutboxInner) -> Option<WsFrame> {
        g.queues[OutboxTier::Background as usize]
            .pop_front()
            .or_else(|| g.queues[OutboxTier::Bulk as usize].pop_front())
            .map(|item| item.frame)
    }

    fn has_term_bg_or_bulk(g: &OutboxInner) -> bool {
        !g.queues[OutboxTier::Background as usize].is_empty()
            || !g.queues[OutboxTier::Bulk as usize].is_empty()
    }

    /// Drain the highest-priority available frame strictly in order:
    /// `Close (if closed) -> Tier 0 (Critical) -> Control Lane -> Tier 1 (Active) -> DRR(BytesQueue, Tiers 2+3)`.
    pub async fn recv(&mut self) -> Option<WsFrame> {
        loop {
            {
                let mut g = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
                if g.aborted {
                    if let Some((code, reason)) = g.pending_close.take() {
                        return Some(WsFrame::Close { code, reason });
                    }
                    return None;
                }
                // 1. Tier 0 (Critical): term_input_ack, pong, err, binary PING_PONG.
                if let Some(item) = g.queues[OutboxTier::Critical as usize].pop_front() {
                    return Some(item.frame);
                }
                // 2. Control Lane (FIFO, never evicts): welcome, response, event, BYTES_CREDIT, BYTES_END.
                if let Some((frame, counted)) = g.control_queue.pop_front() {
                    g.control_bytes = g.control_bytes.saturating_sub(counted);
                    return Some(frame);
                }
                // 3. Tier 1 (Active focused pane).
                if let Some(item) = g.queues[OutboxTier::Active as usize].pop_front() {
                    return Some(item.frame);
                }
                // 4. Deficit Round Robin (64 KiB quantum) between BytesQueue and Tiers 2+3.
                let has_bytes = !g.bytes_queue.is_empty();
                let has_term = Self::has_term_bg_or_bulk(&g);
                match (has_bytes, has_term) {
                    (true, false) => {
                        g.drr_bytes_deficit = 0;
                        g.drr_term_deficit = 0;
                        if let Some(frame) = g.bytes_queue.pop_front() {
                            return Some(frame);
                        }
                    }
                    (false, true) => {
                        g.drr_bytes_deficit = 0;
                        g.drr_term_deficit = 0;
                        if let Some(frame) = Self::pop_term_bg_or_bulk(&mut g) {
                            return Some(frame);
                        }
                    }
                    (true, true) => {
                        // True Deficit Round Robin with negative-deficit carry-over:
                        // if a queue sent an oversized frame on an earlier round, it
                        // pays off its deficit (quantum per turn) without sending until
                        // its deficit becomes positive again, preserving ~50/50 fairness.
                        let frame = loop {
                            match g.drr_turn {
                                DrrTurn::Bytes => {
                                    if g.drr_bytes_deficit <= 0 {
                                        g.drr_bytes_deficit += DRR_QUANTUM_BYTES;
                                        if g.drr_bytes_deficit <= 0 {
                                            g.drr_turn = DrrTurn::TermBgBulk;
                                            continue;
                                        }
                                    }
                                    let f = g.bytes_queue.pop_front().expect("checked non-empty");
                                    g.drr_bytes_deficit -= f.byte_len() as isize;
                                    if g.drr_bytes_deficit <= 0 || g.bytes_queue.is_empty() {
                                        g.drr_turn = DrrTurn::TermBgBulk;
                                    }
                                    break f;
                                }
                                DrrTurn::TermBgBulk => {
                                    if g.drr_term_deficit <= 0 {
                                        g.drr_term_deficit += DRR_QUANTUM_BYTES;
                                        if g.drr_term_deficit <= 0 {
                                            g.drr_turn = DrrTurn::Bytes;
                                            continue;
                                        }
                                    }
                                    let f = Self::pop_term_bg_or_bulk(&mut g)
                                        .expect("checked non-empty");
                                    g.drr_term_deficit -= f.byte_len() as isize;
                                    if g.drr_term_deficit <= 0 || !Self::has_term_bg_or_bulk(&g) {
                                        g.drr_turn = DrrTurn::Bytes;
                                    }
                                    break f;
                                }
                            }
                        };
                        return Some(frame);
                    }
                    (false, false) => {
                        if g.closed {
                            return None;
                        }
                    }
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

    fn labeled_metric(name: &str, label: &str, value: &str) -> u64 {
        crate::metrics::global().render_json(&[], &[])["counters"][name][label][value]
            .as_u64()
            .unwrap_or(0)
    }

    #[tokio::test]
    async fn overflow_evictions_and_backlog_close_increment_drop_metrics() {
        let overflow_before = labeled_metric("kore_outbox_dropped_total", "reason", "overflow");

        // Tier cap overflow: 7 frames evicted from Background.
        let (tx, _rx) = PriorityOutbox::new();
        let bg_cap = TIER_CAPS[OutboxTier::Background as usize];
        for i in 0..(bg_cap + 7) {
            assert!(tx.send(OutboxTier::Background, WsFrame::Text(format!("bg-{i}"))));
        }
        assert_eq!(tx.dropped_counts()[OutboxTier::Background as usize], 7);
        let overflow_after = labeled_metric("kore_outbox_dropped_total", "reason", "overflow");
        assert!(
            overflow_after >= overflow_before + 7,
            "expected at least 7 overflow evictions counted, {overflow_before}->{overflow_after}"
        );

        // Control Lane backlog overflow clears + rejects frames and closes 1008.
        let (tx2, mut rx2) = PriorityOutbox::with_backlog_limit(10);
        assert_eq!(tx2.send_control(WsFrame::Text("12345".into())), Ok(()));
        let before_backlog = labeled_metric("kore_outbox_dropped_total", "reason", "overflow");
        assert_eq!(
            tx2.send_control(WsFrame::Text("abcdefgh".into())),
            Err(ControlSendError::BacklogExceeded)
        );
        assert_eq!(
            rx2.recv().await,
            Some(WsFrame::Close {
                code: close_code::POLICY,
                reason: BACKLOG_EXCEEDED_REASON.into(),
            })
        );
        let after_backlog = labeled_metric("kore_outbox_dropped_total", "reason", "overflow");
        assert!(
            after_backlog >= before_backlog + 2,
            "cleared queued frame + rejected frame must both be counted: {before_backlog}->{after_backlog}"
        );
        assert_eq!(BACKLOG_EXCEEDED_REASON, "event backlog exceeded");
    }
}

#[cfg(test)]
mod rv_hard_tests {
    use super::*;
    use crate::ws::{pack_frame, unpack_frame, FTYPE_TERM_DATA, FTYPE_TERM_EVENT};

    fn lens(tx: &PriorityOutbox) -> [usize; 4] {
        let g = tx.shared.inner.lock().unwrap();
        [g.queues[0].len(), g.queues[1].len(), g.queues[2].len(), g.queues[3].len()]
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
    }

    fn parse(f: &WsFrame) -> (u16, String) {
        match f {
            WsFrame::Text(s) => {
                let (a, b) = s.split_once(':').unwrap();
                (a.parse().unwrap(), b.to_string())
            }
            _ => panic!("expected text frame in synthetic test"),
        }
    }

    #[tokio::test]
    async fn rv_hard_fifo_and_no_silent_gap_across_thousands_of_focus_flips() {
        let (tx, mut rx) = PriorityOutbox::new();
        let subs = [1u16, 2, 3, 4];
        let mut next_seq = [0u64; 5];
        let mut last_rx: [Option<u64>; 5] = [None; 5];
        let mut gap_armed = [false; 5];
        let mut rng = Rng(0x9e3779b97f4a7c15);
        let mut max_tier = [0usize; 4];
        tx.set_focused_sub(1);
        for step in 0..200_000u64 {
            let r = rng.next() % 100;
            if r < 2 {
                let s = subs[(rng.next() % 4) as usize];
                tx.set_focused_sub(s);
            } else if r < 70 {
                let s = subs[(rng.next() % 4) as usize] as usize;
                if tx.needs_resync(s as u16) {
                    tx.send_resync_frames(s as u16, vec![WsFrame::Text(format!("{s}:GAP"))]);
                } else {
                    tx.send_sub(s as u16, WsFrame::Text(format!("{s}:{}", next_seq[s])));
                }
                next_seq[s] += 1;
            } else {
                for _ in 0..(rng.next() % 3) {
                    let pending: usize = lens(&tx).iter().sum();
                    if pending == 0 {
                        break;
                    }
                    let f = rx.recv().await.unwrap();
                    let (s, body) = parse(&f);
                    let s = s as usize;
                    if body == "GAP" {
                        gap_armed[s] = true;
                        continue;
                    }
                    let q: u64 = body.parse().unwrap();
                    if let Some(prev) = last_rx[s] {
                        assert!(q > prev, "step {step}: sub {s} reordered {prev} -> {q}");
                        if q != prev + 1 {
                            assert!(gap_armed[s], "step {step}: sub {s} silent hole {prev} -> {q}");
                        }
                    }
                    gap_armed[s] = false;
                    last_rx[s] = Some(q);
                }
            }
            let l = lens(&tx);
            for i in 0..4 {
                max_tier[i] = max_tier[i].max(l[i]);
                assert!(l[i] <= TIER_CAPS[i], "tier {i} exceeded cap: {} > {}", l[i], TIER_CAPS[i]);
            }
        }
        assert!(max_tier[1] <= TIER_CAPS[1]);
        assert!(max_tier[2] <= TIER_CAPS[2]);
    }

    #[tokio::test]
    async fn rv_hard_tier_caps_enforced_across_focus_migration() {
        let (tx, _rx) = PriorityOutbox::new();
        for s in 1..=8u16 {
            tx.set_focused_sub(s);
            for i in 0..TIER_CAPS[1] {
                tx.send_sub(s, WsFrame::Text(format!("{s}:{i}")));
            }
        }
        let l = lens(&tx);
        assert!(l[1] <= TIER_CAPS[1], "Active tier holds {} frames (> cap {})", l[1], TIER_CAPS[1]);
        assert!(l[2] <= TIER_CAPS[2], "Background tier holds {} frames (> cap {})", l[2], TIER_CAPS[2]);
    }

    #[tokio::test]
    async fn rv_hard_pending_resync_preserves_child_exited_and_metadata() {
        let (tx, mut rx) = PriorityOutbox::new();
        tx.set_focused_sub(1);
        for i in 0..(TIER_CAPS[1] + 1) {
            tx.send_binary_sub(1, pack_frame(FTYPE_TERM_DATA, 1, i as u64, b"x"));
        }
        assert!(tx.needs_resync(1));
        // Real binary FTYPE_TERM_EVENT (child_exited) must survive pending_resync and resync purge.
        tx.send_binary_sub(
            1,
            pack_frame(FTYPE_TERM_EVENT, 1, 999, br#"{"type":"child_exited","exit_code":0}"#),
        );
        tx.send_resync_frames(
            1,
            vec![
                WsFrame::Binary(pack_frame(FTYPE_TERM_EVENT, 1, 1000, br#"{"type":"seq_gap"}"#)),
                WsFrame::Text("1:VIEWPORT".into()),
            ],
        );
        tx.close();
        let mut saw_child_exited = false;
        while let Some(f) = rx.recv().await {
            if let WsFrame::Binary(raw) = f {
                if let Some((FTYPE_TERM_EVENT, 1, _, pl)) = unpack_frame(&raw) {
                    if std::str::from_utf8(pl).unwrap_or("").contains("child_exited") {
                        saw_child_exited = true;
                    }
                }
            }
        }
        assert!(saw_child_exited, "child_exited must never be swallowed during pending_resync");
    }

    #[tokio::test]
    async fn rv_hard_wait_resync_is_edge_triggered_no_spin() {
        let (tx, _rx) = PriorityOutbox::new();
        tx.set_focused_sub(1);
        for i in 0..(TIER_CAPS[1] + 1) {
            tx.send_sub(1, WsFrame::Text(format!("1:{i}")));
        }
        // First wait_resync consumes the eviction edge immediately.
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_millis(50), tx.wait_resync(1)).await,
            Ok(true)
        );
        // Second wait_resync without any new eviction must park cleanly (no busy spin)
        // while needs_resync(1) remains true until send_resync_frames clears it.
        assert!(tx.needs_resync(1));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), tx.wait_resync(1))
                .await
                .is_err(),
            "wait_resync must not busy-spin while pending without a new eviction"
        );
    }

    #[tokio::test]
    async fn rv3_resync_frames_do_not_accumulate_or_evict_neighbor_child_exited() {
        let (tx, mut rx) = PriorityOutbox::new();
        // Both sub 1 and sub 2 sit in Background (focused_sub = 0).
        tx.send_binary_sub(
            2,
            pack_frame(
                FTYPE_TERM_EVENT,
                2,
                1,
                br#"{"type":"child_exited","exit_code":0}"#,
            ),
        );
        // Simulate a stalled reader while sub 1 floods and immediately resyncs on every overflow.
        let mut resyncs = 0usize;
        for seq in 1..=20_000u64 {
            tx.send_binary_sub(1, pack_frame(FTYPE_TERM_DATA, 1, seq, b"flood"));
            if tx.needs_resync(1) {
                resyncs += 1;
                tx.send_resync_frames(
                    1,
                    vec![
                        WsFrame::Binary(pack_frame(
                            FTYPE_TERM_EVENT,
                            1,
                            seq,
                            br#"{"type":"seq_gap","reason":"outbox_overflow"}"#,
                        )),
                        WsFrame::Binary(pack_frame(FTYPE_TERM_VIEWPORT, 1, seq, b"vp")),
                    ],
                );
            }
        }
        assert!(resyncs > 10, "expected repeated resync cycles");
        assert!(
            !tx.needs_resync(2),
            "quiet neighbor sub 2 must never be flagged for resync"
        );

        tx.close();
        let mut sub2_child_exited = false;
        let mut sub1_gaps = 0usize;
        let mut sub1_vps = 0usize;
        while let Some(f) = rx.recv().await {
            if let WsFrame::Binary(raw) = f {
                if let Some((ft, sid, _, pl)) = unpack_frame(&raw) {
                    if sid == 2
                        && ft == FTYPE_TERM_EVENT
                        && std::str::from_utf8(pl).unwrap_or("").contains("child_exited")
                    {
                        sub2_child_exited = true;
                    }
                    if sid == 1 && ft == FTYPE_TERM_EVENT {
                        sub1_gaps += 1;
                    }
                    if sid == 1 && ft == FTYPE_TERM_VIEWPORT {
                        sub1_vps += 1;
                    }
                }
            }
        }
        assert!(
            sub2_child_exited,
            "neighbor sub 2 child_exited lifecycle frame must never be evicted"
        );
        assert!(
            sub1_gaps <= 1 && sub1_vps <= 1,
            "newer resync frames must supersede prior queued resync pair (gaps={sub1_gaps}, vps={sub1_vps})"
        );
    }

    #[tokio::test]
    async fn rv3_stale_viewports_are_superseded_while_reader_stalled() {
        let (tx, mut rx) = PriorityOutbox::new();
        tx.set_focused_sub(1);
        for round in 1..=200u64 {
            tx.send_resync_frames(
                1,
                vec![
                    WsFrame::Binary(pack_frame(
                        FTYPE_TERM_EVENT,
                        1,
                        round,
                        br#"{"type":"seq_gap","reason":"outbox_overflow"}"#,
                    )),
                    WsFrame::Binary(pack_frame(
                        FTYPE_TERM_VIEWPORT,
                        1,
                        round,
                        format!("vp-{round}").as_bytes(),
                    )),
                ],
            );
        }
        tx.close();
        let mut vps = Vec::new();
        while let Some(f) = rx.recv().await {
            if let WsFrame::Binary(raw) = f {
                if let Some((FTYPE_TERM_VIEWPORT, 1, seq, _)) = unpack_frame(&raw) {
                    vps.push(seq);
                }
            }
        }
        assert_eq!(
            vps,
            vec![200],
            "only the newest resync viewport should remain queued"
        );
    }

    #[tokio::test]
    async fn rv4_lifecycle_coalescing_and_hard_caps_bound_memory_and_spare_neighbor_exit() {
        let (tx, mut rx) = PriorityOutbox::new();
        // Neighbor sub 2 has a critical child_exited queued in Background.
        tx.send_sub_lifecycle(
            2,
            None,
            true,
            WsFrame::Binary(pack_frame(
                FTYPE_TERM_EVENT,
                2,
                1,
                br#"{"type":"child_exited","exit_code":0}"#,
            )),
        );

        // 1. Flood 10,000 coalescable progress + program_status + resize frames on sub 1.
        for i in 0..10_000u64 {
            tx.send_sub_lifecycle(
                1,
                Some(CoalesceKey::Progress),
                false,
                WsFrame::Binary(pack_frame(
                    FTYPE_TERM_EVENT,
                    1,
                    i,
                    format!(r#"{{"type":"progress","progress":{}}}"#, i % 101).as_bytes(),
                )),
            );
            tx.send_sub_lifecycle(
                1,
                Some(CoalesceKey::ProgramStatus("build".into())),
                false,
                WsFrame::Binary(pack_frame(
                    FTYPE_TERM_EVENT,
                    1,
                    i,
                    format!(r#"{{"type":"program_status","seq":{i}}}"#).as_bytes(),
                )),
            );
            tx.send_sub_lifecycle(
                1,
                Some(CoalesceKey::ResizeEvent),
                false,
                WsFrame::Binary(pack_frame(
                    FTYPE_TERM_EVENT,
                    1,
                    0,
                    format!(r#"{{"type":"resize","cols":{}}}"#, 80 + (i % 40)).as_bytes(),
                )),
            );
        }
        // Only 3 coalesced frames for sub 1 + 1 child_exited for sub 2!
        assert_eq!(lens(&tx)[2], 4, "coalescable state events must collapse to latest");
        assert!(!tx.needs_resync(1));

        // 2. Flood 5,000 non-coalescable OSC 9 notifications across 6 subs (> TIER_CAPS[2]).
        for i in 0..5_000u64 {
            let sid = 10 + (i % 6) as u16;
            tx.send_sub_lifecycle(
                sid,
                None,
                false,
                WsFrame::Binary(pack_frame(
                    FTYPE_TERM_EVENT,
                    sid,
                    i,
                    format!(r#"{{"type":"notification","body":"n-{i}"}}"#).as_bytes(),
                )),
            );
            assert!(
                lens(&tx)[2] <= TIER_CAPS[2],
                "Background tier exceeded TIER_CAPS during lifecycle flood: {} > {}",
                lens(&tx)[2],
                TIER_CAPS[2]
            );
        }
        // Flooding subs got flagged for resync; quiet neighbor sub 2 was NEVER flagged or evicted!
        assert!(tx.needs_resync(10));
        assert!(!tx.needs_resync(2));

        tx.close();
        let mut saw_sub2_exit = false;
        while let Some(f) = rx.recv().await {
            if let WsFrame::Binary(raw) = f {
                if let Some((FTYPE_TERM_EVENT, 2, _, pl)) = unpack_frame(&raw) {
                    if std::str::from_utf8(pl).unwrap_or("").contains("child_exited") {
                        saw_sub2_exit = true;
                    }
                }
            }
        }
        assert!(
            saw_sub2_exit,
            "quiet neighbor's critical child_exited must survive lifecycle flood from other subs"
        );
    }

    #[tokio::test]
    async fn rv4_send_sub_batch_preserves_prior_queued_term_data_fifo() {
        let (tx, mut rx) = PriorityOutbox::new();
        tx.set_focused_sub(1);
        tx.send_binary_sub(1, pack_frame(FTYPE_TERM_DATA, 1, 10, b"0123456789"));
        tx.send_binary_sub(1, pack_frame(FTYPE_TERM_DATA, 1, 20, b"abcdefghij"));
        // Plain delta resume appends ACK + delta AFTER queued frames without purging them!
        assert!(tx.send_sub_batch(
            1,
            vec![
                WsFrame::Binary(pack_frame(
                    super::FTYPE_TERM_RESUME_ACK,
                    1,
                    25,
                    br#"{"resumed":true,"delta_bytes":5}"#,
                )),
                WsFrame::Binary(pack_frame(FTYPE_TERM_DATA, 1, 25, b"KLMNO")),
            ]
        ));
        tx.close();
        let mut seqs = Vec::new();
        while let Some(WsFrame::Binary(raw)) = rx.recv().await {
            if let Some((ft, 1, seq, _)) = unpack_frame(&raw) {
                seqs.push((ft, seq));
            }
        }
        assert_eq!(
            seqs,
            vec![
                (FTYPE_TERM_DATA, 10),
                (FTYPE_TERM_DATA, 20),
                (super::FTYPE_TERM_RESUME_ACK, 25),
                (FTYPE_TERM_DATA, 25),
            ]
        );
    }

    #[tokio::test]
    async fn rv5_resize_coalescing_never_reorders_past_term_data() {
        let (tx, mut rx) = PriorityOutbox::new();
        tx.set_focused_sub(1);
        // Rapid resizes with no output between them STILL coalesce (100x30 -> 90x28).
        tx.send_sub_lifecycle(
            1,
            Some(CoalesceKey::TermResize),
            false,
            WsFrame::Binary(pack_frame(
                crate::ws::FTYPE_TERM_RESIZE,
                1,
                0,
                br#"{"cols":100,"rows":30}"#,
            )),
        );
        tx.send_sub_lifecycle(
            1,
            Some(CoalesceKey::TermResize),
            false,
            WsFrame::Binary(pack_frame(
                crate::ws::FTYPE_TERM_RESIZE,
                1,
                0,
                br#"{"cols":90,"rows":28}"#,
            )),
        );
        // Output drawn at 90x28 acts as an ordering barrier.
        tx.send_binary_sub(1, pack_frame(FTYPE_TERM_DATA, 1, 10, b"drawn-at-90"));
        // Subsequent resize to 80x24 MUST NOT coalesce away the earlier 90x28 resize.
        tx.send_sub_lifecycle(
            1,
            Some(CoalesceKey::TermResize),
            false,
            WsFrame::Binary(pack_frame(
                crate::ws::FTYPE_TERM_RESIZE,
                1,
                0,
                br#"{"cols":80,"rows":24}"#,
            )),
        );
        tx.close();
        let mut order = Vec::new();
        while let Some(WsFrame::Binary(raw)) = rx.recv().await {
            if let Some((ft, _, _, pl)) = unpack_frame(&raw) {
                order.push(format!("{ft}:{}", String::from_utf8_lossy(pl)));
            }
        }
        assert_eq!(
            order,
            vec![
                format!("{}:{{\"cols\":90,\"rows\":28}}", crate::ws::FTYPE_TERM_RESIZE),
                format!("{FTYPE_TERM_DATA}:drawn-at-90"),
                format!("{}:{{\"cols\":80,\"rows\":24}}", crate::ws::FTYPE_TERM_RESIZE),
            ],
            "resize coalescing must respect intervening TERM_DATA barrier"
        );
    }

    #[tokio::test]
    async fn rv5_program_status_clear_is_never_coalesced_away_and_acts_as_barrier() {
        let (tx, mut rx) = PriorityOutbox::new();
        tx.set_focused_sub(1);
        tx.send_sub_lifecycle(
            1,
            Some(CoalesceKey::ProgramStatus("p".into())),
            false,
            WsFrame::Binary(pack_frame(FTYPE_TERM_EVENT, 1, 1, b"set-p-1")),
        );
        tx.send_sub_lifecycle(
            1,
            Some(CoalesceKey::ProgramStatusClear),
            false,
            WsFrame::Binary(pack_frame(FTYPE_TERM_EVENT, 1, 2, b"clear-p")),
        );
        tx.send_sub_lifecycle(
            1,
            Some(CoalesceKey::ProgramStatus("p".into())),
            false,
            WsFrame::Binary(pack_frame(FTYPE_TERM_EVENT, 1, 3, b"set-p-2")),
        );
        tx.send_sub_lifecycle(
            1,
            Some(CoalesceKey::ProgramStatus("p".into())),
            false,
            WsFrame::Binary(pack_frame(FTYPE_TERM_EVENT, 1, 4, b"set-p-3")),
        );
        tx.close();
        let mut payloads = Vec::new();
        while let Some(WsFrame::Binary(raw)) = rx.recv().await {
            if let Some((_, _, _, pl)) = unpack_frame(&raw) {
                payloads.push(String::from_utf8_lossy(pl).to_string());
            }
        }
        assert_eq!(
            payloads,
            vec!["set-p-1", "clear-p", "set-p-3"],
            "clear(p) must survive and prevent later set(p) from coalescing across it"
        );
    }

    #[tokio::test]
    async fn rv5_replace_sub_program_status_supersedes_stale_without_rearming_resync() {
        let (tx, mut rx) = PriorityOutbox::new();
        tx.set_focused_sub(1);
        for i in 0..64u64 {
            tx.send_sub_lifecycle(
                1,
                Some(CoalesceKey::ProgramStatus(format!("old-{i}"))),
                false,
                WsFrame::Binary(pack_frame(
                    FTYPE_TERM_EVENT,
                    1,
                    i,
                    format!("old-{i}").as_bytes(),
                )),
            );
        }
        // Replace with root clear + 64 fresh records: must replace atomically with 0 resync re-arm.
        let mut snap = Vec::with_capacity(65);
        snap.push((
            Some(CoalesceKey::ProgramStatusClear),
            WsFrame::Binary(pack_frame(FTYPE_TERM_EVENT, 1, 0, b"root-clear")),
        ));
        for i in 0..64u64 {
            snap.push((
                Some(CoalesceKey::ProgramStatus(format!("new-{i}"))),
                WsFrame::Binary(pack_frame(
                    FTYPE_TERM_EVENT,
                    1,
                    100 + i,
                    format!("new-{i}").as_bytes(),
                )),
            ));
        }
        assert!(tx.replace_sub_program_status(1, snap));
        assert!(
            !tx.needs_resync(1),
            "installing authoritative program_status snapshot must never self-trigger resync"
        );
        tx.close();
        let mut payloads = Vec::new();
        while let Some(WsFrame::Binary(raw)) = rx.recv().await {
            if let Some((_, _, _, pl)) = unpack_frame(&raw) {
                payloads.push(String::from_utf8_lossy(pl).to_string());
            }
        }
        assert_eq!(payloads.len(), 65);
        assert_eq!(payloads[0], "root-clear");
        assert!(payloads.iter().all(|p| !p.starts_with("old-")));
    }

    #[tokio::test]
    async fn control_lane_drains_after_tier0_before_tier1_and_closes_1008_on_overflow() {
        let (tx, mut rx) = PriorityOutbox::with_backlog_limit(1024);
        tx.send(OutboxTier::Background, WsFrame::Text("bg".into()));
        tx.send(OutboxTier::Active, WsFrame::Text("active".into()));
        assert_eq!(tx.send_control(WsFrame::Text("ctrl-1".into())), Ok(()));
        assert_eq!(tx.send_control(WsFrame::Text("ctrl-2".into())), Ok(()));
        tx.send(OutboxTier::Critical, WsFrame::Text("tier0".into()));

        assert_eq!(rx.recv().await, Some(WsFrame::Text("tier0".into())));
        assert_eq!(rx.recv().await, Some(WsFrame::Text("ctrl-1".into())));
        assert_eq!(rx.recv().await, Some(WsFrame::Text("ctrl-2".into())));
        assert_eq!(rx.recv().await, Some(WsFrame::Text("active".into())));
        assert_eq!(rx.recv().await, Some(WsFrame::Text("bg".into())));

        // Fill up to 1024 bytes without evicting, then exceed by 1 byte -> 1008 close!
        assert_eq!(tx.send_control(WsFrame::Text("a".repeat(600))), Ok(()));
        assert_eq!(tx.send_control(WsFrame::Text("b".repeat(424))), Ok(()));
        assert_eq!(
            tx.send_control(WsFrame::Text("x".into())),
            Err(ControlSendError::BacklogExceeded)
        );
        assert_eq!(
            rx.recv().await,
            Some(WsFrame::Close {
                code: close_code::POLICY,
                reason: "event backlog exceeded".into(),
            })
        );
        assert_eq!(rx.recv().await, None);
    }

    #[tokio::test]
    async fn drr_bytes_queue_shares_link_fairly_with_bg_and_yields_to_tier1_and_control() {
        let (tx, mut rx) = PriorityOutbox::new();
        // Queue 3 x 64 KiB BYTES_DATA chunks and 12 x 16 KiB Background frames (192 KiB each)
        for i in 0..3u8 {
            tx.send_bytes_data(Bytes::from(vec![i; 64 * 1024]));
        }
        for i in 0..12u8 {
            tx.send(
                OutboxTier::Background,
                WsFrame::Binary(Bytes::from(vec![0x80 + i; 16 * 1024])),
            );
        }
        // Enqueue 1 Control frame and 1 Active frame -> both MUST preempt DRR
        assert_eq!(tx.send_control(WsFrame::Text("ctrl".into())), Ok(()));
        tx.send(OutboxTier::Active, WsFrame::Text("active".into()));

        assert_eq!(rx.recv().await, Some(WsFrame::Text("ctrl".into())));
        assert_eq!(rx.recv().await, Some(WsFrame::Text("active".into())));

        // First 64 KiB turn: 1 BYTES_DATA chunk, then 4 x 16 KiB Background frames!
        let mut order = Vec::new();
        tx.close();
        while let Some(WsFrame::Binary(b)) = rx.recv().await {
            order.push((b[0] < 0x80, b.len()));
        }
        // Must interleave bytes and bg turns (not all bytes first, not all bg first)
        assert_eq!(order[0], (true, 64 * 1024));
        assert_eq!(order[1], (false, 16 * 1024));
        assert_eq!(order[2], (false, 16 * 1024));
        assert_eq!(order[3], (false, 16 * 1024));
        assert_eq!(order[4], (false, 16 * 1024));
        assert_eq!(order[5], (true, 64 * 1024));
        assert_eq!(order.len(), 15);
    }
}
