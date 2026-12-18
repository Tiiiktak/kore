"""Host-local client telemetry & transport diagnostics collector (stdlib only, Python >= 3.9).

Records bounded, privacy-sanitized client diagnostics events (browser/WebView/native
environment, WebSocket/SSE transport lifecycle, fallback latency, reconnect reasons,
resize/mobile display transitions, and JS runtime errors) to host-local storage
(`<KORE_RUNTIME_DIR>/telemetry.jsonl` with automatic 5 MiB rotation) plus an in-memory
ring buffer for fast `GET /api/kore/telemetry` inspection.

Hard invariants:
- 100% Python stdlib; never blocks the HTTP server on NFS/GPFS (always host-local).
- Strict secret scrubbing: keys matching token/secret/password/cookie/authorization
  are stripped; string values are truncated; never stores terminal PTY contents.
- Bounded memory (500-event ring) and bounded disk (5 MiB active + 1 rotated `.prev`).
"""
from __future__ import annotations

import json
import os
import re
import threading
import time
from collections import Counter, deque
from typing import Any

MAX_BATCH_BYTES = 32 * 1024
MAX_BATCH_EVENTS = 50
MAX_RING_EVENTS = 500
MAX_LOG_BYTES = 5 * 1024 * 1024
MAX_STR_LEN = 512
MAX_DICT_KEYS = 32
MAX_LIST_ITEMS = 16

_SENSITIVE_KEY_RE = re.compile(
    r"(token|secret|password|passwd|cookie|authorization|api[_-]?key|private[_-]?key)",
    re.IGNORECASE,
)
_BEARER_VALUE_RE = re.compile(r"(?i)\b(?:bearer\s+[A-Za-z0-9._~+/=-]{8,}|token=[A-Za-z0-9._~+/=-]{8,})")


def _default_runtime_dir() -> str:
    env_rt = (os.environ.get("KORE_RUNTIME_DIR") or "").strip()
    if env_rt:
        return os.path.abspath(os.path.expanduser(env_rt))
    uid = os.getuid() if hasattr(os, "getuid") else 0
    return f"/tmp/kore-{uid}"


def _sanitize_value(val: Any, depth: int = 0) -> Any:
    if depth > 3:
        return None
    if val is None or isinstance(val, (bool, int)):
        return val
    if isinstance(val, float):
        if val != val or val in (float("inf"), float("-inf")):
            return None
        return round(val, 3)
    if isinstance(val, str):
        cleaned = _BEARER_VALUE_RE.sub("<redacted>", val)
        if len(cleaned) > MAX_STR_LEN:
            cleaned = cleaned[: MAX_STR_LEN - 3] + "..."
        return cleaned
    if isinstance(val, dict):
        out: dict[str, Any] = {}
        count = 0
        for k, v in val.items():
            if count >= MAX_DICT_KEYS:
                break
            ks = str(k)[:64]
            if not ks or _SENSITIVE_KEY_RE.search(ks):
                continue
            sv = _sanitize_value(v, depth + 1)
            if sv is not None:
                out[ks] = sv
                count += 1
        return out
    if isinstance(val, (list, tuple)):
        return [_sanitize_value(item, depth + 1) for item in val[:MAX_LIST_ITEMS]]
    return _sanitize_value(str(val), depth + 1)


def _clean_event_type(raw: Any) -> str:
    s = re.sub(r"[^A-Za-z0-9_.-]+", "_", str(raw or "").strip())[:64]
    return s or "unknown"


