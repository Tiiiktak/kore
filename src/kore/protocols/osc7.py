"""Streaming OSC 7 current working directory parser & tracker.

100% Python stdlib only. Parses xterm / VTE / Ghostty / Kitty ``OSC 7``
working-directory notifications:

    ESC ] 7 ; file://<host><path> (BEL | ESC \\)

Features:
- Streaming byte-by-byte parser safe across arbitrary PTY read chunk boundaries
- Bounded 4096-byte sequence buffer with safe overflow discard until BEL/ST
- Percent-decoding (``urllib.parse.unquote``) and C0/C1/BiDi sanitization
- Host validation distinguishing local hosts (empty, ``localhost``, local
  hostname / short hostname) from remote SSH hosts
"""

from __future__ import annotations

import socket
import time
import urllib.parse
from dataclasses import dataclass

from kore.protocols.osc7501 import sanitize_text

MAX_OSC7_RAW_BYTES = 4096
MAX_OSC7_PATH_BYTES = 4096


_CACHED_LOCAL_HOSTS: frozenset[str] | None = None


def _default_local_hosts() -> frozenset[str]:
    global _CACHED_LOCAL_HOSTS
    if _CACHED_LOCAL_HOSTS is not None:
        return _CACHED_LOCAL_HOSTS
    hosts = {"", "localhost", "127.0.0.1", "::1"}
    try:
        hn = socket.gethostname().strip().lower()
        if hn:
            hosts.add(hn)
            short = hn.split(".", 1)[0].strip()
            if short:
                hosts.add(short)
    except OSError:
        pass
    _CACHED_LOCAL_HOSTS = frozenset(hosts)
    return _CACHED_LOCAL_HOSTS


@dataclass(frozen=True)
class Osc7Record:
    """One parsed OSC 7 working-directory notification."""

    path: str
    host: str
    is_local: bool
    updated_mono: float = 0.0
    updated_wall: float = 0.0


def parse_osc7_payload(
    payload: str,
    *,
    local_hosts: frozenset[str] | set[str] | None = None,
    now_mono: float | None = None,
    now_wall: float | None = None,
) -> Osc7Record | None:
    """Parse the body after ``7;`` in an OSC 7 sequence (expects ``file://...``).

    Returns ``Osc7Record`` or ``None`` if malformed or invalid.
    """
    if not payload or len(payload.encode("utf-8", errors="ignore")) > MAX_OSC7_RAW_BYTES:
        return None
    raw = payload.strip()
    if not raw.lower().startswith("file://"):
        return None

    # Parse file://<host><path> manually so malformed IPv6 brackets never raise
    # ValueError from urllib.parse.urlsplit and literal '#'/'?' in paths are preserved.
    after_scheme = raw[7:]
    slash_idx = after_scheme.find("/")
    if slash_idx < 0:
        return None
    raw_host = after_scheme[:slash_idx]
    raw_path = after_scheme[slash_idx:]
    if not raw_path:
        return None

    if "@" in raw_host:
        raw_host = raw_host.rsplit("@", 1)[1]
    was_bracketed = False
    if raw_host.startswith("["):
        if not raw_host.endswith("]"):
            return None
        raw_host = raw_host[1:-1]
        if "[" in raw_host or "]" in raw_host:
            return None
        was_bracketed = True
    elif "[" in raw_host or "]" in raw_host:
        return None
    if any(ch.isspace() or ord(ch) < 0x20 for ch in raw_host):
        return None
    if not was_bracketed and ":" in raw_host:
        if raw_host.count(":") == 1:
            h_part, p_part = raw_host.split(":", 1)
            if not (p_part.isascii() and p_part.isdigit()):
                return None
            raw_host = h_part
        else:
            return None

    try:
        host = sanitize_text(urllib.parse.unquote(raw_host), single_line=True, max_bytes=255)
        raw_decoded = urllib.parse.unquote(raw_path)
    except ValueError:
        return None
    if "\x00" in raw_decoded:
        return None
    path = sanitize_text(raw_decoded, single_line=False, max_bytes=MAX_OSC7_PATH_BYTES)
    if not path or not path.startswith("/"):
        return None

    # Normalize redundant trailing slash except for root "/".
    if len(path) > 1 and path.endswith("/"):
        path = path.rstrip("/") or "/"

    allowed_local = (
        frozenset(h.lower() for h in local_hosts)
        if local_hosts is not None
        else _default_local_hosts()
    )
    is_local = host.lower() in allowed_local

    return Osc7Record(
        path=path,
        host=host,
        is_local=is_local,
        updated_mono=time.monotonic() if now_mono is None else float(now_mono),
        updated_wall=time.time() if now_wall is None else float(now_wall),
    )


