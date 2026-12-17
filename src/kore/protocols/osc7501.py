"""OSC 7501 Program Status Protocol parser & state tracker (REX-02).

100% Python stdlib only. Exact compliance with REX OSC 7501 specification:
- Format: ``OSC 7501 ; key=value:key=value (BEL | ST)``
- Probe query: ``OSC 7501 ; ? (BEL | ST)``
- Exact 7 fields: ``state``, ``id``, ``kind``, ``progress``, ``app``, ``title``, ``msg``
- Hard limits: 4096 B max raw sequence, 256 active records LRU per terminal
- Security: strips C0/C1 control characters and Unicode BiDi override codepoints
- Lifecycle: auto-clears ``working``/``blocked`` on ``OSC 133;A`` or child exit
  while preserving ``done``/``error`` until acknowledged
- Compatibility: maps legacy ``OSC 9;4`` progress ONLY until any OSC 7501 is observed
"""

from __future__ import annotations

import base64
import time
from collections import OrderedDict
from dataclasses import dataclass
from typing import Any

PRIORITY_RANK: dict[str, int] = {
    "blocked": 100,
    "error": 80,
    "done": 60,
    "working": 40,
    "idle": 10,
}

VALID_STATES: frozenset[str] = frozenset({"idle", "working", "done", "blocked", "error", "clear"})
VALID_BLOCKED_KINDS: frozenset[str] = frozenset({"permission", "question", "auth"})

MAX_OSC_RAW_BYTES = 4096
MAX_ID_BYTES = 128
MAX_ID_LEVELS = 8
MAX_APP_BYTES = 32
MAX_TITLE_BYTES = 192
MAX_MSG_BYTES = 2048
DEFAULT_MAX_RECORDS = 256
MAX_PENDING_PROBE_REPLIES = 32

OSC_7501_PROBE_REPLY = (
    b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\"
)

# Unicode BiDi formatting / override codepoints to strip.
_BIDI_CODEPOINTS: frozenset[int] = frozenset(
    {
        0x061C,  # ARABIC LETTER MARK
        0x200E,  # LEFT-TO-RIGHT MARK
        0x200F,  # RIGHT-TO-LEFT MARK
        0x202A,  # LRE
        0x202B,  # RLE
        0x202C,  # PDF
        0x202D,  # LRO
        0x202E,  # RLO
        0x2066,  # LRI
        0x2067,  # RLI
        0x2068,  # FSI
        0x2069,  # PDI
    }
)


def sanitize_text(text: str, *, single_line: bool = False, max_bytes: int | None = None) -> str:
    """Strip C0/C1 control chars (U+0000..001F, 0x7F, U+0080..009F) and BiDi overrides.

    When *single_line* is True, CR/LF/TAB are collapsed to spaces before control stripping.
    When *max_bytes* is given, truncates cleanly on a UTF-8 codepoint boundary.
    """
    if single_line:
        text = text.replace("\r\n", " ").replace("\r", " ").replace("\n", " ").replace("\t", " ")
    out_chars: list[str] = []
    for ch in text:
        cp = ord(ch)
        if cp <= 0x1F or cp == 0x7F or (0x80 <= cp <= 0x9F) or cp in _BIDI_CODEPOINTS:
            continue
        out_chars.append(ch)
    cleaned = "".join(out_chars)
    if single_line:
        # Collapse runs of spaces without altering intentional single spaces.
        cleaned = " ".join(cleaned.split())
    if max_bytes is not None:
        raw = cleaned.encode("utf-8")
        if len(raw) > max_bytes:
            # Truncate cleanly on UTF-8 character boundary.
            trimmed = raw[:max_bytes]
            while trimmed and (trimmed[-1] & 0xC0) == 0x80:
                trimmed = trimmed[:-1]
            # Also drop an incomplete leading multi-byte sequence at the end.
            while trimmed:
                try:
                    cleaned = trimmed.decode("utf-8")
                    break
                except UnicodeDecodeError:
                    trimmed = trimmed[:-1]
            else:
                cleaned = ""
    return cleaned


def _has_forbidden_chars(text: str) -> bool:
    for ch in text:
        cp = ord(ch)
        if cp <= 0x1F or cp == 0x7F or (0x80 <= cp <= 0x9F) or cp in _BIDI_CODEPOINTS:
            return True
    return False


def _decode_b64_utf8(raw_b64: str) -> str | None:
    if not raw_b64:
        return ""
    s = raw_b64.strip()
    pad = (-len(s)) % 4
    if pad:
        s += "=" * pad
    try:
        decoded = base64.b64decode(s.encode("ascii"), validate=True)
        return decoded.decode("utf-8")
    except Exception:  # noqa: BLE001
        return None


