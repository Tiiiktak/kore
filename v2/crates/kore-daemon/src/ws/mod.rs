//! Unified Kore v2 WebSocket Multiplexer (`/ws`).
//!
//! Implements the exact 12-byte big-endian `!BBHQ` binary wire contract
//! (`[u8 version=1][u8 ftype][u16 sub_id BE][u64 seq BE][payload...]`) with
//! native `KORESNP1` viewport snapshots, 4-tier priority outbox, lazy scrollback
//! pagination, and zero-copy multi-host remote bridging.

pub mod dedup;
pub mod input_queue;
pub mod outbox;
pub mod pump;
pub mod remote_bridge;
pub mod session;

use std::sync::atomic::{AtomicU16, Ordering};

use bytes::{BufMut, Bytes, BytesMut};
use serde_json::Value;

use crate::ws::outbox::OutboxTier;

pub const WIRE_VERSION: u8 = 1;
pub const HEADER_LEN: usize = 12;

pub const FTYPE_TERM_DATA: u8 = 0x01;
pub const FTYPE_TERM_VIEWPORT: u8 = 0x02;
pub const FTYPE_TERM_INPUT: u8 = 0x03;
pub const FTYPE_TERM_RESIZE: u8 = 0x04;
pub const FTYPE_TERM_RESUME_ACK: u8 = 0x05;
pub const FTYPE_TERM_SCROLLBACK: u8 = 0x06;
pub const FTYPE_TERM_SCROLLBACK_REQ: u8 = 0x07;
pub const FTYPE_TERM_EVENT: u8 = 0x08;
pub const FTYPE_PING_PONG: u8 = 0x09;
pub const FTYPE_BYTES_DATA: u8 = 0x0A;
pub const FTYPE_BYTES_END: u8 = 0x0B;
pub const FTYPE_BYTES_CREDIT: u8 = 0x0C;

/// Broadcast events pushed from REST APIs / daemon internals to connected WS v2 clients.
#[derive(Debug, Clone)]
pub enum BroadcastEvent {
    /// Delivered on Tier 0 to ALL connected WS clients.
    UiPrompt(Value),
    /// Delivered on Tier 0 to ALL connected WS clients.
    OpenUrl(Value),
    /// Delivered on Tier 2 to roster/events subscribers.
    LayoutSync(Value),
    /// Delivered on Tier 2 to ALL connected WS clients (`{"t":"layout_tree","tree":...}`).
    LayoutTree(Value),
    /// Delivered on Tier 2 to roster/events subscribers.
    UndoClose(Value),
    /// Delivered on Tier 2 to roster/events subscribers.
    Activity(Value),
    /// Delivered on Tier 2 to `events_sub` subscribers (`kore events` CLI).
    BlockLifecycle(Value),
}

/// Encode a 12-byte big-endian `!BBHQ` binary WS v2 frame.
pub fn pack_frame(ftype: u8, sub_id: u16, seq: u64, payload: &[u8]) -> Bytes {
    let mut buf = BytesMut::with_capacity(HEADER_LEN + payload.len());
    buf.put_u8(WIRE_VERSION);
    buf.put_u8(ftype);
    buf.put_u16(sub_id);
    buf.put_u64(seq);
    buf.put_slice(payload);
    buf.freeze()
}

/// Decode a 12-byte big-endian `!BBHQ` binary WS v2 frame.
pub fn unpack_frame(raw: &[u8]) -> Option<(u8, u16, u64, &[u8])> {
    if raw.len() < HEADER_LEN || raw[0] != WIRE_VERSION {
        return None;
    }
    let ftype = raw[1];
    let sub_id = u16::from_be_bytes([raw[2], raw[3]]);
    let seq = u64::from_be_bytes(raw[4..12].try_into().ok()?);
    Some((ftype, sub_id, seq, &raw[HEADER_LEN..]))
}

/// Select Tier 1 (Active) if `sub_id` matches the currently focused pane, else Tier 2 (Background).
pub fn tier_for_sub(focused: &AtomicU16, sub_id: u16) -> OutboxTier {
    let cur = focused.load(Ordering::Relaxed);
    if cur == sub_id && sub_id != 0 {
        OutboxTier::Active
    } else {
        OutboxTier::Background
    }
}

/// Select the outbox tier for an incoming/outgoing terminal binary frame type.
pub fn tier_for_ftype(focused: &AtomicU16, sub_id: u16, ftype: u8) -> OutboxTier {
    match ftype {
        FTYPE_PING_PONG => OutboxTier::Critical,
        FTYPE_TERM_SCROLLBACK => OutboxTier::Bulk,
        _ => tier_for_sub(focused, sub_id),
    }
}
