"""kore.chat — unified multi-agent chat events, transcript readers, and structured runtimes.

Pure Python standard library (no third-party runtime dependencies).
"""
from __future__ import annotations

from .events import EVENT_TYPES, PROTOCOL_VERSION, make_event, normalize_ts, stable_event_id

__all__ = [
    "EVENT_TYPES",
    "PROTOCOL_VERSION",
    "make_event",
    "normalize_ts",
    "stable_event_id",
]