def _validate_hierarchical_id(raw_id: str) -> str | None:
    """Validate optional hierarchical id (<=8 levels, <=128 B, no control/BiDi chars)."""
    if not raw_id:
        return ""
    if _has_forbidden_chars(raw_id):
        cleaned = sanitize_text(raw_id)
    else:
        cleaned = raw_id
    if not cleaned:
        return ""
    if len(cleaned.encode("utf-8")) > MAX_ID_BYTES:
        return None
    parts = cleaned.split("/")
    if len(parts) > MAX_ID_LEVELS:
        return None
    if any(not p for p in parts):
        return None
    return cleaned


@dataclass
class Osc7501Record:
    """One active OSC 7501 program status record."""

    id: str
    state: str
    kind: str = ""
    progress: int | None = None
    app: str = ""
    title: str = ""
    msg: str = ""
    updated_at: float = 0.0

    @property
    def priority(self) -> int:
        return PRIORITY_RANK.get(self.state, 0)

    def to_dict(
        self,
        *,
        session_key: str = "",
        node_ip: str = "",
        name: str = "",
    ) -> dict[str, Any]:
        return {
            "session_key": session_key,
            "node_ip": node_ip,
            "name": name,
            "id": self.id,
            "state": self.state,
            "kind": self.kind,
            "progress": self.progress,
            "app": self.app,
            "title": self.title,
            "msg": self.msg,
            "priority": self.priority,
            "updated_at": self.updated_at,
        }


def parse_osc7501_payload(
    payload: str, *, now: float | None = None
) -> Osc7501Record | None:
    """Parse the key=value:key=value body of an OSC 7501 sequence.

    Returns an ``Osc7501Record`` (including ``state="clear"``) or ``None`` if invalid.
    """
    if not payload or len(payload.encode("utf-8", errors="ignore")) > MAX_OSC_RAW_BYTES:
        return None
    fields: dict[str, str] = {}
    for pair in payload.split(":"):
        if not pair or "=" not in pair:
            continue
        k, v = pair.split("=", 1)
        k = k.strip()
        if k in ("state", "id", "kind", "progress", "app", "title", "msg"):
            fields[k] = v

    state = fields.get("state", "").strip().lower()
    if state not in VALID_STATES:
        return None

    rec_id = _validate_hierarchical_id(fields.get("id", ""))
    if rec_id is None:
        return None

    kind = ""
    if state == "blocked":
        raw_kind = fields.get("kind", "").strip().lower()
        if raw_kind in VALID_BLOCKED_KINDS:
            kind = raw_kind

    progress: int | None = None
    if state in ("working", "blocked") and "progress" in fields:
        raw_prog = fields["progress"].strip()
        if raw_prog.isascii() and raw_prog.isdigit():
            try:
                val = int(raw_prog)
                if 0 <= val <= 100:
                    progress = val
            except ValueError:
                pass

    app = sanitize_text(fields.get("app", ""), single_line=True, max_bytes=MAX_APP_BYTES)

    title = ""
    if "title" in fields:
        dec_title = _decode_b64_utf8(fields["title"])
        if dec_title is not None:
            title = sanitize_text(dec_title, single_line=True, max_bytes=MAX_TITLE_BYTES)

    msg = ""
    if "msg" in fields:
        dec_msg = _decode_b64_utf8(fields["msg"])
        if dec_msg is not None:
            msg = sanitize_text(dec_msg, single_line=True, max_bytes=MAX_MSG_BYTES)

    ts = time.time() if now is None else float(now)
    return Osc7501Record(
        id=rec_id,
        state=state,
        kind=kind,
        progress=progress,
        app=app,
        title=title,
        msg=msg,
        updated_at=ts,
    )


