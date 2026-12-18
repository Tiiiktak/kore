//! Viewport-first binary snapshot codec (`KORESNP1` + CRC32 + optional zlib).
//!
//! First-paint attach transmits ONLY the visible viewport (~3-6 KiB) with exact
//! cursor state, DEC mode bits, and scrollback line count so any client (iOS,
//! macOS, Web, CLI) renders in <10ms local / <50ms remote without ever blocking
//! on hundreds of kilobytes of scrollback history.

use std::io::{Read, Write};

use flate2::{read::ZlibDecoder, write::ZlibEncoder, Compression};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::model::{CursorState, PaneSize};

pub const MAGIC_KORESNP1: &[u8; 8] = b"KORESNP1";
const FLAG_ZLIB: u8 = 1 << 0;

#[derive(Debug, Error)]
pub enum SnapshotError {
    #[error("snapshot too short ({0} bytes)")]
    TooShort(usize),
    #[error("bad snapshot magic")]
    BadMagic,
    #[error("CRC32 mismatch (expected 0x{expected:08x}, got 0x{actual:08x})")]
    CrcMismatch { expected: u32, actual: u32 },
    #[error("compression error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Compact viewport-first terminal snapshot (sent on attach or persisted in VtStore).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewportSnapshot {
    pub size: PaneSize,
    pub cursor: CursorState,
    pub mode_bits: u32,
    pub seq: u64,
    pub scrollback_lines: usize,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub cwd: String,
    /// ANSI-encoded visible viewport rows (length == `size.rows`).
    pub viewport_ansi: String,
    /// Optional scrollback ANSI payload (omitted on fast first-paint; included in disk checkpoints).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub scrollback_ansi: String,
}

impl ViewportSnapshot {
    /// Encode as `MAGIC(8) + flags(1) + crc32(4) + payload` (compressed if > 512 bytes).
    pub fn to_bytes(&self, compress: bool) -> Result<Vec<u8>, SnapshotError> {
        let json_bytes = serde_json::to_vec(self)?;
        let (flags, body) = if compress && json_bytes.len() > 512 {
            let mut enc = ZlibEncoder::new(Vec::with_capacity(json_bytes.len() / 2), Compression::fast());
            enc.write_all(&json_bytes)?;
            let zipped = enc.finish()?;
            if zipped.len() < json_bytes.len() {
                (FLAG_ZLIB, zipped)
            } else {
                (0, json_bytes)
            }
        } else {
            (0, json_bytes)
        };
        let crc = crc32fast::hash(&body);
        let mut out = Vec::with_capacity(8 + 1 + 4 + body.len());
        out.extend_from_slice(MAGIC_KORESNP1);
        out.push(flags);
        out.extend_from_slice(&crc.to_be_bytes());
        out.extend_from_slice(&body);
        Ok(out)
    }

    /// Decode and verify CRC32 integrity.
    pub fn from_bytes(raw: &[u8]) -> Result<Self, SnapshotError> {
        if raw.len() < 13 {
            return Err(SnapshotError::TooShort(raw.len()));
        }
        if &raw[..8] != MAGIC_KORESNP1 {
            return Err(SnapshotError::BadMagic);
        }
        let flags = raw[8];
        let expected = u32::from_be_bytes([raw[9], raw[10], raw[11], raw[12]]);
        let body = &raw[13..];
        let actual = crc32fast::hash(body);
        if actual != expected {
            return Err(SnapshotError::CrcMismatch { expected, actual });
        }
        let json_bytes = if (flags & FLAG_ZLIB) != 0 {
            const MAX_DECOMPRESSED: u64 = 32 * 1024 * 1024;
            let mut dec = ZlibDecoder::new(body).take(MAX_DECOMPRESSED + 1);
            let mut buf = Vec::new();
            dec.read_to_end(&mut buf)?;
            if buf.len() as u64 > MAX_DECOMPRESSED {
                return Err(SnapshotError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "decompressed snapshot exceeds 32 MiB limit",
                )));
            }
            buf
        } else {
            body.to_vec()
        };
        Ok(serde_json::from_slice(&json_bytes)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::mode_bits;

    #[test]
    fn snapshot_crc_and_zlib_roundtrip() {
        let snap = ViewportSnapshot {
            size: PaneSize::clamped(120, 36, 960, 576),
            cursor: CursorState { x: 4, y: 31, visible: true, style: 0 },
            mode_bits: mode_bits::CURSOR_VISIBLE | mode_bits::BRACKETED_PASTE,
            seq: 9999,
            scrollback_lines: 1200,
            title: "claude — kore".into(),
            cwd: "/tmp/proj".into(),
            viewport_ansi: "line\r\n".repeat(120),
            scrollback_ansi: String::new(),
        };
        let encoded = snap.to_bytes(true).unwrap();
        assert!(encoded.len() < 400, "viewport snapshot should compress tightly, got {}", encoded.len());
        let decoded = ViewportSnapshot::from_bytes(&encoded).unwrap();
        assert_eq!(decoded, snap);

        // Corrupt a payload byte -> must reject CRC mismatch
        let mut bad = encoded.clone();
        let last = bad.len() - 1;
        bad[last] ^= 0xff;
        assert!(matches!(
            ViewportSnapshot::from_bytes(&bad),
            Err(SnapshotError::CrcMismatch { .. })
        ));
    }
}
