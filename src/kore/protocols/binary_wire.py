"""Shared binary WebSocket wire codec, viewport-first snapshot framing & APC nonce (REX-12/14).

100% Python stdlib only. Implements the exact binary framing locked in
``docs/rex-wire-contract.md`` §3.3 & §4.1:
- 12-byte big-endian fixed header ``!BBHQ`` (version=1, ftype, sub_id, seq)
- Frame types ``0x01..0x08``
- Viewport-first ``TERM_SNAPSHOT`` (optional stdlib ``zlib`` compression with
  decompression bomb protection) AND ``GHOSTSNP\\x01\\x00`` TLV framing
- 64-bit nonce anti-spoofing APC framing ``ESC _ kore1;<nonce>;<json> ESC \\``
  (also accepting ``rex1;`` prefix for cross-compat)
"""

from __future__ import annotations

import hmac
import json
import secrets
import struct
import zlib
from typing import Any

WIRE_VERSION = 1
HEADER_FMT = "!BBHQ"
HEADER_SIZE = 12

FTYPE_TERM_DATA = 0x01
FTYPE_TERM_SNAPSHOT = 0x02
FTYPE_TERM_INPUT = 0x03
FTYPE_TERM_RESUME_REQ = 0x04
FTYPE_TERM_RESUME_ACK = 0x05
FTYPE_TERM_SEQ_GAP = 0x06
FTYPE_TERM_APC_EVENT = 0x07
FTYPE_AUDIO_PCM = 0x08

VALID_FTYPES: frozenset[int] = frozenset(
    {
        FTYPE_TERM_DATA,
        FTYPE_TERM_SNAPSHOT,
        FTYPE_TERM_INPUT,
        FTYPE_TERM_RESUME_REQ,
        FTYPE_TERM_RESUME_ACK,
        FTYPE_TERM_SEQ_GAP,
        FTYPE_TERM_APC_EVENT,
        FTYPE_AUDIO_PCM,
    }
)

# Snapshot mode_bits flags (§3.3)
MODE_ALT_SCREEN = 1 << 0
MODE_CURSOR_VISIBLE = 1 << 1
MODE_MOUSE_ANY = 1 << 2
MODE_MOUSE_SGR = 1 << 3
MODE_BRACKETED_PASTE = 1 << 4
MODE_CANONICAL_ECHO = 1 << 5

SNAPSHOT_FLAG_ZLIB = 1 << 0
DEFAULT_MAX_DECOMPRESSED = 128 * 1024 * 1024  # 128 MiB bomb guard

# Audio PCM constants (§3.3)
AUDIO_CODEC_PCM16K_MONO = 1
AUDIO_CODEC_PCM48K_STEREO = 2
AUDIO_DIR_MIC_UP = 0
AUDIO_DIR_SPK_DOWN = 1

# GHOSTSNP TLV framing (REX viewport-first binary snapshot format)
GHOSTSNP_MAGIC = b"GHOSTSNP\x01\x00"
GHOSTSNP_TAG_VIEWPORT = 1
GHOSTSNP_TAG_SCROLLBACK = 2
GHOSTSNP_TAG_MODES = 3
GHOSTSNP_TAG_FINISH = 6

_SNAP_FIXED_FMT = "!HHHHBI"
_SNAP_FIXED_SIZE = struct.calcsize(_SNAP_FIXED_FMT)


def pack_frame(ftype: int, sub_id: int, seq: int, payload: bytes = b"") -> bytes:
    """Pack a 12-byte big-endian ``!BBHQ`` header + raw payload."""
    if not (0 <= ftype <= 0xFF):
        raise ValueError(f"ftype out of range: {ftype}")
    if not (0 <= sub_id <= 0xFFFF):
        raise ValueError(f"sub_id out of range: {sub_id}")
    if not (0 <= seq <= 0xFFFFFFFFFFFFFFFF):
        raise ValueError(f"seq out of range: {seq}")
    if not isinstance(payload, (bytes, bytearray, memoryview)):
        raise TypeError("payload must be bytes-like")
    hdr = struct.pack(HEADER_FMT, WIRE_VERSION, ftype, sub_id, seq)
    return hdr + bytes(payload)


