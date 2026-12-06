"""Versioned ChatEvent v1 protocol for Kore's unified Chat View.

All providers (Claude Code JSONL, Antigravity JSONL, Codex JSONL, ACP JSON-RPC,
Claude stream-json) normalize into these event dicts so the React Workbench only
consumes one stable schema. Pure stdlib.
"""
from __future__ import annotations

import datetime
import hashlib
import time
from typing import Any

PROTOCOL_VERSION = 1

EVENT_TYPES = frozenset({
    "user_message",
    "assistant_delta",
    "assistant_message",
    "thinking",
    "tool_start",
    "tool_result",
    "permission_request",
    "file_change",
    "usage",
    "status",
    "turn_end",
    "error",
    "subagent_update",
    "background_task",
    "task_list",
    "notice",
    "question",
    "agent_message",
    "plan_review",
})


def normalize_ts(value: Any) -> float:
    """Parse an ISO-8601 string or epoch number into unix seconds (float)."""
    if isinstance(value, (int, float)):
        v = float(value)
        # Heuristic: values > 1e12 are milliseconds
        return round(v / 1000.0 if v > 1e12 else v, 3)
    if isinstance(value, str) and value.strip():
        s = value.strip()
        if s.endswith("Z"):
            s = s[:-1] + "+00:00"
        try:
            return round(datetime.datetime.fromisoformat(s).timestamp(), 3)
        except ValueError:
            pass
    return round(time.time(), 3)


def stable_event_id(provider: str, *parts: Any) -> str:
    """Deterministic event ID so reconnects and re-reads deduplicate cleanly."""
    h = hashlib.sha1()
    h.update(provider.encode("utf-8", "replace"))
    for p in parts:
        h.update(b"\x1f")
        h.update(str(p).encode("utf-8", "replace"))
    return f"ev-{provider}-{h.hexdigest()[:16]}"


def make_event(
    event_type: str,
    *,
    session_id: str = "",
    seq: int = 0,
    event_id: str = "",
    ts: Any = None,
    provider: str = "",
    **fields: Any,
) -> dict[str, Any]:
    """Construct a validated ChatEvent v1 dict."""
    if event_type not in EVENT_TYPES:
        raise ValueError(f"unknown ChatEvent type: {event_type!r}")
    out: dict[str, Any] = {
        "v": PROTOCOL_VERSION,
        "id": event_id or stable_event_id(provider or "kore", event_type, seq, ts or time.time_ns()),
        "seq": int(seq),
        "ts": normalize_ts(ts) if ts is not None else round(time.time(), 3),
        "session_id": session_id,
        "type": event_type,
    }
    if provider:
        out["provider"] = provider
    for k, v in fields.items():
        if v is not None:
            out[k] = v
    return out


def validate_event(ev: Any) -> bool:
    """Return True if *ev* is a structurally valid ChatEvent v1 dict."""
    if not isinstance(ev, dict):
        return False
    return (
        ev.get("v") == PROTOCOL_VERSION
        and isinstance(ev.get("id"), str)
        and bool(ev.get("id"))
        and isinstance(ev.get("seq"), int)
        and isinstance(ev.get("type"), str)
        and ev.get("type") in EVENT_TYPES
    )