class ClientTelemetryStore:
    """Thread-safe ring buffer + bounded host-local JSONL sink for client telemetry."""

    def __init__(self, log_path: str | None = None, *, max_ring: int = MAX_RING_EVENTS, max_log_bytes: int = MAX_LOG_BYTES) -> None:
        self.log_path = log_path or os.path.join(_default_runtime_dir(), "telemetry.jsonl")
        self.max_ring = max(50, int(max_ring))
        self.max_log_bytes = max(64 * 1024, int(max_log_bytes))
        self._lock = threading.Lock()
        self._ring: deque[dict[str, Any]] = deque(maxlen=self.max_ring)
        self._total_ingested = 0
        self._hydrated = False

    def _hydrate_locked(self) -> None:
        if self._hydrated:
            return
        self._hydrated = True
        try:
            if not os.path.isfile(self.log_path):
                return
            with open(self.log_path, "rb") as fh:
                try:
                    fh.seek(0, os.SEEK_END)
                    size = fh.tell()
                    if size > 512 * 1024:
                        fh.seek(size - 512 * 1024)
                        fh.readline()  # discard partial leading line
                    else:
                        fh.seek(0)
                except OSError:
                    fh.seek(0)
                for raw_line in fh:
                    line = raw_line.decode("utf-8", "replace").strip()
                    if not line:
                        continue
                    try:
                        rec = json.loads(line)
                    except ValueError:
                        continue
                    if isinstance(rec, dict):
                        self._ring.append(rec)
        except OSError:
            pass

    def _rotate_if_needed_locked(self) -> None:
        try:
            if os.path.isfile(self.log_path) and os.path.getsize(self.log_path) >= self.max_log_bytes:
                prev = self.log_path + ".prev"
                os.replace(self.log_path, prev)
        except OSError:
            pass

    def ingest_batch(
        self,
        payload: dict[str, Any],
        *,
        remote_addr: str = "",
        user_agent: str = "",
    ) -> dict[str, Any]:
        """Validate, sanitize, and persist a batch of client telemetry events."""
        if not isinstance(payload, dict):
            raise ValueError("telemetry payload must be a JSON object")

        raw_events = payload.get("events")
        if raw_events is None:
            # Allow single-event convenience shape `{type, data, ts}`
            if payload.get("type"):
                raw_events = [payload]
            else:
                raise ValueError("events list is required")
        if not isinstance(raw_events, list):
            raise ValueError("events must be a list")

        now = time.time()
        tab_id = _sanitize_value(str(payload.get("tab_id") or "")[:64]) or ""
        client_id = _sanitize_value(str(payload.get("client_id") or "")[:64]) or ""
        app_version = _sanitize_value(str(payload.get("app_version") or "")[:32]) or ""
        env_snap = _sanitize_value(payload.get("env")) if isinstance(payload.get("env"), dict) else None
        ua_clean = _sanitize_value(user_agent[:300]) if user_agent else ""
        addr_clean = _sanitize_value(remote_addr[:64]) if remote_addr else ""

        records: list[dict[str, Any]] = []
        for item in raw_events[:MAX_BATCH_EVENTS]:
            if not isinstance(item, dict):
                continue
            ev_type = _clean_event_type(item.get("type"))
            client_ts = item.get("ts")
            if isinstance(client_ts, (int, float)) and client_ts > 0:
                ts_val = round(float(client_ts), 3)
            else:
                ts_val = round(now * 1000.0, 3)
            data = _sanitize_value(item.get("data")) if isinstance(item.get("data"), dict) else {}
            rec: dict[str, Any] = {
                "rx_ts": round(now, 3),
                "ts": ts_val,
                "type": ev_type,
                "tab_id": tab_id,
                "client_id": client_id,
                "remote_addr": addr_clean,
                "ua": ua_clean,
                "data": data,
            }
            if app_version:
                rec["app_version"] = app_version
            if env_snap and ev_type == "client_boot":
                rec["env"] = env_snap
            records.append(rec)

        if not records:
            return {"ok": True, "accepted": 0}

        lines = [json.dumps(r, ensure_ascii=False, separators=(",", ":")) + "\n" for r in records]
        with self._lock:
            self._hydrate_locked()
            for r in records:
                self._ring.append(r)
            self._total_ingested += len(records)
            try:
                parent = os.path.dirname(self.log_path)
                if parent:
                    os.makedirs(parent, mode=0o700, exist_ok=True)
                self._rotate_if_needed_locked()
                fd = os.open(self.log_path, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600)
                try:
                    with os.fdopen(fd, "w", encoding="utf-8") as fh:
                        fh.writelines(lines)
                except Exception:
                    try:
                        os.close(fd)
                    except OSError:
                        pass
                    raise
            except OSError:
                # Non-fatal: ring buffer still retains events for live inspection.
                pass

        return {"ok": True, "accepted": len(records)}

    def query(
        self,
        *,
        limit: int = 100,
        event_type: str = "",
        tab_id: str = "",
        include_summary: bool = True,
    ) -> dict[str, Any]:
        limit = max(1, min(self.max_ring, int(limit or 100)))
        ev_filter = event_type.strip()
        tab_filter = tab_id.strip()
        with self._lock:
            self._hydrate_locked()
            snapshot = list(self._ring)
            total_ingested = self._total_ingested

        filtered = snapshot
        if ev_filter:
            filtered = [r for r in filtered if r.get("type") == ev_filter]
        if tab_filter:
            filtered = [r for r in filtered if r.get("tab_id") == tab_filter]
        sliced = filtered[-limit:]

        out: dict[str, Any] = {
            "ok": True,
            "path": self.log_path,
            "ring_size": len(snapshot),
            "total_ingested": total_ingested,
            "count": len(sliced),
            "events": sliced,
        }
        if include_summary:
            out["summary"] = self._summarize(snapshot)
        return out

    @staticmethod
    def _summarize(events: list[dict[str, Any]]) -> dict[str, Any]:
        by_type: Counter[str] = Counter()
        close_reasons: Counter[str] = Counter()
        fallback_reasons: Counter[str] = Counter()
        clients: dict[str, dict[str, Any]] = {}
        ws_handshakes: list[float] = []
        fallback_waits: list[float] = []
        ttff_by_wire: dict[str, list[float]] = {}
        recent_errors: list[dict[str, Any]] = []

        for r in events:
            t = str(r.get("type") or "unknown")
            by_type[t] += 1
            data = r.get("data") if isinstance(r.get("data"), dict) else {}
            tid = str(r.get("tab_id") or r.get("remote_addr") or "anon")
            c = clients.setdefault(
                tid,
                {
                    "tab_id": tid,
                    "ua": str(r.get("ua") or ""),
                    "remote_addr": str(r.get("remote_addr") or ""),
                    "last_seen": 0.0,
                    "events": 0,
                    "ws_opens": 0,
                    "ws_closes": 0,
                    "sse_fallbacks": 0,
                    "last_transport": "",
                },
            )
            c["events"] += 1
            c["last_seen"] = max(c["last_seen"], float(r.get("rx_ts") or 0.0))
            if r.get("ua"):
                c["ua"] = str(r["ua"])
            if t == "client_boot":
                env = r.get("env") if isinstance(r.get("env"), dict) else data
                if isinstance(env, dict):
                    c["mobile"] = bool(env.get("is_mobile"))
                    c["viewport"] = env.get("viewport")
                    c["mobile_display_mode"] = env.get("mobile_display_mode")
                    c["ws_api"] = env.get("ws_api")
                    c["connection"] = env.get("connection")
            elif t == "ws_open":
                c["ws_opens"] += 1
                c["last_transport"] = "ws_open"
                hm = data.get("handshake_ms")
                if isinstance(hm, (int, float)) and hm >= 0:
                    ws_handshakes.append(float(hm))
            elif t == "ws_close":
                c["ws_closes"] += 1
                reason = str(data.get("reason") or f"code:{data.get('code', '')}").strip()
                if reason:
                    close_reasons[reason] += 1
            elif t == "ws_transport_state":
                to_state = str(data.get("to") or "")
                if to_state:
                    c["last_transport"] = to_state
            elif t == "term_fallback_sse":
                c["sse_fallbacks"] += 1
                c["last_transport"] = "sse"
                fr = str(data.get("reason") or "unknown")
                fallback_reasons[fr] += 1
                wm = data.get("wait_ms")
                if isinstance(wm, (int, float)) and wm >= 0:
                    fallback_waits.append(float(wm))
            elif t == "term_first_frame":
                wire = str(data.get("wire") or "unknown")
                ms = data.get("ttff_ms")
                if isinstance(ms, (int, float)) and ms >= 0:
                    ttff_by_wire.setdefault(wire, []).append(float(ms))
            elif t in ("page_error", "unhandled_rejection", "ws_error", "term_sse_error"):
                recent_errors.append(
                    {
                        "rx_ts": r.get("rx_ts"),
                        "tab_id": tid,
                        "type": t,
                        "data": data,
                    }
                )

        def _avg(nums: list[float]) -> float | None:
            return round(sum(nums) / len(nums), 1) if nums else None

        sorted_clients = sorted(clients.values(), key=lambda x: x["last_seen"], reverse=True)[:20]
        return {
            "by_type": dict(by_type),
            "ws_close_reasons": dict(close_reasons.most_common(10)),
            "fallback_reasons": dict(fallback_reasons.most_common(10)),
            "avg_ws_handshake_ms": _avg(ws_handshakes),
            "avg_fallback_wait_ms": _avg(fallback_waits),
            "avg_ttff_ms_by_wire": {k: _avg(v) for k, v in ttff_by_wire.items()},
            "clients": sorted_clients,
            "recent_errors": recent_errors[-15:],
        }


_DEFAULT_STORE: ClientTelemetryStore | None = None
_DEFAULT_LOCK = threading.Lock()


def get_telemetry_store() -> ClientTelemetryStore:
    global _DEFAULT_STORE
    with _DEFAULT_LOCK:
        if _DEFAULT_STORE is None:
            _DEFAULT_STORE = ClientTelemetryStore()
        return _DEFAULT_STORE
