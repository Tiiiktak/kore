//! 12-byte big-endian binary wire framing (`!BBHQ`) and JSON control envelopes.

use bytes::{BufMut, Bytes, BytesMut};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

pub const WIRE_VERSION: u8 = 1;
pub const HEADER_LEN: usize = 12;

/// Binary WebSocket frame types (Opcode 0x02).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameType {
    /// Raw PTY output bytes (Server -> Client).
    TermData = 0x01,
    /// Viewport-first snapshot (~3-6 KiB visible screen + cursor + modes; Server -> Client).
    TermViewport = 0x02,
    /// Pipelined keystroke bytes with `seq = client_seq` dedup (Client -> Server).
    TermInput = 0x03,
    /// Resize request/notification JSON payload (Client <-> Server).
    TermResize = 0x04,
    /// Confirms zero-wipe `since_seq` delta resume (Server -> Client).
    /// Frame header `seq` is the authoritative resume watermark; payload is JSON
    /// `{"resumed":true,"cols":u16,"rows":u16}`.
    TermResumeAck = 0x05,
    /// Lazy-streamed scrollback slice chunk (Server -> Client).
    TermScrollback = 0x06,
    /// Client request for a scrollback slice (Client -> Server).
    TermScrollbackReq = 0x07,
    /// Block lifecycle / agent activity event JSON (Server -> Client).
    TermEvent = 0x08,
    /// Monotonic timestamp ping/pong (Client <-> Server).
    PingPong = 0x09,
}

impl FrameType {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0x01 => Some(Self::TermData),
            0x02 => Some(Self::TermViewport),
            0x03 => Some(Self::TermInput),
            0x04 => Some(Self::TermResize),
            0x05 => Some(Self::TermResumeAck),
            0x06 => Some(Self::TermScrollback),
            0x07 => Some(Self::TermScrollbackReq),
            0x08 => Some(Self::TermEvent),
            0x09 => Some(Self::PingPong),
            _ => None,
        }
    }
}

pub mod frame_flags {
    pub const NONE: u8 = 0;
    pub const ZLIB_COMPRESSED: u8 = 1 << 0;
    pub const PONG_REPLY: u8 = 1 << 1;
}

#[derive(Debug, Error)]
pub enum WireError {
    #[error("binary frame too short ({0} bytes, need >= 12)")]
    TooShort(usize),
    #[error("unsupported wire version {0} (expected 1)")]
    BadVersion(u8),
    #[error("unknown frame type 0x{0:02x}")]
    UnknownType(u8),
}

/// Decoded 12-byte framed binary message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinaryFrame {
    pub ftype: FrameType,
    pub flags: u8,
    pub sub_id: u16,
    pub seq: u64,
    pub payload: Bytes,
}

impl BinaryFrame {
    pub fn new(ftype: FrameType, sub_id: u16, seq: u64, payload: impl Into<Bytes>) -> Self {
        Self {
            ftype,
            flags: frame_flags::NONE,
            sub_id,
            seq,
            payload: payload.into(),
        }
    }

    pub fn with_flags(
        ftype: FrameType,
        flags: u8,
        sub_id: u16,
        seq: u64,
        payload: impl Into<Bytes>,
    ) -> Self {
        Self {
            ftype,
            flags,
            sub_id,
            seq,
            payload: payload.into(),
        }
    }

    /// Encode as `[u8 version=1][u8 ftype][u16 sub_id BE][u64 seq BE][payload...]` (`!BBHQ`).
    pub fn encode(&self) -> Bytes {
        let mut buf = BytesMut::with_capacity(HEADER_LEN + self.payload.len());
        buf.put_u8(WIRE_VERSION);
        buf.put_u8(self.ftype as u8);
        buf.put_u16(self.sub_id);
        buf.put_u64(self.seq);
        buf.put_slice(&self.payload);
        buf.freeze()
    }

    /// Decode a 12-byte `!BBHQ` binary frame (`[u8 version=1][u8 ftype][u16 sub_id BE][u64 seq BE]`).
    pub fn decode(raw: &[u8]) -> Result<Self, WireError> {
        if raw.len() < HEADER_LEN {
            return Err(WireError::TooShort(raw.len()));
        }
        if raw[0] != WIRE_VERSION {
            return Err(WireError::BadVersion(raw[0]));
        }
        let ftype = FrameType::from_u8(raw[1]).ok_or(WireError::UnknownType(raw[1]))?;
        let sub_id = u16::from_be_bytes([raw[2], raw[3]]);
        let seq = u64::from_be_bytes([
            raw[4], raw[5], raw[6], raw[7], raw[8], raw[9], raw[10], raw[11],
        ]);
        let payload = Bytes::copy_from_slice(&raw[HEADER_LEN..]);
        Ok(Self {
            ftype,
            flags: frame_flags::NONE,
            sub_id,
            seq,
            payload,
        })
    }
}