class Osc7501Tracker:
    """Streaming OSC 7501 + OSC 133;A + legacy OSC 9;4 state tracker per terminal."""

    def __init__(
        self,
        *,
        max_records: int = DEFAULT_MAX_RECORDS,
        max_probe_replies: int = MAX_PENDING_PROBE_REPLIES,
    ) -> None:
        self._max_records = max(1, int(max_records))
        self._max_probe_replies = max(1, int(max_probe_replies))
        self._records: OrderedDict[str, Osc7501Record] = OrderedDict()
        self._osc7501_seen: bool = False
        self._probe_count: int = 0
        self._pending_probe_replies: list[bytes] = []

        # Streaming OSC parser state:
        # 0 = ground, 1 = saw ESC, 2 = inside OSC payload, 3 = saw ESC inside OSC, 4 = overflow (discard until ST/BEL)
        self._pstate: int = 0
        self._pbuf = bytearray()

    @property
    def osc7501_seen(self) -> bool:
        return self._osc7501_seen

    @property
    def probe_count(self) -> int:
        return self._probe_count

    def consume_probe_replies(self) -> list[bytes]:
        """Pop and return any pending probe reply bytes (for bounded VT reply queue)."""
        replies = list(self._pending_probe_replies)
        self._pending_probe_replies.clear()
        return replies

    def feed_bytes(self, data: bytes, *, now: float | None = None) -> list[Osc7501Record]:
        """Feed raw PTY output bytes; returns list of records created/updated in this chunk."""
        if not data:
            return []
        # Fast path when in ground state and no ESC is present.
        if self._pstate == 0 and b"\x1b" not in data:
            return []
        updated: list[Osc7501Record] = []
        pstate = self._pstate
        pbuf = self._pbuf

        for b in data:
            if pstate == 0:  # ground
                if b == 0x1B:
                    pstate = 1
            elif pstate == 1:  # saw ESC
                if b == 0x5D:  # ']' -> OSC start
                    pbuf.clear()
                    pstate = 2
                elif b == 0x1B:
                    pstate = 1
                else:
                    pstate = 0
            elif pstate == 2:  # inside OSC
                if b == 0x07:  # BEL terminates OSC
                    rec = self._dispatch_osc(bytes(pbuf), now=now)
                    if rec is not None:
                        updated.append(rec)
                    pbuf.clear()
                    pstate = 0
                elif b == 0x1B:
                    pstate = 3
                else:
                    # Include prefix + payload; enforce 4096 B hard limit including framing
                    if len(pbuf) >= MAX_OSC_RAW_BYTES:
                        pbuf.clear()
                        pstate = 4
                    else:
                        pbuf.append(b)
            elif pstate == 3:  # saw ESC inside OSC
                if b == 0x5C:  # '\\' -> ST terminates OSC
                    rec = self._dispatch_osc(bytes(pbuf), now=now)
                    if rec is not None:
                        updated.append(rec)
                    pbuf.clear()
                    pstate = 0
                elif b == 0x5D:  # New OSC started immediately after ESC
                    pbuf.clear()
                    pstate = 2
                else:
                    # Aborted OSC
                    pbuf.clear()
                    pstate = 1 if b == 0x1B else 0
            elif pstate == 4:  # overflow: discard until BEL or ST
                if b == 0x07:
                    pstate = 0
                elif b == 0x1B:
                    pstate = 5
            elif pstate == 5:  # saw ESC while in overflow
                if b == 0x5C:
                    pstate = 0
                elif b == 0x5D:
                    pbuf.clear()
                    pstate = 2
                elif b == 0x1B:
                    pstate = 5
                else:
                    pstate = 4

        self._pstate = pstate
        return updated

    def _dispatch_osc(self, raw_body: bytes, *, now: float | None = None) -> Osc7501Record | None:
        try:
            return self._dispatch_osc_inner(raw_body, now=now)
        except Exception:  # noqa: BLE001
            return None

    def _dispatch_osc_inner(
        self, raw_body: bytes, *, now: float | None = None
    ) -> Osc7501Record | None:
        # Total OSC sequence length check: ESC ] (2) + body + ST (2) <= 4096
        if len(raw_body) + 4 > MAX_OSC_RAW_BYTES:
            return None
        try:
            body = raw_body.decode("utf-8")
        except UnicodeDecodeError:
            return None

        if ";" not in body:
            return None
        code, rest = body.split(";", 1)

        if code == "7501":
            if rest.strip() == "?":
                self._probe_count += 1
                if len(self._pending_probe_replies) < self._max_probe_replies:
                    self._pending_probe_replies.append(OSC_7501_PROBE_REPLY)
                return None
            rec = parse_osc7501_payload(rest, now=now)
            if rec is None:
                return None
            self._osc7501_seen = True
            return self._apply_record(rec)

        if code == "133":
            # OSC 133;A marks a fresh shell prompt -> auto-clear working/blocked, preserve done/error.
            mark = rest.split(";", 1)[0].strip()
            if mark == "A":
                cleared = self._clear_transient_states()
                if cleared:
                    ts = time.time() if now is None else float(now)
                    return Osc7501Record(id="", state="clear", updated_at=ts)
            return None

        if code == "9":
            # Legacy Windows Terminal / ConEmu progress: OSC 9;4;<st>[;<pr>]
            if self._osc7501_seen:
                return None
            if rest.startswith("4;"):
                return self._handle_osc9_4(rest[2:], now=now)
            return None

        return None

    def _handle_osc9_4(self, tail: str, *, now: float | None = None) -> Osc7501Record | None:
        parts = tail.split(";")
        if not parts:
            return None
        st = parts[0].strip()
        pr_val: int | None = None
        if len(parts) > 1:
            p1 = parts[1].strip()
            if p1.isascii() and p1.isdigit():
                try:
                    v = int(p1)
                    if 0 <= v <= 100:
                        pr_val = v
                except ValueError:
                    pass
        ts = time.time() if now is None else float(now)
        if st == "0":
            # Remove progress
            removed = self._records.pop("__osc9_4__", None)
            if removed is not None:
                return Osc7501Record(id="__osc9_4__", state="clear", updated_at=ts)
            return None
        if st in ("1", "3"):  # normal / indeterminate progress
            rec = Osc7501Record(
                id="__osc9_4__",
                state="working",
                progress=pr_val if st == "1" else None,
                updated_at=ts,
            )
            return self._apply_record(rec)
        if st == "2":  # error
            rec = Osc7501Record(id="__osc9_4__", state="error", updated_at=ts)
            return self._apply_record(rec)
        if st == "4":  # paused / warning
            rec = Osc7501Record(
                id="__osc9_4__",
                state="blocked",
                kind="question",
                progress=pr_val,
                updated_at=ts,
            )
            return self._apply_record(rec)
        return None

    def _apply_record(self, rec: Osc7501Record) -> Osc7501Record | None:
        if rec.state == "clear":
            if not rec.id:
                self._records.clear()
            else:
                prefix = rec.id + "/"
                to_del = [k for k in self._records if k == rec.id or k.startswith(prefix)]
                for k in to_del:
                    self._records.pop(k, None)
            return rec

        if rec.id in self._records:
            self._records.move_to_end(rec.id)
        self._records[rec.id] = rec
        while len(self._records) > self._max_records:
            self._records.popitem(last=False)
        return rec

    def _clear_transient_states(self) -> list[Osc7501Record]:
        cleared: list[Osc7501Record] = []
        for k in list(self._records.keys()):
            if self._records[k].state in ("working", "blocked"):
                cleared.append(self._records.pop(k))
        return cleared

    def on_process_exit(self, exit_code: int) -> list[Osc7501Record]:
        """Auto-clear working/blocked on child exit while preserving done/error.

        Returns the list of transient records that were cleared (truthy iff activity
        state changed so callers can immediately broadcast updated activity).
        """
        _ = exit_code
        return self._clear_transient_states()

    def clear_ack(self, record_id: str | None = None) -> None:
        """Acknowledge/dismiss done/error records (or a specific record_id subtree)."""
        if record_id is not None:
            prefix = record_id + "/"
            for k in [k for k in self._records if k == record_id or k.startswith(prefix)]:
                self._records.pop(k, None)
            return
        for k in [k for k, v in self._records.items() if v.state in ("done", "error")]:
            self._records.pop(k, None)

    def records(self) -> list[Osc7501Record]:
        """Return active records sorted by descending priority then most recently updated."""
        return sorted(
            self._records.values(),
            key=lambda r: (r.priority, r.updated_at),
            reverse=True,
        )

    def subtree_records(self, prefix: str) -> list[Osc7501Record]:
        """Return active records under a hierarchical id prefix (including exact match)."""
        if not prefix:
            return self.records()
        sub = prefix + "/"
        matched = [
            r for r in self._records.values() if r.id == prefix or r.id.startswith(sub)
        ]
        return sorted(matched, key=lambda r: (r.priority, r.updated_at), reverse=True)

    def highest_priority(self, prefix: str = "") -> Osc7501Record | None:
        """Return the highest-priority record overall (or under hierarchical *prefix*)."""
        recs = self.subtree_records(prefix) if prefix else self.records()
        return recs[0] if recs else None

    def hierarchical_summary(self) -> dict[str, Osc7501Record]:
        """Aggregate highest-priority record per top-level hierarchical id segment."""
        groups: dict[str, Osc7501Record] = {}
        for rec in self.records():
            top = rec.id.split("/", 1)[0] if rec.id else ""
            if top not in groups:
                groups[top] = rec
        return groups
