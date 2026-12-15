"""In-process non-blocking Pub/Sub ProjectionBroker with monotonic seq and bounded queues.

Implements a T3-style LiveStreamBudget per subscriber:
- Each subscriber owns a bounded `queue.Queue` (default 256 frames) and a byte budget
  (default 4 MiB) drained by its own lightweight daemon writer thread.
- `publish*()` NEVER executes blocking I/O on the publisher's thread.
- Stalled or slow consumers whose queue or byte budget overflows are evicted cleanly
  (invoking their optional `on_drop` callback) without ever blocking the publisher or
  other healthy subscribers.
- `subscribe(..., replay_after_seq=...)` atomically registers and enqueues replay frames
  under the broker lock so zero frames are missed or duplicated between snapshot and live
  stream.
"""
from __future__ import annotations

import collections
import hashlib
import json
import queue
import secrets
import threading
import time
from typing import Any, Callable

_DEFAULT_MAX_QUEUE_SIZE = 256
_DEFAULT_MAX_QUEUE_BYTES = 4 * 1024 * 1024  # 4 MiB
_SENTINEL = object()


def _estimate_frame_bytes(frame: dict[str, Any]) -> int:
    try:
        return len(json.dumps(frame, ensure_ascii=False, separators=(",", ":")).encode("utf-8"))
    except (TypeError, ValueError):
        return 256


class _Subscriber:
    """Per-subscriber bounded queue + dedicated daemon writer thread."""

    def __init__(
        self,
        sub_id: str,
        send_fn: Callable[[dict[str, Any]], Any],
        *,
        max_queue_size: int,
        max_queue_bytes: int,
        on_drop: Callable[[str], None] | None,
        on_writer_exit: Callable[[str, str], None],
    ) -> None:
        self.sub_id = sub_id
        self.send_fn = send_fn
        self.max_queue_size = max(1, int(max_queue_size))
        self.max_queue_bytes = max(1024, int(max_queue_bytes))
        self.on_drop = on_drop
        self._on_writer_exit = on_writer_exit

        self._q: queue.Queue[Any] = queue.Queue(maxsize=self.max_queue_size)
        self._mu = threading.Lock()
        self._queued_bytes = 0
        self._closed = False
        self._in_send = False
        self._drop_notified = False
        self._idle = threading.Event()
        self._idle.set()
        self._started = threading.Event()
        self._thread = threading.Thread(
            target=self._writer_loop,
            name=f"kore-broker-{sub_id[-6:]}",
            daemon=True,
        )

    def start(self) -> None:
        self._thread.start()
        self._started.wait(0.05)

    def try_enqueue(self, frame: dict[str, Any], frame_bytes: int) -> tuple[bool, str]:
        """Non-blocking O(1) enqueue. Returns (ok, fail_reason)."""
        with self._mu:
            if self._closed:
                return False, "closed"
            if self._queued_bytes + frame_bytes > self.max_queue_bytes:
                return False, "byte_budget_exceeded"
            try:
                self._q.put_nowait((frame, frame_bytes))
            except queue.Full:
                return False, "queue_full"
            self._queued_bytes += frame_bytes
            self._idle.clear()
            return True, ""

    def close(self, reason: str = "", *, notify_drop: bool = False) -> None:
        cb: Callable[[str], None] | None = None
        with self._mu:
            if self._closed:
                return
            self._closed = True
            if notify_drop and self.on_drop is not None and not self._drop_notified:
                self._drop_notified = True
                cb = self.on_drop
            # Drain queued frames so the writer sees the sentinel immediately
            while True:
                try:
                    self._q.get_nowait()
                except queue.Empty:
                    break
            self._queued_bytes = 0
            try:
                self._q.put_nowait(_SENTINEL)
            except queue.Full:
                pass
            self._idle.set()

        if cb is not None:
            try:
                cb(reason or "dropped")
            except Exception:  # noqa: BLE001 - drop hook must never crash broker
                pass

    def wait_idle(self, timeout: float = 1.0) -> bool:
        return self._idle.wait(timeout)

    def maybe_yield_fast(self, timeout: float = 0.001) -> None:
        """If this subscriber is not currently blocked inside send_fn, allow a tiny
        sub-millisecond window for fast in-memory callbacks to finish draining."""
        if self._in_send or self._closed:
            return
        self._idle.wait(timeout)

    def _writer_loop(self) -> None:
        self._started.set()
        while True:
            item = self._q.get()
            if item is _SENTINEL:
                return
            frame, frame_bytes = item
            with self._mu:
                self._queued_bytes = max(0, self._queued_bytes - frame_bytes)
                closed = self._closed
            if closed:
                return
            self._in_send = True
            try:
                res = self.send_fn(frame)
                if res is False:
                    self._on_writer_exit(self.sub_id, "send_failed")
                    return
            except Exception:  # noqa: BLE001 - dead/broken subscriber must never crash writer
                self._on_writer_exit(self.sub_id, "send_error")
                return
            finally:
                self._in_send = False
                with self._mu:
                    if self._q.empty():
                        self._idle.set()


