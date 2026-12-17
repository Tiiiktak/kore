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
import importlib.util
import json
import os
import queue
import secrets
import stat
import threading
import time
from typing import Any, Callable

_DEFAULT_MAX_QUEUE_SIZE = 512
_DEFAULT_MAX_QUEUE_BYTES = 8 * 1024 * 1024  # 8 MiB (REX-13 slow-consumer disconnect budget)
SLOW_CONSUMER_CLOSE_CODE = 4008
SLOW_CONSUMER_CLOSE_REASON = "slow consumer > 8 MiB"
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
        self._thread_started = False
        self._thread = threading.Thread(
            target=self._writer_loop,
            name=f"kore-broker-{sub_id[-6:]}",
            daemon=True,
        )

    def start(self) -> None:
        with self._mu:
            if self._thread_started or self._closed:
                return
            self._thread_started = True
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
        if self._in_send or self._closed or not self._thread_started:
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


class _PendingUiPrompt:
    """One active cross-client Human-in-the-Loop UI prompt (first responder wins)."""

    def __init__(
        self,
        prompt_id: str,
        spec: dict[str, Any],
        timeout_s: float,
    ) -> None:
        self.prompt_id = prompt_id
        self.spec = spec
        self.timeout_s = max(1.0, float(timeout_s))
        self.created_at = time.time()
        self.resolved_at = 0.0
        self.event = threading.Event()
        self.resolved = False
        self.winner_client_id = ""
        self.value: Any = None
        self.cancelled = False
        self.error = ""