def unpack_frame(raw: bytes) -> tuple[int, int, int, int, bytes]:
    """Unpack a binary wire frame into ``(version, ftype, sub_id, seq, payload)``."""
    if len(raw) < HEADER_SIZE:
        raise ValueError(f"truncated binary frame: {len(raw)} < {HEADER_SIZE}")
    version, ftype, sub_id, seq = struct.unpack_from(HEADER_FMT, raw, 0)
    if version != WIRE_VERSION:
        raise ValueError(f"unsupported wire version: {version}")
    return version, ftype, sub_id, seq, bytes(raw[HEADER_SIZE:])


def encode_snapshot(
    cols: int,
    rows: int,
    cx: int,
    cy: int,
    mode_bits: int,
    viewport: bytes,
    scrollback: bytes = b"",
    *,
    compress: bool = False,
) -> bytes:
    """Encode viewport-first TERM_SNAPSHOT payload (§3.3).

    Layout: ``[u8 flags][u16 cols][u16 rows][u16 cx][u16 cy][u8 mode_bits]
    [u32 viewport_len][viewport_bytes][u32 scrollback_len][scrollback_bytes]``.
    If *compress* is True, bit0 of flags is set and everything after flags is zlib-compressed.
    """
    vp = bytes(viewport)
    sb = bytes(scrollback)
    body = (
        struct.pack(
            _SNAP_FIXED_FMT,
            max(0, min(0xFFFF, int(cols))),
            max(0, min(0xFFFF, int(rows))),
            max(0, min(0xFFFF, int(cx))),
            max(0, min(0xFFFF, int(cy))),
            int(mode_bits) & 0xFF,
            len(vp),
        )
        + vp
        + struct.pack("!I", len(sb))
        + sb
    )
    if compress:
        flags = SNAPSHOT_FLAG_ZLIB
        return bytes([flags]) + zlib.compress(body, level=6)
    return b"\x00" + body


def _safe_zlib_decompress(
    data: bytes, max_bytes: int, *, label: str = "payload"
) -> bytes:
    """Decompress zlib *data* strictly bounded to *max_bytes* (including flush)."""
    budget = max(0, int(max_bytes))
    dobj = zlib.decompressobj()
    out = dobj.decompress(data, budget + 1)
    if len(out) > budget or dobj.unconsumed_tail:
        raise ValueError(f"{label} exceeds max_decompressed limit")
    if not dobj.eof:
        tail = dobj.flush()
        if len(out) + len(tail) > budget:
            raise ValueError(f"{label} exceeds max_decompressed limit")
        out += tail
    return out


def decode_snapshot(
    payload: bytes, *, max_decompressed: int = DEFAULT_MAX_DECOMPRESSED
) -> dict[str, Any]:
    """Decode a viewport-first TERM_SNAPSHOT payload (with zlib bomb guard)."""
    if len(payload) < 1:
        raise ValueError("empty snapshot payload")
    flags = payload[0]
    raw_body = payload[1:]
    if flags & SNAPSHOT_FLAG_ZLIB:
        body = _safe_zlib_decompress(raw_body, max_decompressed, label="snapshot")
    else:
        if len(raw_body) > max(0, int(max_decompressed)):
            raise ValueError("snapshot exceeds max_decompressed limit")
        body = raw_body

    if len(body) < _SNAP_FIXED_SIZE + 4:
        raise ValueError("truncated snapshot body")
    cols, rows, cx, cy, mode_bits, vp_len = struct.unpack_from(_SNAP_FIXED_FMT, body, 0)
    pos = _SNAP_FIXED_SIZE
    if pos + vp_len + 4 > len(body):
        raise ValueError("truncated snapshot viewport")
    viewport = body[pos : pos + vp_len]
    pos += vp_len
    (sb_len,) = struct.unpack_from("!I", body, pos)
    pos += 4
    if pos + sb_len > len(body):
        raise ValueError("truncated snapshot scrollback")
    scrollback = body[pos : pos + sb_len]
    return {
        "flags": flags,
        "compressed": bool(flags & SNAPSHOT_FLAG_ZLIB),
        "cols": cols,
        "rows": rows,
        "cx": cx,
        "cy": cy,
        "mode_bits": mode_bits,
        "viewport": viewport,
        "scrollback": scrollback,
    }