/// Client -> Server JSON control messages over `/ws` (authoritative 1:1 match with `ws/session.rs::handle_text`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ClientControl {
    /// Optional client identity handshake; binds a stable `client_id` for cross-reconnect `TERM_INPUT` dedup.
    Hello {
        #[serde(default)]
        client_id: Option<String>,
        #[serde(default)]
        reconnect_token: Option<String>,
        #[serde(default)]
        client_kind: Option<String>,
        #[serde(default)]
        protocol_version: Option<u32>,
    },
    Ping {
        #[serde(default)]
        ts: u64,
    },
    Focus {
        #[serde(default)]
        id: Option<String>,
        #[serde(default, alias = "sub_num")]
        sub_id: Option<u16>,
    },
    #[serde(alias = "subscribe")]
    Sub {
        #[serde(default)]
        id: Option<String>,
        #[serde(default, alias = "sub_num")]
        sub_id: Option<u16>,
        #[serde(default)]
        node_ip: Option<String>,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        block_id: Option<String>,
        #[serde(default)]
        since_seq: u64,
        #[serde(default)]
        want_scrollback: bool,
        /// Request the current authoritative `layout_tree` snapshot on this
        /// subscription. When `name` is empty this creates a layout-only subscription.
        #[serde(default)]
        layout: bool,
        /// Single-use data ticket from `data.connect` / `session.bootstrap` (v2.1).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ticket: Option<String>,
        /// Data subprotocol (`kore.data.terminal.v2`, `kore.data.bytes.v1`, etc.).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subprotocol: Option<String>,
        /// Preferred viewport snapshot format (`"koresnp1"` or `"ghostsnp"`, PROTOCOL_V2.md §2.5).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        snapshot_format: Option<String>,
    },
    #[serde(alias = "unsubscribe")]
    Unsub {
        #[serde(default)]
        id: Option<String>,
        #[serde(default, alias = "sub_num")]
        sub_id: Option<u16>,
    },
    #[serde(alias = "pause")]
    TermPause {
        #[serde(default)]
        id: Option<String>,
        #[serde(default, alias = "sub_num")]
        sub_id: Option<u16>,
    },
    #[serde(alias = "resume")]
    TermResume {
        #[serde(default)]
        id: Option<String>,
        #[serde(default, alias = "sub_num")]
        sub_id: Option<u16>,
        #[serde(default)]
        since_seq: u64,
    },
    #[serde(alias = "in")]
    TermInput {
        #[serde(default)]
        id: Option<String>,
        #[serde(default, alias = "sub_num")]
        sub_id: Option<u16>,
        #[serde(default)]
        data: Option<String>,
        #[serde(default)]
        data_b64: Option<String>,
        #[serde(default)]
        client_seq: u64,
    },
    OwnBlock {
        #[serde(default)]
        node_ip: Option<String>,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        block_id: Option<String>,
        action: ResizeLeaseAction,
        #[serde(default)]
        cols: u16,
        #[serde(default)]
        rows: u16,
        #[serde(default)]
        pixel_w: u16,
        #[serde(default)]
        pixel_h: u16,
    },
    Resize {
        #[serde(default)]
        id: Option<String>,
        #[serde(default, alias = "sub_num")]
        sub_id: Option<u16>,
        cols: u16,
        rows: u16,
        #[serde(default)]
        pixel_w: u16,
        #[serde(default)]
        pixel_h: u16,
    },
    RosterSub,
    RosterUnsub,
    EventsSub,
    LayoutSync {
        #[serde(default)]
        profile: Option<String>,
        payload: Value,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResizeLeaseAction {
    Take,
    Request,
    Disown,
}

/// Server -> Client JSON control messages over `/ws` (authoritative 1:1 match with `ws/session.rs` & `ws/pump.rs`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ServerControl {
    Hello {
        version: String,
        host_id: String,
        node_ip: String,
        proto: u32,
        client_id: String,
        /// Identity used for `(client_id, block_id)` input deduplication. Equal to
        /// `client_id` for local clients; echoed by the daemon after `hello`.
        #[serde(default)]
        dedup_client_id: String,
        #[serde(default)]
        boot_id: String,
    },
    TermInputAck {
        id: String,
        sub_id: u16,
        client_seq: u64,
        ok: bool,
        #[serde(default)]
        deduped: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    Pong {
        ts: u64,
    },
    Geom {
        id: String,
        cols: u16,
        rows: u16,
    },
    Err {
        #[serde(default)]
        id: String,
        error: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<crate::object_model::ErrorCode>,
    },
    Roster {
        data: Value,
    },
    LayoutSync {
        #[serde(default)]
        profile: Option<String>,
        revision: u64,
        payload: Value,
    },
    LayoutTree {
        tree: Value,
    },
    UndoClose {
        items: Value,
    },
    Activity {
        records: Value,
    },
    UiPrompt {
        id: String,
        title: String,
        message: String,
        kind: String,
    },
    OpenUrl {
        url: String,
    },
}

/// Scrollback chunk payload for `FrameType::TermScrollback` (0x06).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrollbackChunk {
    /// Absolute monotonic line index of `lines[0]` within `epoch`
    /// (`base_line <= start_line <= base_line + total_lines`).
    pub start_line: usize,
    /// Number of scrollback lines currently retained by the daemon.
    pub total_lines: usize,
    /// Monotonic index of the oldest retained scrollback line within `epoch`.
    #[serde(default)]
    pub base_line: u64,
    /// Monotonic scrollback coordinate epoch (changes on reflow/clear/reset).
    #[serde(default)]
    pub epoch: u64,
    pub lines: Vec<String>,
}