class ProjectionBroker:
    """Thread-safe non-blocking broadcast hub with monotonic seq and replay ring buffer."""

    def __init__(
        self,
        *,
        replay_size: int = 400,
        max_queue_size: int = _DEFAULT_MAX_QUEUE_SIZE,
        max_queue_bytes: int = _DEFAULT_MAX_QUEUE_BYTES,
    ) -> None:
        self._lock = threading.RLock()
        self._seq: int = 0
        self._ring: collections.deque[tuple[int, dict[str, Any], int]] = collections.deque(
            maxlen=max(32, int(replay_size))
        )
        self._subscribers: dict[str, _Subscriber] = {}
        # Keep `_subs` alias for any internal diagnostics expecting the old attribute
        self._subs = self._subscribers
        self._default_max_queue_size = max(1, int(max_queue_size))
        self._default_max_queue_bytes = max(1024, int(max_queue_bytes))
        self._last_roster: dict[str, Any] | None = None
        self._last_roster_digest: str = ""
        self._total_published: int = 0
        self._total_dropped: int = 0

    @property
    def current_seq(self) -> int:
        with self._lock:
            return self._seq

    @property
    def subscriber_count(self) -> int:
        with self._lock:
            return len(self._subscribers)

    def latest_roster(self) -> dict[str, Any] | None:
        with self._lock:
            return dict(self._last_roster) if isinstance(self._last_roster, dict) else None

    def _evict_from_writer(self, sub_id: str, reason: str) -> None:
        with self._lock:
            sub = self._subscribers.pop(sub_id, None)
            if sub is not None:
                self._total_dropped += 1
        if sub is not None:
            sub.close(reason, notify_drop=True)

    def subscribe(
        self,
        callback: Callable[[dict[str, Any]], Any],
        *,
        replay_after_seq: int = 0,
        max_queue_size: int | None = None,
        max_queue_bytes: int | None = None,
        on_drop: Callable[[str], None] | None = None,
    ) -> str:
        """Register a subscriber atomically with optional replay after *replay_after_seq*."""
        sub_id = f"sub_{secrets.token_hex(6)}"
        sub = _Subscriber(
            sub_id,
            callback,
            max_queue_size=self._default_max_queue_size if max_queue_size is None else max_queue_size,
            max_queue_bytes=self._default_max_queue_bytes if max_queue_bytes is None else max_queue_bytes,
            on_drop=on_drop,
            on_writer_exit=self._evict_from_writer,
        )
        aseq = max(0, int(replay_after_seq))
        drop_reason = ""
        with self._lock:
            if aseq > 0:
                for seq, frame, fbytes in self._ring:
                    if seq > aseq:
                        ok, reason = sub.try_enqueue(frame, fbytes)
                        if not ok:
                            drop_reason = reason
                            self._total_dropped += 1
                            break
            if not drop_reason:
                self._subscribers[sub_id] = sub

        if drop_reason:
            sub.close(drop_reason, notify_drop=True)
            return sub_id

        sub.start()
        return sub_id

    def unsubscribe(self, sub_id: str) -> None:
        with self._lock:
            sub = self._subscribers.pop(sub_id, None)
        if sub is not None:
            sub.close("unsubscribed", notify_drop=False)

    def publish(self, frame_type: str, payload: dict[str, Any], *, record: bool = True) -> dict[str, Any]:
        """Publish a frame to all subscribers without ever performing blocking I/O."""
        dropped: list[tuple[_Subscriber, str]] = []
        with self._lock:
            self._seq += 1
            seq = self._seq
            self._total_published += 1
            frame = {"t": frame_type, "seq": seq, **payload}
            fbytes = _estimate_frame_bytes(frame)
            if record:
                self._ring.append((seq, frame, fbytes))
            active_subs: list[_Subscriber] = []
            for sid, sub in list(self._subscribers.items()):
                ok, reason = sub.try_enqueue(frame, fbytes)
                if not ok:
                    self._subscribers.pop(sid, None)
                    self._total_dropped += 1
                    dropped.append((sub, reason))
                else:
                    active_subs.append(sub)

        for sub, reason in dropped:
            sub.close(reason, notify_drop=True)

        # Allow fast in-memory subscribers (not currently inside a slow send_fn) to settle
        # without ever blocking on slow/stalled consumers.
        if active_subs and len(active_subs) <= 8:
            for sub in active_subs:
                sub.maybe_yield_fast(0.0005)
        return frame

    def publish_roster(self, roster: dict[str, Any], *, force: bool = False) -> bool:
        """Broadcast `roster_update` only when roster content actually changed (or forced)."""
        if not isinstance(roster, dict):
            return False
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

    def publish_projection(self, session_key: str, projection: dict[str, Any]) -> dict[str, Any]:
        return self.publish(
            "projection_update",
            {"session_key": session_key, "projection": projection},
        )

    def publish_queue(
        self,
        session_key: str,
        node_ip: str,
        name: str,
        items: list[dict[str, Any]],
    ) -> dict[str, Any]:
        return self.publish(
            "queue_update",
            {
                "session_key": session_key,
                "node_ip": node_ip,
                "name": name,
                "items": items,
            },
        )

    def publish_command_receipt(self, receipt: dict[str, Any]) -> dict[str, Any]:
        return self.publish("command_receipt", {"receipt": receipt})

    def publish_capabilities(self, manifest: dict[str, Any]) -> dict[str, Any]:
        return self.publish("capabilities", {"manifest": manifest})

    def replay_since(self, after_seq: int, *, limit: int = 100) -> list[dict[str, Any]]:
        """Return recorded frames strictly after *after_seq* for reconnect catch-up."""
        aseq = max(0, int(after_seq))
        lim = max(1, min(400, int(limit)))
        with self._lock:
            out = [frame for seq, frame, _fb in self._ring if seq > aseq]
        return out[:lim]

    def drain(self, timeout: float = 1.0) -> bool:
        """Wait up to *timeout* seconds for all currently active subscribers to drain."""
        with self._lock:
            subs = list(self._subscribers.values())
        deadline = time.monotonic() + max(0.0, float(timeout))
        all_ok = True
        for sub in subs:
            rem = max(0.0, deadline - time.monotonic())
            if not sub.wait_idle(rem):
                all_ok = False
        return all_ok

    def stats(self) -> dict[str, Any]:
        with self._lock:
            return {
                "subscribers": len(self._subscribers),
                "total_published": self._total_published,
                "total_dropped": self._total_dropped,
                "seq": self._seq,
            }