def encode_ghostsnp(
    cols: int,
    rows: int,
    cx: int,
    cy: int,
    mode_bits: int,
    viewport: bytes,
    scrollback: bytes = b"",
    *,
    compress: bool = False,
) -> bytes:
    """Encode a REX ``GHOSTSNP\\x01\\x00`` TLV viewport-first snapshot with CRC32 FINISH."""
    vp = bytes(viewport)
    sb = bytes(scrollback)
    chunks = bytearray(GHOSTSNP_MAGIC)

    # Tag 3: Modes / geometry header
    modes_val = struct.pack("!HHHHBB", cols, rows, cx, cy, mode_bits & 0xFF, 1 if compress else 0)
    chunks += struct.pack("!BI", GHOSTSNP_TAG_MODES, len(modes_val)) + modes_val

    # Tag 1: Viewport ALWAYS emitted BEFORE scrollback (viewport-first!)
    vp_wire = zlib.compress(vp, level=6) if compress else vp
    chunks += struct.pack("!BI", GHOSTSNP_TAG_VIEWPORT, len(vp_wire)) + vp_wire

    # Tag 2: Scrollback history
    if sb:
        sb_wire = zlib.compress(sb, level=6) if compress else sb
        chunks += struct.pack("!BI", GHOSTSNP_TAG_SCROLLBACK, len(sb_wire)) + sb_wire

    # Tag 6: FINISH + CRC32 over all preceding bytes
    crc = zlib.crc32(chunks) & 0xFFFFFFFF
    chunks += struct.pack("!BII", GHOSTSNP_TAG_FINISH, 4, crc)
    return bytes(chunks)


def decode_ghostsnp(
    raw: bytes, *, max_decompressed: int = DEFAULT_MAX_DECOMPRESSED
) -> dict[str, Any]:
    """Decode and CRC-verify a ``GHOSTSNP\\x01\\x00`` TLV viewport-first snapshot."""
    if not raw.startswith(GHOSTSNP_MAGIC):
        raise ValueError("invalid GHOSTSNP magic header")
    pos = len(GHOSTSNP_MAGIC)
    cols = rows = cx = cy = mode_bits = 0
    compressed = False
    viewport = b""
    scrollback = b""
    finished = False
    order: list[int] = []
    remaining_budget = max(0, int(max_decompressed))
    seen_viewport = False
    seen_scrollback = False

    while pos < len(raw):
        if pos + 5 > len(raw):
            raise ValueError("truncated GHOSTSNP TLV header")
        tag, length = struct.unpack_from("!BI", raw, pos)
        val_start = pos + 5
        val_end = val_start + length
        if val_end > len(raw):
            raise ValueError("truncated GHOSTSNP TLV value")
        val = raw[val_start:val_end]

        if tag == GHOSTSNP_TAG_FINISH:
            if length != 4:
                raise ValueError("invalid GHOSTSNP FINISH length")
            (expected_crc,) = struct.unpack("!I", val)
            actual_crc = zlib.crc32(raw[:pos]) & 0xFFFFFFFF
            if actual_crc != expected_crc:
                raise ValueError("GHOSTSNP CRC32 mismatch")
            finished = True
            order.append(tag)
            break

        order.append(tag)
        if tag == GHOSTSNP_TAG_MODES:
            if length < 10:
                raise ValueError("truncated GHOSTSNP MODES block")
            cols, rows, cx, cy, mode_bits, comp_flag = struct.unpack_from("!HHHHBB", val, 0)
            compressed = bool(comp_flag)
        elif tag == GHOSTSNP_TAG_VIEWPORT:
            if seen_viewport:
                raise ValueError("duplicate GHOSTSNP VIEWPORT tag")
            seen_viewport = True
            if compressed:
                viewport = _safe_zlib_decompress(
                    val, remaining_budget, label="GHOSTSNP viewport"
                )
            else:
                if len(val) > remaining_budget:
                    raise ValueError("GHOSTSNP viewport exceeds max_decompressed")
                viewport = val
            remaining_budget -= len(viewport)
        elif tag == GHOSTSNP_TAG_SCROLLBACK:
            if seen_scrollback:
                raise ValueError("duplicate GHOSTSNP SCROLLBACK tag")
            seen_scrollback = True
            if compressed:
                scrollback = _safe_zlib_decompress(
                    val, remaining_budget, label="GHOSTSNP scrollback"
                )
            else:
                if len(val) > remaining_budget:
                    raise ValueError("GHOSTSNP scrollback exceeds max_decompressed")
                scrollback = val
            remaining_budget -= len(scrollback)
        pos = val_end

    if not finished:
        raise ValueError("missing GHOSTSNP FINISH tag")
    return {
        "cols": cols,
        "rows": rows,
        "cx": cx,
        "cy": cy,
        "mode_bits": mode_bits,
        "compressed": compressed,
        "viewport": viewport,
        "scrollback": scrollback,
        "tag_order": order,
    }