class Osc7Tracker:
    """Streaming OSC 7 parser and state tracker per PTY session."""

    def __init__(self, *, local_hosts: frozenset[str] | set[str] | None = None) -> None:
        self._local_hosts: frozenset[str] = (
            frozenset(h.lower() for h in local_hosts)
            if local_hosts is not None
            else _default_local_hosts()
        )
        self._last_record: Osc7Record | None = None
        self._local_cwd: str = ""
        self._local_updated_mono: float = 0.0

        # Streaming state:
        # 0 = ground, 1 = saw ESC, 2 = inside OSC, 3 = saw ESC inside OSC,
        # 4 = overflow discard until BEL/ST, 5 = saw ESC in overflow
        self._pstate: int = 0
        self._pbuf = bytearray()

    @property
    def last_record(self) -> Osc7Record | None:
        return self._last_record

    @property
    def current_cwd(self) -> str:
        """Most recently reported local CWD (empty string if none)."""
        return self._local_cwd

    @property
    def local_updated_mono(self) -> float:
        return self._local_updated_mono

    @property
    def last_cwd(self) -> str:
        """Most recently reported CWD (local or remote)."""
        return self._last_record.path if self._last_record is not None else ""

    @property
    def last_host(self) -> str:
        return self._last_record.host if self._last_record is not None else ""

    @property
    def last_is_local(self) -> bool:
        return self._last_record.is_local if self._last_record is not None else True

    @property
    def updated_mono(self) -> float:
        return self._last_record.updated_mono if self._last_record is not None else 0.0

    def is_ground_state(self) -> bool:
        return self._pstate == 0

    def feed_bytes(
        self,
        data: bytes,
        *,
        now_mono: float | None = None,
        now_wall: float | None = None,
    ) -> list[Osc7Record]:
        """Feed raw PTY output bytes; returns any valid OSC 7 records parsed in this chunk."""
        if not data:
            return []
        # Fast path when in ground state and no ESC is present.
        if self._pstate == 0 and b"\x1b" not in data:
            return []

        records: list[Osc7Record] = []
        pstate = self._pstate
        pbuf = self._pbuf

        for b in data:
            if pstate == 0:
                if b == 0x1B:
                    pstate = 1
            elif pstate == 1:
                if b == 0x5D:  # ']'
                    pbuf.clear()
                    pstate = 2
                elif b == 0x1B:
                    pstate = 1
                else:
                    pstate = 0
            elif pstate == 2:
                if b == 0x07:  # BEL
                    rec = self._dispatch_osc(bytes(pbuf), now_mono=now_mono, now_wall=now_wall)
                    if rec is not None:
                        records.append(rec)
                    pbuf.clear()
                    pstate = 0
                elif b == 0x1B:
                    pstate = 3
                else:
                    if len(pbuf) >= MAX_OSC7_RAW_BYTES:
                        pbuf.clear()
                        pstate = 4
                    else:
                        pbuf.append(b)
            elif pstate == 3:
                if b == 0x5C:  # '\\' (ST)
                    rec = self._dispatch_osc(bytes(pbuf), now_mono=now_mono, now_wall=now_wall)
                    if rec is not None:
                        records.append(rec)
                    pbuf.clear()
                    pstate = 0
                elif b == 0x5D:  # immediate new OSC
                    pbuf.clear()
                    pstate = 2
                else:
                    pbuf.clear()
                    pstate = 1 if b == 0x1B else 0
            elif pstate == 4:
                if b == 0x07:
                    pstate = 0
                elif b == 0x1B:
                    pstate = 5
            elif pstate == 5:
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
        return records

    def _dispatch_osc(
        self,
        raw_body: bytes,
        *,
        now_mono: float | None = None,
        now_wall: float | None = None,
    ) -> Osc7Record | None:
        if len(raw_body) + 4 > MAX_OSC7_RAW_BYTES:
            return None
        if not raw_body.startswith(b"7;"):
            return None
        try:
            body = raw_body[2:].decode("utf-8")
        except UnicodeDecodeError:
            return None
        try:
            rec = parse_osc7_payload(
                body,
                local_hosts=self._local_hosts,
                now_mono=now_mono,
                now_wall=now_wall,
            )
        except Exception:  # noqa: BLE001
            return None
        if rec is None:
            return None
        self._last_record = rec
        if rec.is_local:
            self._local_cwd = rec.path
            self._local_updated_mono = rec.updated_mono
        return rec