class UiPromptCoordinator:
    """First-winner cross-client `ui_prompt` coordinator backed by a ProjectionBroker."""

    def __init__(
        self,
        broker: "ProjectionBroker",
        *,
        max_prompts: int = 512,
        resolved_ttl_s: float = 60.0,
    ) -> None:
        self._broker = broker
        self._lock = threading.Lock()
        self._prompts: dict[str, _PendingUiPrompt] = {}
        self._max_prompts = max(16, int(max_prompts))
        self._resolved_ttl_s = max(5.0, float(resolved_ttl_s))

    def _prune_locked(self, now: float) -> list[str]:
        evicted_unresolved: list[str] = []
        for pid, entry in list(self._prompts.items()):
            if entry.resolved:
                if entry.resolved_at > 0 and (now - entry.resolved_at) > self._resolved_ttl_s:
                    self._prompts.pop(pid, None)
            elif (now - entry.created_at) > (entry.timeout_s + 5.0):
                entry.resolved = True
                entry.resolved_at = now
                entry.cancelled = True
                entry.value = ""
                entry.error = "expired"
                entry.event.set()
                evicted_unresolved.append(pid)
                self._prompts.pop(pid, None)
        if len(self._prompts) > self._max_prompts:
            # Evict oldest resolved prompts first, then oldest overall
            ordered = sorted(
                self._prompts.items(),
                key=lambda kv: (0 if kv[1].resolved else 1, kv[1].created_at),
            )
            excess = len(self._prompts) - self._max_prompts
            for pid, entry in ordered[:excess]:
                if not entry.resolved:
                    entry.resolved = True
                    entry.resolved_at = now
                    entry.cancelled = True
                    entry.value = ""
                    entry.error = "evicted"
                    evicted_unresolved.append(pid)
                entry.event.set()
                self._prompts.pop(pid, None)
        return evicted_unresolved

    def _broadcast_evicted(self, pids: list[str]) -> None:
        for pid in pids:
            self._broker.publish(
                "ui_prompt_resolved",
                {
                    "prompt_id": pid,
                    "winner_client_id": "",
                    "cancelled": True,
                },
            )

    def create(
        self,
        *,
        mode: str = "input",
        title: str = "",
        placeholder: str = "",
        options: list[dict[str, Any]] | None = None,
        default_value: str = "",
        timeout_s: float = 120.0,
        session_key: str = "",
        prompt_id: str = "",
    ) -> dict[str, Any]:
        clean_mode = str(mode or "input").strip().lower()
        if clean_mode not in ("input", "pick", "confirm"):
            raise ValueError(f"unsupported ui_prompt mode: {mode!r}")
        pid = (str(prompt_id or "").strip() or f"prm_{secrets.token_hex(6)}")
        clean_opts: list[dict[str, Any]] = []
        if isinstance(options, list):
            for opt in options[:100]:
                if isinstance(opt, dict):
                    val = str(opt.get("value") if opt.get("value") is not None else opt.get("label") or "")
                    lbl = str(opt.get("label") if opt.get("label") is not None else val)
                    item: dict[str, Any] = {"value": val, "label": lbl}
                    if opt.get("desc"):
                        item["desc"] = str(opt["desc"])
                    clean_opts.append(item)
                elif isinstance(opt, str):
                    clean_opts.append({"value": opt, "label": opt})
        t_s = max(1.0, min(600.0, float(timeout_s or 120.0)))
        spec: dict[str, Any] = {
            "prompt_id": pid,
            "mode": clean_mode,
            "title": str(title or "Input required")[:240],
            "placeholder": str(placeholder or "")[:240],
            "options": clean_opts,
            "default_value": str(default_value or ""),
            "timeout_s": t_s,
            "session_key": str(session_key or ""),
        }
        entry = _PendingUiPrompt(pid, spec, t_s)
        evicted: list[str] = []
        now = time.time()
        with self._lock:
            evicted.extend(self._prune_locked(now))
            existing = self._prompts.get(pid)
            if existing is not None and not existing.resolved:
                raise ValueError(f"duplicate active prompt_id: {pid!r}")
            self._prompts[pid] = entry
            evicted.extend(self._prune_locked(now))
        if evicted:
            self._broadcast_evicted(evicted)
        frame = self._broker.publish("ui_prompt", spec)
        return {**spec, "seq": frame["seq"]}

    def resolve(
        self,
        prompt_id: str,
        *,
        client_id: str = "",
        value: Any = None,
        cancelled: bool = False,
    ) -> tuple[bool, dict[str, Any]]:
        """Atomically record the first responder. Later replies are rejected (won=False)."""
        pid = str(prompt_id or "").strip()
        now = time.time()
        evicted: list[str] = []
        with self._lock:
            evicted = self._prune_locked(now)
            entry = self._prompts.get(pid)
            if entry is None:
                res_err: tuple[bool, dict[str, Any]] | None = (
                    False,
                    {"ok": False, "error": "unknown or expired prompt_id", "prompt_id": pid},
                )
            elif entry.resolved:
                res_err = (
                    False,
                    {
                        "ok": False,
                        "already_resolved": True,
                        "prompt_id": pid,
                        "winner_client_id": entry.winner_client_id,
                    },
                )
            else:
                res_err = None
                entry.resolved = True
                entry.resolved_at = now
                entry.winner_client_id = str(client_id or "")
                entry.value = "" if cancelled else ("" if value is None else value)
                entry.cancelled = bool(cancelled)
                entry.error = ""
                entry.event.set()
        if evicted:
            self._broadcast_evicted(evicted)
        if res_err is not None:
            return res_err

        frame = self._broker.publish(
            "ui_prompt_resolved",
            {
                "prompt_id": pid,
                "winner_client_id": entry.winner_client_id,
                "cancelled": entry.cancelled,
            },
        )
        return True, {
            "ok": True,
            "prompt_id": pid,
            "winner_client_id": entry.winner_client_id,
            "value": entry.value,
            "cancelled": entry.cancelled,
            "seq": frame["seq"],
        }

    def wait(self, prompt_id: str, *, timeout_s: float | None = None) -> dict[str, Any]:
        pid = str(prompt_id or "").strip()
        with self._lock:
            entry = self._prompts.get(pid)
        if entry is None:
            return {"ok": False, "error": "unknown prompt_id", "prompt_id": pid, "cancelled": True}
        wait_s = entry.timeout_s if timeout_s is None else max(0.05, float(timeout_s))
        signaled = entry.event.wait(wait_s)
        timed_out_here = False
        with self._lock:
            if not signaled and not entry.resolved:
                entry.resolved = True
                entry.resolved_at = time.time()
                entry.cancelled = True
                entry.value = ""
                entry.error = "ui_prompt timed out"
                entry.event.set()
                timed_out_here = True
            err = entry.error
            val = entry.value
            canc = entry.cancelled
            winner = entry.winner_client_id
        if timed_out_here:
            # Timed out: broadcast dismiss so all clients close the modal cleanly.
            self._broker.publish(
                "ui_prompt_resolved",
                {
                    "prompt_id": pid,
                    "winner_client_id": "",
                    "cancelled": True,
                },
            )
            return {
                "ok": False,
                "timed_out": True,
                "prompt_id": pid,
                "value": "",
                "cancelled": True,
                "winner_client_id": "",
                "error": "ui_prompt timed out",
            }
        if err:
            return {
                "ok": False,
                "prompt_id": pid,
                "value": "",
                "cancelled": True,
                "winner_client_id": "",
                "error": err,
            }
        return {
            "ok": True,
            "prompt_id": pid,
            "value": val,
            "cancelled": canc,
            "winner_client_id": winner,
        }

    def pending(self) -> list[dict[str, Any]]:
        with self._lock:
            evicted = self._prune_locked(time.time())
            items = [dict(e.spec) for e in self._prompts.values() if not e.resolved]
        if evicted:
            self._broadcast_evicted(evicted)
        return items


