"""In-process Pub/Sub ProjectionBroker with monotonic sequence numbers and bounded replay.

Powers real-time WebSocket push of cluster roster updates, session projections, queue
mutations, command receipts, and capability manifests — eliminating blind client polling.
"""
from __future__ import annotations

import collections
import hashlib
import json
import secrets
import threading
from typing import Any, Callable


class ProjectionBroker:
    """Thread-safe broadcast hub with monotonic seq and replay ring buffer."""

    def __init__(self, *, replay_size: int = 400) -> None:
        self._lock = threading.RLock()
        self._seq: int = 0
        self._ring: collections.deque[tuple[int, dict[str, Any]]] = collections.deque(
            maxlen=max(32, int(replay_size))
        )
        self._subs: dict[str, Callable[[dict[str, Any]], None]] = {}
        self._last_roster: dict[str, Any] | None = None
        self._last_roster_digest: str = ""

    @property
    def current_seq(self) -> int:
        with self._lock:
            return self._seq

    @property
    def subscriber_count(self) -> int:
        with self._lock:
            return len(self._subs)

    def latest_roster(self) -> dict[str, Any] | None:
        with self._lock:
            return dict(self._last_roster) if isinstance(self._last_roster, dict) else None

    def subscribe(self, callback: Callable[[dict[str, Any]], None]) -> str:
        sub_id = f"sub_{secrets.token_hex(6)}"
        with self._lock:
            self._subs[sub_id] = callback
        return sub_id

    def unsubscribe(self, sub_id: str) -> None:
        with self._lock:
            self._subs.pop(sub_id, None)

    def publish(self, frame_type: str, payload: dict[str, Any], *, record: bool = True) -> dict[str, Any]:
        with self._lock:
            self._seq += 1
            seq = self._seq
            frame = {"t": frame_type, "seq": seq, **payload}
            if record:
                self._ring.append((seq, frame))
            callbacks = list(self._subs.values())

        for cb in callbacks:
            try:
                cb(frame)
            except Exception:  # noqa: BLE001 - a slow/dead subscriber must never stall broadcast
                pass
        return frame

    def publish_roster(self, roster: dict[str, Any], *, force: bool = False) -> bool:
        """Broadcast `roster_update` only when roster content actually changed (or forced)."""
        if not isinstance(roster, dict):
            return False
        # Compute stable digest ignoring ephemeral server timestamps if any
        digest_src = json.dumps(
            {
                "ok": roster.get("ok"),
                "prefix": roster.get("prefix"),
                "version": roster.get("version"),
                "nodes": roster.get("nodes"),
                "sessions": roster.get("sessions"),
                "labels": roster.get("labels"),
            },
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        )
        digest = hashlib.sha1(digest_src.encode("utf-8")).hexdigest()
        with self._lock:
            changed = force or digest != self._last_roster_digest
            self._last_roster = dict(roster)
            self._last_roster_digest = digest
        if not changed:
            return False
        self.publish("roster_update", {"roster": roster}, record=False)
        return True

    def replay_since(self, after_seq: int, *, limit: int = 100) -> list[dict[str, Any]]:
        """Return recorded frames strictly after *after_seq* for reconnect catch-up."""
        aseq = max(0, int(after_seq))
        lim = max(1, min(400, int(limit)))
        with self._lock:
            out = [frame for seq, frame in self._ring if seq > aseq]
        return out[:lim]
