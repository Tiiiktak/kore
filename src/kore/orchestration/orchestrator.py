"""Server-owned CommandBus & per-session Outbox EffectWorker.

Architecture invariants:
  1. Commands for the same `session_key` are serialized on a per-session lane lock.
     Idle lane locks are pruned periodically so unbounded session names cannot leak memory.
  2. Every command carries an idempotent `command_id` committed alongside its outbox effect
     in a single SQLite transaction (`EventStore.record_command_and_effect`).
  3. External I/O (tmux / structured runtime sends, cancels, permissions, mode/model changes,
     compaction, steering, handoffs, and session lifecycle actions) executes OUTSIDE the
     database transaction, with receipts and queue/projection/roster updates broadcast
     immediately through the non-blocking `ProjectionBroker`.
"""
from __future__ import annotations

import contextlib
import threading
import time
from typing import Any, Callable, Dict, Iterator, Optional

from kore.chat.event_store import EventStore, make_session_key
from kore.contracts.schema import COMMAND_TYPES, validate_command_payload
from .broker import ProjectionBroker

EffectExecutor = Callable[[str, str, str, Dict[str, Any], str], Dict[str, Any]]
RosterRefresher = Callable[[], Optional[Dict[str, Any]]]

_STATE_COMMANDS = frozenset({
    "queue.enqueue",
    "queue.update",
    "queue.delete",
    "queue.move",
    "queue.clear",
})

_SIDE_EFFECT_COMMANDS = frozenset({
    "chat.send",
    "chat.cancel",
    "chat.permission",
    "chat.handoff",
    "chat.set_mode",
    "chat.set_model",
    "chat.compact",
    "chat.steer",
    "queue.steer_now",
    "session.start",
    "session.stop",
    "session.adopt",
    "session.promote",
})

_LIFECYCLE_COMMANDS = frozenset({
    "session.start",
    "session.stop",
    "session.adopt",
    "session.promote",
    "chat.handoff",
})

assert _STATE_COMMANDS | _SIDE_EFFECT_COMMANDS == frozenset(COMMAND_TYPES), (
    "Orchestrator command tables drifted from contracts.schema.COMMAND_TYPES"
)

_DEFAULT_LANE_TTL_S = 600.0
_PRUNE_INTERVAL_S = 60.0