/// Scrollback request payload for `FrameType::TermScrollbackReq` (0x07).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrollbackRequest {
    /// Request lines strictly before this monotonic scrollback index (`None` = tail).
    #[serde(default)]
    pub before_line: Option<usize>,
    #[serde(default = "default_scrollback_count")]
    pub count: usize,
    /// Optional client-expected `scrollback_epoch`. When supplied and different from
    /// the daemon's current epoch, the daemon replies with `lines: []` and the new
    /// `epoch`/`base_line`/`total_lines` so the client invalidates stale cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u64>,
}

fn default_scrollback_count() -> usize {
    200
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_frame_roundtrip() {
        let f = BinaryFrame::new(
            FrameType::TermViewport,
            7,
            123_456_789,
            Bytes::from_static(b"hello-vt"),
        );
        let enc = f.encode();
        assert_eq!(enc.len(), HEADER_LEN + 8);
        assert_eq!(enc[0], WIRE_VERSION);
        assert_eq!(enc[1], FrameType::TermViewport as u8);
        let dec = BinaryFrame::decode(&enc).unwrap();
        assert_eq!(dec, f);

        let mut bad_ver = enc.to_vec();
        bad_ver[0] = 2;
        assert!(matches!(BinaryFrame::decode(&bad_ver), Err(WireError::BadVersion(2))));
    }

    #[test]
    fn control_envelope_roundtrip() {
        let msg = ClientControl::Sub {
            id: Some("tab-1".into()),
            sub_id: Some(3),
            node_ip: None,
            name: Some("blk-1".into()),
            block_id: None,
            since_seq: 42,
            want_scrollback: false,
            layout: false,
            ticket: None,
            subprotocol: None,
            snapshot_format: Some("ghostsnp".into()),
        };
        let s = serde_json::to_string(&msg).unwrap();
        assert!(s.contains("\"t\":\"sub\""));
        let parsed: ClientControl = serde_json::from_str(&s).unwrap();
        match parsed {
            ClientControl::Sub { sub_id, since_seq, .. } => {
                assert_eq!(sub_id, Some(3));
                assert_eq!(since_seq, 42);
            }
            other => panic!("unexpected variant: {other:?}"),
        }
        // Alias `"subscribe"` also deserializes into `ClientControl::Sub`
        let alias_parsed: ClientControl =
            serde_json::from_str(r#"{"t":"subscribe","sub_num":5,"block_id":"b1","since_seq":9}"#)
                .unwrap();
        assert!(matches!(alias_parsed, ClientControl::Sub { sub_id: Some(5), since_seq: 9, .. }));

        // Server `term_input_ack` roundtrip with `deduped` flag
        let ack = ServerControl::TermInputAck {
            id: "tab-1".into(),
            sub_id: 3,
            client_seq: 11,
            ok: true,
            deduped: true,
            error: None,
        };
        let ack_json = serde_json::to_string(&ack).unwrap();
        assert!(ack_json.contains("\"t\":\"term_input_ack\""));
        assert!(ack_json.contains("\"deduped\":true"));
        let ack_dec: ServerControl = serde_json::from_str(&ack_json).unwrap();
        assert!(matches!(
            ack_dec,
            ServerControl::TermInputAck { client_seq: 11, ok: true, deduped: true, .. }
        ));
    }
}