class _PendingClientAction:
    """One in-flight targeted `client_action` RPC waiting for `client_action_reply`."""

    def __init__(
        self,
        call_id: str,
        spec: dict[str, Any],
        timeout_s: float,
    ) -> None:
        self.call_id = call_id
        self.spec = spec
        self.target_client_id = str(spec.get("target_client_id") or "")
        self.timeout_s = max(0.05, float(timeout_s))
        self.created_at = time.time()
        self.resolved_at = 0.0
        self.event = threading.Event()
        self.resolved = False
        self.ok = False
        self.result: Any = None
        self.error = ""
        self.responder_client_id = ""


class ClientActionCoordinator:
    """Thread-safe request-reply coordinator for targeted WS `client_action` RPCs."""

    def __init__(
        self,
        broker: "ProjectionBroker",
        *,
        max_calls: int = 512,
        resolved_ttl_s: float = 30.0,
    ) -> None:
        self._broker = broker
        self._lock = threading.Lock()
        self._calls: dict[str, _PendingClientAction] = {}
        self._max_calls = max(16, int(max_calls))
        self._resolved_ttl_s = max(5.0, float(resolved_ttl_s))

    def _prune_locked(self, now: float) -> None:
        for cid, entry in list(self._calls.items()):
            if entry.resolved:
                if entry.resolved_at > 0 and (now - entry.resolved_at) > self._resolved_ttl_s:
                    self._calls.pop(cid, None)
            elif (now - entry.created_at) > (entry.timeout_s + 5.0):
                entry.resolved = True
                entry.resolved_at = now
                entry.ok = False
                entry.error = "client_action expired"
                entry.event.set()
                self._calls.pop(cid, None)
        if len(self._calls) > self._max_calls:
            ordered = sorted(
                self._calls.items(),
                key=lambda kv: (0 if kv[1].resolved else 1, kv[1].created_at),
            )
            excess = len(self._calls) - self._max_calls
            for cid, entry in ordered[:excess]:
                if not entry.resolved:
                    entry.resolved = True
                    entry.resolved_at = now
                    entry.ok = False
                    entry.error = "client_action evicted"
                entry.event.set()
                self._calls.pop(cid, None)

    def create(
        self,
        target_client_id: str,
        action: str,
        args: dict[str, Any] | None = None,
        *,
        session_key: str = "",
        block_id: str = "",
        timeout_s: float = 15.0,
        call_id: str = "",
    ) -> dict[str, Any]:
        clean_action = str(action or "").strip()
        if not clean_action:
            raise ValueError("client_action requires a non-empty action")
        cid = str(call_id or "").strip() or f"act_{secrets.token_hex(8)}"
        t_s = max(0.05, min(300.0, float(timeout_s or 15.0)))
        clean_args = dict(args) if isinstance(args, dict) else {}
        spec: dict[str, Any] = {
            "call_id": cid,
            "target_client_id": str(target_client_id or "").strip(),
            "action": clean_action,
            "args": clean_args,
        }
        if session_key:
            spec["session_key"] = str(session_key)
        if block_id:
            spec["block_id"] = str(block_id)
        entry = _PendingClientAction(cid, spec, t_s)
        now = time.time()
        with self._lock:
            self._prune_locked(now)
            existing = self._calls.get(cid)
            if existing is not None and not existing.resolved:
                raise ValueError(f"duplicate active call_id: {cid!r}")
            self._calls[cid] = entry
            self._prune_locked(now)
        # Never record imperative client actions in the reconnect replay ring.
        frame = self._broker.publish("client_action", spec, record=False)
        return {**spec, "seq": frame["seq"]}

    def resolve(
        self,
        call_id: str,
        *,
        ok: bool,
        result: Any = None,
        error: str = "",
        client_id: str = "",
    ) -> tuple[bool, dict[str, Any]]:
        cid = str(call_id or "").strip()
        now = time.time()
        with self._lock:
            self._prune_locked(now)
            entry = self._calls.get(cid)
            if entry is None:
                return False, {"ok": False, "error": "unknown or expired call_id", "call_id": cid}
            if entry.resolved:
                return False, {
                    "ok": False,
                    "already_resolved": True,
                    "call_id": cid,
                    "performed_by": entry.responder_client_id,
                }
            if entry.target_client_id and client_id and client_id != entry.target_client_id:
                return False, {
                    "ok": False,
                    "error": "reply from non-target client_id",
                    "call_id": cid,
                }
            entry.resolved = True
            entry.resolved_at = now
            entry.ok = bool(ok)
            entry.result = result
            entry.error = str(error or "")
            entry.responder_client_id = str(client_id or entry.target_client_id or "")
            entry.event.set()
        return True, {
            "ok": entry.ok,
            "call_id": cid,
            "result": entry.result,
            "error": entry.error,
            "performed_by": entry.responder_client_id,
        }

    def wait(self, call_id: str, *, timeout_s: float | None = None) -> dict[str, Any]:
        cid = str(call_id or "").strip()
        with self._lock:
            entry = self._calls.get(cid)
        if entry is None:
            return {"ok": False, "error": "unknown call_id", "call_id": cid}
        wait_s = entry.timeout_s if timeout_s is None else max(0.05, float(timeout_s))
        signaled = entry.event.wait(wait_s)
        timed_out_here = False
        with self._lock:
            if not signaled and not entry.resolved:
                entry.resolved = True
                entry.resolved_at = time.time()
                entry.ok = False
                entry.error = f"client_action {entry.spec.get('action')!r} timed out after {wait_s:.2f}s"
                entry.event.set()
                timed_out_here = True
            ok = entry.ok
            res = entry.result
            err = entry.error
            responder = entry.responder_client_id or entry.target_client_id
        if timed_out_here:
            return {
                "ok": False,
                "timed_out": True,
                "call_id": cid,
                "performed_by": entry.target_client_id,
                "error": err,
            }
        out: dict[str, Any] = {
            "ok": ok,
            "call_id": cid,
            "performed_by": responder,
            "result": res,
        }
        if err:
            out["error"] = err
        return out

    def perform(
        self,
        target_client_id: str,
        action: str,
        args: dict[str, Any] | None = None,
        *,
        session_key: str = "",
        block_id: str = "",
        timeout_s: float = 15.0,
        call_id: str = "",
    ) -> dict[str, Any]:
        created = self.create(
            target_client_id,
            action,
            args,
            session_key=session_key,
            block_id=block_id,
            timeout_s=timeout_s,
            call_id=call_id,
        )
        return self.wait(created["call_id"], timeout_s=timeout_s)

    def pending(self) -> list[dict[str, Any]]:
        with self._lock:
            self._prune_locked(time.time())
            return [dict(e.spec) for e in self._calls.values() if not e.resolved]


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
        self.prompts = UiPromptCoordinator(self)
        self.client_actions = ClientActionCoordinator(self)
        self._hooks: list[Callable[[dict[str, Any]], Any]] = []
        self._hook_q: queue.Queue[dict[str, Any]] = queue.Queue(maxsize=512)
        self._hook_worker_started = False
        self._loaded_hook_files: list[str] = []

    def _ensure_hook_worker_locked(self) -> None:
        if self._hook_worker_started:
            return
        self._hook_worker_started = True

        def _worker() -> None:
            while True:
                frame = self._hook_q.get()
                with self._lock:
                    hooks = list(self._hooks)
                for fn in hooks:
                    try:
                        fn(frame)
                    except Exception:  # noqa: BLE001 - user hook must never crash broker
                        pass

        threading.Thread(target=_worker, name="kore-broker-hooks", daemon=True).start()

    def register_event_hook(self, fn: Callable[[dict[str, Any]], Any]) -> None:
        """Register a non-blocking async event hook invoked on every published broker frame."""
        if not callable(fn):
            raise TypeError("event hook must be callable")
        with self._lock:
            if fn not in self._hooks:
                self._hooks.append(fn)
            self._ensure_hook_worker_locked()

    def unregister_event_hook(self, fn: Callable[[dict[str, Any]], Any]) -> None:
        with self._lock:
            if fn in self._hooks:
                self._hooks.remove(fn)

    def load_user_hooks(self, hook_path: str | None = None, *, force: bool = False) -> list[str]:
        """REX-19 opt-in user event hook loader (`init.py`).

        Disabled unless `force=True` or `KORE_ENABLE_EVENT_HOOKS=1`. Refuses symlinks
        and group/world-writable hook files (fail-closed security).
        """
        enabled = force or (
            os.environ.get("KORE_ENABLE_EVENT_HOOKS", "").strip().lower() in ("1", "true", "yes")
        )
        if not enabled:
            return []
        cand = (hook_path or os.environ.get("KORE_EVENT_HOOK_FILE") or "").strip()
        if not cand:
            state_home = os.path.abspath(os.path.expanduser(os.environ.get("KORE_STATE_HOME") or "~/.kore"))
            cand = os.path.join(state_home, "hooks", "init.py")
        else:
            cand = os.path.abspath(os.path.expanduser(cand))
        try:
            parent_dir = os.path.dirname(cand)
            pst = os.lstat(parent_dir)
            if stat.S_ISLNK(pst.st_mode) or not stat.S_ISDIR(pst.st_mode) or (pst.st_mode & 0o022):
                return []
            st = os.lstat(cand)
        except OSError:
            return []
        if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
            return []
        if st.st_mode & 0o022:
            return []
        mod_name = f"kore_user_hook_{hashlib.sha256(cand.encode('utf-8')).hexdigest()[:12]}"
        spec = importlib.util.spec_from_file_location(mod_name, cand)
        if spec is None or spec.loader is None:
            return []
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        loaded: list[str] = []
        reg_fn = getattr(mod, "register", None)
        if callable(reg_fn):
            reg_fn(self)
            loaded.append(cand)
        on_ev = getattr(mod, "on_event", None)
        if callable(on_ev):
            self.register_event_hook(on_ev)
            if cand not in loaded:
                loaded.append(cand)
        if loaded:
            with self._lock:
                for p in loaded:
                    if p not in self._loaded_hook_files:
                        self._loaded_hook_files.append(p)
        return loaded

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

    def subscribe_with_snapshot(
        self,
        callback: Callable[[dict[str, Any]], Any],
        snapshot_fn: Callable[[int], Any] | Callable[[], Any],
        *,
        replay_after_seq: int = 0,
        max_queue_size: int | None = None,
        max_queue_bytes: int | None = None,
        on_drop: Callable[[str], None] | None = None,
        defer_start: bool = False,
    ) -> tuple[str, int, Any]:
        """REX-13 atomic subscribe-before-snapshot for 1-RTT `session.bootstrap`.

        Registers the subscriber under the broker lock BEFORE capturing the snapshot so
        every event published concurrently during snapshot construction is guaranteed to be
        queued with `seq > snapshot_seq` (zero missed or race-dropped events).

        When `defer_start=True`, the subscriber's writer thread stays paused until the caller
        invokes `start_subscriber(sub_id)` (allowing `session.bootstrap_ok` to hit the wire
        strictly before any queued live events).
        """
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
            snapshot_seq = self._seq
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
            return sub_id, snapshot_seq, None

        try:
            try:
                snapshot = snapshot_fn(snapshot_seq)  # type: ignore[call-arg]
            except TypeError:
                snapshot = snapshot_fn()  # type: ignore[call-arg]
        except Exception:
            self.unsubscribe(sub_id)
            raise

        if not defer_start:
            sub.start()
        return sub_id, snapshot_seq, snapshot

    def start_subscriber(self, sub_id: str) -> bool:
        """Start a subscriber previously registered with `defer_start=True`."""
        with self._lock:
            sub = self._subscribers.get(sub_id)
        if sub is None:
            return False
        sub.start()
        return True

    def unsubscribe(self, sub_id: str) -> None:
        with self._lock:
            sub = self._subscribers.pop(sub_id, None)
        if sub is not None:
            sub.close("unsubscribed", notify_drop=False)

    def _publish_locked(
        self,
        frame_type: str,
        payload: dict[str, Any],
        *,
        record: bool = True,
    ) -> tuple[dict[str, Any], list[tuple[_Subscriber, str]], list[_Subscriber]]:
        dropped: list[tuple[_Subscriber, str]] = []
        self._seq += 1
        seq = self._seq
        self._total_published += 1
        frame = {**payload, "t": frame_type, "seq": seq}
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
        return frame, dropped, active_subs

    def _finish_publish(
        self,
        frame: dict[str, Any],
        dropped: list[tuple[_Subscriber, str]],
        active_subs: list[_Subscriber],
    ) -> dict[str, Any]:
        for sub, reason in dropped:
            sub.close(reason, notify_drop=True)

        if self._hooks:
            try:
                self._hook_q.put_nowait(dict(frame))
            except queue.Full:
                pass

        # Allow fast in-memory subscribers (not currently inside a slow send_fn) to settle
        # without ever blocking on slow/stalled consumers.
        if active_subs and len(active_subs) <= 8:
            for sub in active_subs:
                sub.maybe_yield_fast(0.0005)
        return frame

    def publish(self, frame_type: str, payload: dict[str, Any], *, record: bool = True) -> dict[str, Any]:
        """Publish a frame to all subscribers without ever performing blocking I/O."""
        with self._lock:
            frame, dropped, active_subs = self._publish_locked(frame_type, payload, record=record)
        return self._finish_publish(frame, dropped, active_subs)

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
        pub_tuple: tuple[dict[str, Any], list[tuple[_Subscriber, str]], list[_Subscriber]] | None = None
        with self._lock:
            changed = force or digest != self._last_roster_digest
            self._last_roster = dict(roster)
            self._last_roster_digest = digest
            if changed:
                # Publish atomically under self._lock so concurrent callers cannot emit stale rosters out of order
                pub_tuple = self._publish_locked("roster_update", {"roster": dict(roster)}, record=False)
        if pub_tuple is None:
            return False
        self._finish_publish(*pub_tuple)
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

    def publish_activity(self, session_key: str, records: list[dict[str, Any]]) -> dict[str, Any]:
        return self.publish(
            "activity_update",
            {"session_key": session_key, "records": list(records)},
        )

    def publish_layout_sync(
        self,
        profile: str,
        revision: int,
        payload: dict[str, Any],
        *,
        origin_client_id: str = "",
    ) -> dict[str, Any]:
        return self.publish(
            "layout_sync",
            {
                "profile": str(profile or "default"),
                "revision": int(revision),
                "origin_client_id": str(origin_client_id or ""),
                "payload": dict(payload) if isinstance(payload, dict) else {},
            },
        )

    def publish_own_block(
        self,
        session_key: str,
        owner_client_id: str,
        queue_ids: list[str],
        cols: int,
        rows: int,
    ) -> dict[str, Any]:
        return self.publish(
            "own_block_update",
            {
                "session_key": session_key,
                "owner_client_id": owner_client_id,
                "queue": list(queue_ids),
                "cols": int(cols),
                "rows": int(rows),
            },
        )

    def publish_undo_close(self, entries: list[dict[str, Any]]) -> dict[str, Any]:
        return self.publish("undo_close_update", {"entries": list(entries)})

    def publish_open_url(
        self,
        url: str,
        *,
        tunnel_id: str = "",
        local_port: int = 0,
        node_ip: str = "",
        session_key: str = "",
    ) -> dict[str, Any]:
        return self.publish(
            "open_url",
            {
                "url": str(url),
                "tunnel_id": str(tunnel_id or ""),
                "local_port": int(local_port or 0),
                "node_ip": str(node_ip or ""),
                "session_key": str(session_key or ""),
            },
        )

    def publish_client_action(
        self,
        target_client_id: str,
        action: str,
        args: dict[str, Any] | None = None,
        session_key: str = "",
        block_id: str = "",
        *,
        timeout_s: float = 15.0,
        call_id: str = "",
    ) -> dict[str, Any]:
        return self.client_actions.create(
            target_client_id,
            action,
            args,
            session_key=session_key,
            block_id=block_id,
            timeout_s=timeout_s,
            call_id=call_id,
        )

    def submit_client_action_reply(
        self,
        call_id: str,
        ok: bool,
        result: Any = None,
        error: str = "",
        *,
        client_id: str = "",
    ) -> bool:
        won, _ = self.client_actions.resolve(
            call_id,
            ok=ok,
            result=result,
            error=error,
            client_id=client_id,
        )
        return won

    def wait_client_action(
        self,
        call_id: str,
        *,
        timeout_s: float | None = None,
    ) -> dict[str, Any]:
        return self.client_actions.wait(call_id, timeout_s=timeout_s)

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