def generate_apc_nonce() -> int:
    """Generate a cryptographically random 64-bit unsigned integer APC nonce."""
    return secrets.randbits(64)


def encode_apc_event(
    nonce: int, event: dict[str, Any], *, prefix: str = "kore1"
) -> bytes:
    """Encode an authenticated APC control event: ``ESC _ <prefix>;<nonce>;<json> ESC \\``."""
    if not (0 <= int(nonce) <= 0xFFFFFFFFFFFFFFFF):
        raise ValueError("nonce must be uint64")
    if prefix not in ("kore1", "rex1"):
        raise ValueError(f"invalid APC prefix: {prefix!r}")
    body = json.dumps(event, ensure_ascii=True, separators=(",", ":"))
    if "\x1b" in body:
        body = body.replace("\x1b", "\\u001b")
    return f"\x1b_{prefix};{int(nonce)};{body}\x1b\\".encode("utf-8")


def decode_apc_event(raw: bytes, expected_nonce: int) -> dict[str, Any] | None:
    """Verify 64-bit nonce and decode an APC event frame; return None on spoof/mismatch.

    Supports both ``ESC _ kore1;<nonce>;<json> ESC \\`` / ``ESC _ rex1;<nonce>;<json> ESC \\``
    AND the compact binary ``[u64_be nonce][utf8 json]`` form.
    """
    if not raw or expected_nonce < 0:
        return None
    exp_str = str(int(expected_nonce))

    # Form 1: ESC _ (kore1|rex1);<nonce>;<json> ESC \
    if raw.startswith(b"\x1b_") and raw.endswith(b"\x1b\\"):
        inner = raw[2:-2]
        if b"\x1b" in inner:
            return None
        try:
            text = inner.decode("utf-8")
        except UnicodeDecodeError:
            return None
        parts = text.split(";", 2)
        if len(parts) != 3:
            return None
        prefix, nonce_str, json_str = parts
        if prefix not in ("kore1", "rex1"):
            return None
        if not nonce_str.isdigit():
            return None
        if not hmac.compare_digest(nonce_str, exp_str):
            return None
        try:
            obj = json.loads(json_str)
        except json.JSONDecodeError:
            return None
        return obj if isinstance(obj, dict) else None

    # Form 2: Direct binary [u64_be nonce][utf8 json]
    if len(raw) >= 10:
        (got_nonce,) = struct.unpack_from("!Q", raw, 0)
        if not hmac.compare_digest(str(got_nonce), exp_str):
            return None
        try:
            obj = json.loads(raw[8:].decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError):
            return None
        return obj if isinstance(obj, dict) else None

    return None


def pack_audio_pcm(codec: int, direction: int, samples: bytes) -> bytes:
    """Pack an AUDIO_PCM (0x08) payload: ``[u8 codec][u8 dir][raw int16 LE samples]``."""
    return struct.pack("!BB", int(codec) & 0xFF, int(direction) & 0xFF) + bytes(samples)


def unpack_audio_pcm(payload: bytes) -> tuple[int, int, bytes]:
    """Unpack an AUDIO_PCM payload into ``(codec, direction, samples)``."""
    if len(payload) < 2:
        raise ValueError("truncated AUDIO_PCM payload")
    codec, direction = struct.unpack_from("!BB", payload, 0)
    return codec, direction, bytes(payload[2:])