class Orchestrator:
    """Serializes session commands, executes outbox effects, and publishes live projections."""

    def __init__(
        self,
        store: EventStore,
        broker: ProjectionBroker,
        executor: EffectExecutor,
        *,
        roster_refresher: RosterRefresher | None = None,
        lane_ttl_s: float = _DEFAULT_LANE_TTL_S,
    ) -> None:
        self.store = store
        self.broker = broker
        self._executor = executor
        self._roster_refresher = roster_refresher
        self._lane_ttl_s = max(1.0, float(lane_ttl_s))
        self._lanes_lock = threading.Lock()
        self._lanes: dict[str, threading.RLock] = {}
        self._lane_active: dict[str, int] = {}
        self._lane_last_used: dict[str, float] = {}
        self._last_prune_at: float = time.monotonic()

    @contextlib.contextmanager
    def _acquire_lane(self, session_key: str) -> Iterator[None]:
        now = time.monotonic()
        with self._lanes_lock:
            lk = self._lanes.get(session_key)
            if lk is None:
                lk = threading.RLock()
                self._lanes[session_key] = lk
            self._lane_active[session_key] = self._lane_active.get(session_key, 0) + 1
            self._lane_last_used[session_key] = now
        try:
            with lk:
                yield
        finally:
            should_prune = False
            now_end = time.monotonic()
            with self._lanes_lock:
                rem = max(0, self._lane_active.get(session_key, 1) - 1)
                self._lane_active[session_key] = rem
                self._lane_last_used[session_key] = now_end
                if (now_end - self._last_prune_at) >= _PRUNE_INTERVAL_S or len(self._lanes) > 128:
                    should_prune = True
            if should_prune:
                self.prune_idle_lanes()

    def prune_idle_lanes(self, *, max_idle_s: float | None = None) -> int:
        """Evict lane locks that have no active/waiting callers and exceeded idle TTL."""
        ttl = self._lane_ttl_s if max_idle_s is None else max(0.0, float(max_idle_s))
        now = time.monotonic()
        pruned = 0
        with self._lanes_lock:
            self._last_prune_at = now
            stale_keys = [
                skey
                for skey in list(self._lanes.keys())
                if self._lane_active.get(skey, 0) <= 0
                and (now - self._lane_last_used.get(skey, 0.0)) >= ttl
            ]
            for skey in stale_keys:
                self._lanes.pop(skey, None)
                self._lane_active.pop(skey, None)
                self._lane_last_used.pop(skey, None)
                pruned += 1
        return pruned

    def _publish_queue(self, node_ip: str, name: str) -> list[dict[str, Any]]:
        items = self.store.list_queue(node_ip, name)
        skey = make_session_key(node_ip, name)
        self.broker.publish_queue(skey, node_ip, name, items)
        return items

    def publish_projection(self, node_ip: str, name: str) -> dict[str, Any] | None:
        proj = self.store.get_projection(node_ip, name)
        if proj is not None:
            self.broker.publish_projection(proj["session_key"], proj)
        return proj

    def _broadcast_lifecycle_roster(self, res: dict[str, Any]) -> None:
        roster = res.get("roster")
        if isinstance(roster, dict):
            self.broker.publish_roster(roster, force=True)
            return
        if self._roster_refresher is None:
            return
        try:
            refreshed = self._roster_refresher()
            if isinstance(refreshed, dict) and refreshed.get("ok") is not False:
                self.broker.publish_roster(refreshed, force=True)
        except Exception:  # noqa: BLE001 - roster refresh must never break command completion
            pass

    def dispatch(
        self,
        command_type: str,
        node_ip: str,
        name: str,
        payload: dict[str, Any],
        *,
        command_id: str = "",
        who: str = "unknown",
        sync: bool = True,
    ) -> dict[str, Any]:
        """Validate, commit receipt+outbox, execute (sync or async lane), and publish updates."""
        clean_payload = validate_command_payload(command_type, payload)
        skey = make_session_key(node_ip, name)
        is_side_effect = command_type in _SIDE_EFFECT_COMMANDS

        with self._acquire_lane(skey):
            receipt, effect, hit = self.store.record_command_and_effect(
                command_id=command_id,
                command_type=command_type,
                node_ip=node_ip,
                name=name,
                payload=clean_payload,
                effect_type=command_type if is_side_effect else "",
            )
            if hit:
                return {"ok": receipt["status"] != "failed", "receipt": receipt, **receipt.get("result", {})}

            # Pure state-machine commands (durable SQLite queue mutations) settle immediately
            if not is_side_effect:
                try:
                    res = self._apply_state_command(command_type, node_ip, name, clean_payload)
                    ok = bool(res.get("ok", True))
                    final = self.store.complete_command(
                        receipt["command_id"],
                        status="completed" if ok else "failed",
                        result=res,
                        error=str(res.get("error") or ""),
                    )
                    if final:
                        self.broker.publish_command_receipt(final)
                    return {**res, "receipt": final or receipt}
                except Exception as exc:  # noqa: BLE001
                    final = self.store.complete_command(
                        receipt["command_id"],
                        status="failed",
                        error=str(exc),
                    )
                    if final:
                        self.broker.publish_command_receipt(final)
                    raise

            assert effect is not None
            if not sync:
                threading.Thread(
                    target=self._run_effect_on_lane,
                    args=(
                        skey,
                        receipt["command_id"],
                        effect["effect_id"],
                        command_type,
                        node_ip,
                        name,
                        clean_payload,
                        who,
                    ),
                    name=f"kore-eff-{receipt['command_id'][-6:]}",
                    daemon=True,
                ).start()
                self.broker.publish_command_receipt(receipt)
                return {"ok": True, "accepted": True, "receipt": receipt}

        # Execute external side effect on the session's serialized lane (outside DB transaction)
        return self._run_effect_on_lane(
            skey, receipt["command_id"], effect["effect_id"], command_type, node_ip, name, clean_payload, who
        )

    def _apply_state_command(
        self,
        command_type: str,
        node_ip: str,
        name: str,
        payload: dict[str, Any],
    ) -> dict[str, Any]:
        if command_type == "queue.enqueue":
            item = self.store.enqueue(
                node_ip,
                name,
                payload["text"],
                pane=payload.get("pane", ""),
                mode=payload.get("mode", "queue"),
            )
            items = self._publish_queue(node_ip, name)
            return {"ok": True, "item": item, "items": items}

        if command_type == "queue.update":
            item = self.store.update_queued(
                payload["item_id"],
                text=payload.get("text"),
                mode=payload.get("mode"),
            )
            if item is None:
                return {"ok": False, "error": "queued message not found or already sent", "status_code": 404}
            items = self._publish_queue(node_ip, name)
            return {"ok": True, "item": item, "items": items}

        if command_type == "queue.delete":
            ok = self.store.delete_queued(payload["item_id"])
            items = self._publish_queue(node_ip, name)
            return {"ok": ok, "items": items}

        if command_type == "queue.move":
            self.store.move_queued(node_ip, name, payload["item_id"], payload["direction"])
            items = self._publish_queue(node_ip, name)
            return {"ok": True, "items": items}

        if command_type == "queue.clear":
            removed = self.store.clear_queue(node_ip, name)
            self._publish_queue(node_ip, name)
            return {"ok": True, "removed": removed, "items": []}

        raise ValueError(f"unhandled state command: {command_type!r}")

    def _project_effect_outcome(
        self,
        command_type: str,
        node_ip: str,
        name: str,
        payload: dict[str, Any],
        res: dict[str, Any],
    ) -> None:
        if command_type in ("chat.send", "chat.steer", "queue.steer_now"):
            meta: dict[str, Any] = {}
            for k in ("model", "effort", "runtime_mode", "interaction_mode", "service_tier"):
                if payload.get(k):
                    meta[k] = payload[k]
            self.store.ingest_batch(node_ip, name, [], status="busy", meta=meta or None)
            self.publish_projection(node_ip, name)
            return

        if command_type == "chat.set_mode":
            meta = {}
            for k in ("runtime_mode", "interaction_mode"):
                val = res.get(k) or payload.get(k)
                if val:
                    meta[k] = val
            if meta:
                self.store.ingest_batch(node_ip, name, [], meta=meta)
                self.publish_projection(node_ip, name)
            return

        if command_type == "chat.set_model":
            meta = {}
            for k in ("model", "effort", "service_tier"):
                val = res.get(k) or payload.get(k)
                if val:
                    meta[k] = val
            if meta:
                self.store.ingest_batch(node_ip, name, [], meta=meta)
                self.publish_projection(node_ip, name)
            return

        if command_type == "chat.compact":
            self.store.ingest_batch(node_ip, name, [], status="busy")
            self.publish_projection(node_ip, name)
            return

        if command_type == "chat.cancel":
            st = str(res.get("status") or "")
            if st:
                self.store.ingest_batch(node_ip, name, [], status=st)
                self.publish_projection(node_ip, name)
            return

        if command_type == "chat.permission":
            self.publish_projection(node_ip, name)
            return

    def _run_effect_on_lane(
        self,
        skey: str,
        command_id: str,
        effect_id: str,
        command_type: str,
        node_ip: str,
        name: str,
        payload: dict[str, Any],
        who: str,
    ) -> dict[str, Any]:
        with self._acquire_lane(skey):
            self.store.mark_effect_running(effect_id, command_id)
            claimed_queue_item = None
            try:
                exec_payload = dict(payload)
                if command_type == "queue.steer_now":
                    item_id = str(payload.get("item_id") or "").strip()
                    if item_id:
                        claimed_queue_item = self.store.claim_item(item_id)
                        if claimed_queue_item is None:
                            err_res = {"ok": False, "error": "queued message not found or already sent"}
                            final = self.store.complete_command(
                                command_id,
                                status="failed",
                                result=err_res,
                                error=err_res["error"],
                                effect_id=effect_id,
                            )
                            if final:
                                self.broker.publish_command_receipt(final)
                            return {**err_res, "receipt": final}
                        exec_payload["text"] = claimed_queue_item["text"]
                        if not exec_payload.get("pane") and claimed_queue_item.get("pane"):
                            exec_payload["pane"] = claimed_queue_item["pane"]
                    elif not str(payload.get("text") or "").strip():
                        raise ValueError("message cannot be empty")

                res = self._executor(command_type, node_ip, name, exec_payload, who)
                ok = bool(res.get("ok"))
                err_msg = str(res.get("error") or res.get("refused") or "")
                if claimed_queue_item is not None:
                    self.store.mark_dispatched(claimed_queue_item["id"], ok=ok, error=err_msg)
                if command_type == "queue.steer_now":
                    items = self._publish_queue(node_ip, name)
                    res = {**res, "items": items}
                if ok:
                    self._project_effect_outcome(command_type, node_ip, name, exec_payload, res)
                    if command_type in _LIFECYCLE_COMMANDS:
                        self._broadcast_lifecycle_roster(res)
                final = self.store.complete_command(
                    command_id,
                    status="completed" if ok else "failed",
                    result=res,
                    error="" if ok else err_msg,
                    effect_id=effect_id,
                )
                if final:
                    self.broker.publish_command_receipt(final)
                return {**res, "receipt": final}
            except Exception as exc:  # noqa: BLE001
                if claimed_queue_item is not None:
                    self.store.mark_dispatched(claimed_queue_item["id"], ok=False, error=str(exc))
                    self._publish_queue(node_ip, name)
                final = self.store.complete_command(
                    command_id,
                    status="failed",
                    error=str(exc),
                    effect_id=effect_id,
                )
                if final:
                    self.broker.publish_command_receipt(final)
                raise

    def dispatch_next_queued_if_idle(self, node_ip: str, name: str, *, status: str, has_prompt: bool) -> bool:
        """Called by the background supervisor when a session with queued items is idle."""
        if status.lower() not in ("idle", "done") or has_prompt:
            return False
        items = self.store.list_queue(node_ip, name)
        pending = [i for i in items if i["status"] == "pending"]
        if not pending:
            return False
        first = pending[0]
        res = self.dispatch(
            "queue.steer_now",
            node_ip,
            name,
            {"item_id": first["id"], "pane": first.get("pane") or "", "interrupt": False},
            command_id=f"auto_{first['id']}_{int(time.time())}",
            who="queue:auto",
            sync=True,
        )
        return bool(res.get("ok"))
