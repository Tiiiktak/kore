"""Durable SQLite event log, session projections, and server-side message queue.

Pure Python standard library (`sqlite3` in WAL mode). Provides a single-transaction
sink for normalized ChatEvents + materialized session projections (inspired by T3 Code's
EventSink) plus a persistent per-session follow-up queue so queued/steered messages
survive reloads and dispatch automatically when an agent finishes its current turn.
"""
from __future__ import annotations

import json
import os
import secrets
import sqlite3
import threading
import time
from typing import Any

_DEFAULT_MAX_EVENTS_PER_SESSION = 2000
_MAX_QUEUE_PER_SESSION = 50
_MAX_QUEUE_TEXT_LEN = 256 * 1024  # 256 KiB


def make_session_key(node_ip: str, name: str) -> str:
    return f"{(node_ip or '').strip()}/{(name or '').strip()}"


class EventStore:
    """Thread-safe SQLite store for chat events, session projections, and queued runs."""

    def __init__(
        self,
        db_path: str,
        *,
        max_events_per_session: int = _DEFAULT_MAX_EVENTS_PER_SESSION,
    ) -> None:
        self.db_path = os.path.abspath(db_path)
        self.max_events_per_session = max(100, int(max_events_per_session))
        self._lock = threading.RLock()
        self._conn: sqlite3.Connection | None = None
        self._init_db()

    def _connect(self) -> sqlite3.Connection:
        if self._conn is not None:
            return self._conn
        parent = os.path.dirname(self.db_path)
        if parent:
            os.makedirs(parent, exist_ok=True)
        conn = sqlite3.connect(
            self.db_path,
            timeout=10.0,
            isolation_level=None,  # explicit BEGIN IMMEDIATE transactions
            check_same_thread=False,
        )
        conn.row_factory = sqlite3.Row
        conn.execute("PRAGMA journal_mode=WAL")
        conn.execute("PRAGMA synchronous=NORMAL")
        conn.execute("PRAGMA busy_timeout=5000")
        conn.execute("PRAGMA temp_store=MEMORY")
        self._conn = conn
        return conn

    def _init_db(self) -> None:
        with self._lock:
            conn = self._connect()
            conn.executescript(
                """
                CREATE TABLE IF NOT EXISTS chat_events (
                    seq INTEGER PRIMARY KEY AUTOINCREMENT,
                    session_key TEXT NOT NULL,
                    event_id TEXT NOT NULL,
                    provider TEXT NOT NULL DEFAULT '',
                    provider_session_id TEXT NOT NULL DEFAULT '',
                    event_type TEXT NOT NULL,
                    ts REAL NOT NULL DEFAULT 0,
                    payload_json TEXT NOT NULL,
                    UNIQUE(session_key, event_id)
                );
                CREATE INDEX IF NOT EXISTS idx_chat_events_session_seq
                    ON chat_events(session_key, seq);
                CREATE INDEX IF NOT EXISTS idx_chat_events_session_psid
                    ON chat_events(session_key, provider_session_id, seq);

                CREATE TABLE IF NOT EXISTS session_projections (
                    session_key TEXT PRIMARY KEY,
                    node_ip TEXT NOT NULL,
                    name TEXT NOT NULL,
                    provider TEXT NOT NULL DEFAULT '',
                    runtime TEXT NOT NULL DEFAULT '',
                    provider_session_id TEXT NOT NULL DEFAULT '',
                    status TEXT NOT NULL DEFAULT 'idle',
                    status_since REAL NOT NULL DEFAULT 0,
                    cwd TEXT NOT NULL DEFAULT '',
                    title TEXT NOT NULL DEFAULT '',
                    last_seq INTEGER NOT NULL DEFAULT 0,
                    event_count INTEGER NOT NULL DEFAULT 0,
                    updated_at REAL NOT NULL DEFAULT 0,
                    meta_json TEXT NOT NULL DEFAULT '{}'
                );

                CREATE TABLE IF NOT EXISTS queued_messages (
                    id TEXT PRIMARY KEY,
                    session_key TEXT NOT NULL,
                    node_ip TEXT NOT NULL,
                    name TEXT NOT NULL,
                    pane TEXT NOT NULL DEFAULT '',
                    text TEXT NOT NULL,
                    mode TEXT NOT NULL DEFAULT 'queue',
                    position INTEGER NOT NULL,
                    status TEXT NOT NULL DEFAULT 'pending',
                    error TEXT NOT NULL DEFAULT '',
                    created_at REAL NOT NULL,
                    updated_at REAL NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_queued_session_status_pos
                    ON queued_messages(session_key, status, position);

                CREATE TABLE IF NOT EXISTS command_receipts (
                    command_id TEXT PRIMARY KEY,
                    command_type TEXT NOT NULL,
                    session_key TEXT NOT NULL,
                    node_ip TEXT NOT NULL,
                    name TEXT NOT NULL,
                    status TEXT NOT NULL DEFAULT 'accepted',
                    payload_json TEXT NOT NULL DEFAULT '{}',
                    result_json TEXT NOT NULL DEFAULT '{}',
                    error TEXT NOT NULL DEFAULT '',
                    created_at REAL NOT NULL,
                    updated_at REAL NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_cmd_session_created
                    ON command_receipts(session_key, created_at DESC);

                CREATE TABLE IF NOT EXISTS outbox_effects (
                    effect_id TEXT PRIMARY KEY,
                    command_id TEXT NOT NULL,
                    session_key TEXT NOT NULL,
                    effect_type TEXT NOT NULL,
                    payload_json TEXT NOT NULL DEFAULT '{}',
                    status TEXT NOT NULL DEFAULT 'pending',
                    attempts INTEGER NOT NULL DEFAULT 0,
                    last_error TEXT NOT NULL DEFAULT '',
                    created_at REAL NOT NULL,
                    updated_at REAL NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_outbox_status_created
                    ON outbox_effects(status, created_at ASC);
                """
            )
            # Recover any items left in 'dispatching' from an abrupt server crash
            now = time.time()
            conn.execute(
                "UPDATE queued_messages SET status='pending', updated_at=? WHERE status='dispatching'",
                (now,),
            )
            # Retire in-flight outbox effects tied to a previous server process rather than
            # blindly replaying side effects into a potentially lost provider process.
            conn.execute(
                "UPDATE outbox_effects SET status='retired', last_error='retired on server restart', updated_at=? "
                "WHERE status IN ('running', 'pending')",
                (now,),
            )
            conn.execute(
                "UPDATE command_receipts SET status='retired', error='retired on server restart', updated_at=? "
                "WHERE status IN ('running', 'accepted')",
                (now,),
            )

    def close(self) -> None:
        with self._lock:
            if self._conn is not None:
                try:
                    self._conn.close()
                except sqlite3.Error:
                    pass
                self._conn = None

    # ---- Events & Projections --------------------------------------------------------------

    def ingest_batch(
        self,
        node_ip: str,
        name: str,
        events: list[dict[str, Any]] | None = None,
        *,
        provider: str = "",
        runtime: str = "",
        provider_session_id: str = "",
        status: str = "",
        cwd: str = "",
        title: str = "",
        meta: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        """Atomically persist normalized events and update the materialized session projection."""
        skey = make_session_key(node_ip, name)
        now = time.time()
        ev_list = [e for e in (events or []) if isinstance(e, dict) and e.get("id")]

        with self._lock:
            conn = self._connect()
            conn.execute("BEGIN IMMEDIATE")
            try:
                row = conn.execute(
                    "SELECT * FROM session_projections WHERE session_key = ?",
                    (skey,),
                ).fetchone()

                prev_status = str(row["status"]) if row else ""
                prev_since = float(row["status_since"]) if row else 0.0
                prev_psid = str(row["provider_session_id"]) if row else ""
                prev_provider = str(row["provider"]) if row else ""
                prev_runtime = str(row["runtime"]) if row else ""
                prev_cwd = str(row["cwd"]) if row else ""
                prev_title = str(row["title"]) if row else ""
                prev_last_seq = int(row["last_seq"]) if row else 0
                prev_meta: dict[str, Any] = {}
                if row and row["meta_json"]:
                    try:
                        parsed = json.loads(row["meta_json"])
                        if isinstance(parsed, dict):
                            prev_meta = parsed
                    except ValueError:
                        prev_meta = {}

                eff_provider = provider or prev_provider
                eff_runtime = runtime or prev_runtime
                eff_psid = provider_session_id or prev_psid
                eff_status = status or prev_status or "idle"
                eff_cwd = cwd or prev_cwd
                eff_title = title or prev_title
                eff_since = now if (eff_status != prev_status or not prev_since) else prev_since

                if isinstance(meta, dict):
                    merged_meta = {**prev_meta, **meta}
                else:
                    merged_meta = prev_meta

                inserted = 0
                last_seq = prev_last_seq
                for ev in ev_list:
                    eid = str(ev.get("id") or "")
                    etype = str(ev.get("type") or "unknown")
                    # Skip noisy ephemeral status heartbeats from the durable event log;
                    # projection already tracks live status cleanly.
                    if etype == "status":
                        continue
                    eprov = str(ev.get("provider") or eff_provider)
                    epsid = str(ev.get("session_id") or eff_psid)
                    ets = float(ev.get("ts") or now)
                    payload = json.dumps(ev, ensure_ascii=False, separators=(",", ":"))

                    existing = conn.execute(
                        "SELECT seq, payload_json FROM chat_events WHERE session_key = ? AND event_id = ?",
                        (skey, eid),
                    ).fetchone()
                    if existing is None:
                        cur = conn.execute(
                            """
                            INSERT INTO chat_events
                                (session_key, event_id, provider, provider_session_id, event_type, ts, payload_json)
                            VALUES (?, ?, ?, ?, ?, ?, ?)
                            """,
                            (skey, eid, eprov, epsid, etype, ets, payload),
                        )
                        if cur.lastrowid:
                            last_seq = max(last_seq, int(cur.lastrowid))
                        inserted += 1
                    elif existing["payload_json"] != payload:
                        conn.execute(
                            """
                            UPDATE chat_events
                               SET payload_json = ?, ts = ?, provider = ?, provider_session_id = ?
                             WHERE seq = ?
                            """,
                            (payload, ets, eprov, epsid, int(existing["seq"])),
                        )

                ev_count_row = conn.execute(
                    "SELECT COUNT(*) AS cnt, COALESCE(MAX(seq), 0) AS max_seq FROM chat_events WHERE session_key = ?",
                    (skey,),
                ).fetchone()
                ev_count = int(ev_count_row["cnt"]) if ev_count_row else 0
                last_seq = max(last_seq, int(ev_count_row["max_seq"]) if ev_count_row else 0)

                # Bounded per-session retention so SQLite stays compact forever
                if ev_count > self.max_events_per_session:
                    excess = ev_count - self.max_events_per_session
                    conn.execute(
                        """
                        DELETE FROM chat_events
                         WHERE seq IN (
                             SELECT seq FROM chat_events
                              WHERE session_key = ?
                              ORDER BY seq ASC
                              LIMIT ?
                         )
                        """,
                        (skey, excess),
                    )
                    ev_count = self.max_events_per_session

                conn.execute(
                    """
                    INSERT INTO session_projections (
                        session_key, node_ip, name, provider, runtime, provider_session_id,
                        status, status_since, cwd, title, last_seq, event_count, updated_at, meta_json
                    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                    ON CONFLICT(session_key) DO UPDATE SET
                        provider = excluded.provider,
                        runtime = excluded.runtime,
                        provider_session_id = excluded.provider_session_id,
                        status = excluded.status,
                        status_since = excluded.status_since,
                        cwd = excluded.cwd,
                        title = excluded.title,
                        last_seq = excluded.last_seq,
                        event_count = excluded.event_count,
                        updated_at = excluded.updated_at,
                        meta_json = excluded.meta_json
                    """,
                    (
                        skey,
                        node_ip,
                        name,
                        eff_provider,
                        eff_runtime,
                        eff_psid,
                        eff_status,
                        eff_since,
                        eff_cwd,
                        eff_title,
                        last_seq,
                        ev_count,
                        now,
                        json.dumps(merged_meta, ensure_ascii=False, separators=(",", ":")),
                    ),
                )
                conn.execute("COMMIT")
            except Exception:
                conn.execute("ROLLBACK")
                raise

        return {
            "session_key": skey,
            "inserted": inserted,
            "last_seq": last_seq,
            "event_count": ev_count,
            "status": eff_status,
            "status_since": eff_since,
        }

    def _row_to_projection(self, row: sqlite3.Row) -> dict[str, Any]:
        meta: dict[str, Any] = {}
        try:
            parsed = json.loads(row["meta_json"] or "{}")
            if isinstance(parsed, dict):
                meta = parsed
        except ValueError:
            pass
        return {
            "session_key": row["session_key"],
            "node_ip": row["node_ip"],
            "name": row["name"],
            "provider": row["provider"],
            "runtime": row["runtime"],
            "provider_session_id": row["provider_session_id"],
            "status": row["status"],
            "status_since": float(row["status_since"] or 0),
            "cwd": row["cwd"],
            "title": row["title"],
            "last_seq": int(row["last_seq"] or 0),
            "event_count": int(row["event_count"] or 0),
            "updated_at": float(row["updated_at"] or 0),
            "meta": meta,
        }

    def get_projection(self, node_ip: str, name: str) -> dict[str, Any] | None:
        skey = make_session_key(node_ip, name)
        with self._lock:
            row = self._connect().execute(
                "SELECT * FROM session_projections WHERE session_key = ?",
                (skey,),
            ).fetchone()
            return self._row_to_projection(row) if row else None

    def list_projections(self, *, limit: int = 200) -> list[dict[str, Any]]:
        lim = max(1, min(1000, int(limit)))
        with self._lock:
            rows = self._connect().execute(
                "SELECT * FROM session_projections ORDER BY updated_at DESC LIMIT ?",
                (lim,),
            ).fetchall()
            return [self._row_to_projection(r) for r in rows]

    def read_events(
        self,
        node_ip: str,
        name: str,
        *,
        after_seq: int = 0,
        limit: int = 100,
        provider_session_id: str = "",
    ) -> dict[str, Any]:
        """Read durable events for a session from SQLite after *after_seq*."""
        skey = make_session_key(node_ip, name)
        lim = max(1, min(500, int(limit)))
        aseq = max(0, int(after_seq))
        with self._lock:
            conn = self._connect()
            proj_row = conn.execute(
                "SELECT * FROM session_projections WHERE session_key = ?",
                (skey,),
            ).fetchone()
            if provider_session_id:
                rows = conn.execute(
                    """
                    SELECT seq, payload_json FROM chat_events
                     WHERE session_key = ? AND provider_session_id = ? AND seq > ?
                     ORDER BY seq ASC
                     LIMIT ?
                    """,
                    (skey, provider_session_id, aseq, lim + 1),
                ).fetchall()
            else:
                rows = conn.execute(
                    """
                    SELECT seq, payload_json FROM chat_events
                     WHERE session_key = ? AND seq > ?
                     ORDER BY seq ASC
                     LIMIT ?
                    """,
                    (skey, aseq, lim + 1),
                ).fetchall()

        has_more = len(rows) > lim
        rows = rows[:lim]
        events: list[dict[str, Any]] = []
        last_seq = aseq
        for r in rows:
            seq = int(r["seq"])
            last_seq = max(last_seq, seq)
            try:
                ev = json.loads(r["payload_json"])
                if isinstance(ev, dict):
                    ev["store_seq"] = seq
                    events.append(ev)
            except ValueError:
                continue
        return {
            "ok": True,
            "session_key": skey,
            "projection": self._row_to_projection(proj_row) if proj_row else None,
            "events": events,
            "last_seq": last_seq,
            "has_more": has_more,
        }

    # ---- Persistent Message Queue (Queue & Steer) ------------------------------------------

    def _row_to_queue_item(self, row: sqlite3.Row) -> dict[str, Any]:
        return {
            "id": row["id"],
            "session_key": row["session_key"],
            "node_ip": row["node_ip"],
            "name": row["name"],
            "pane": row["pane"],
            "text": row["text"],
            "mode": row["mode"],
            "position": int(row["position"]),
            "status": row["status"],
            "error": row["error"],
            "created_at": float(row["created_at"]),
            "updated_at": float(row["updated_at"]),
        }

    def enqueue(
        self,
        node_ip: str,
        name: str,
        text: str,
        *,
        pane: str = "",
        mode: str = "queue",
    ) -> dict[str, Any]:
        clean = (text or "").strip()
        if not clean:
            raise ValueError("消息不能为空")
        if len(clean.encode("utf-8")) > _MAX_QUEUE_TEXT_LEN:
            raise ValueError("排队消息超过大小限制 (256 KiB)")
        eff_mode = "steer" if mode == "steer" else "queue"
        skey = make_session_key(node_ip, name)
        now = time.time()
        item_id = f"q_{secrets.token_hex(6)}"

        with self._lock:
            conn = self._connect()
            conn.execute("BEGIN IMMEDIATE")
            try:
                cnt_row = conn.execute(
                    "SELECT COUNT(*) AS cnt, COALESCE(MAX(position), 0) AS max_pos FROM queued_messages "
                    "WHERE session_key = ? AND status = 'pending'",
                    (skey,),
                ).fetchone()
                cnt = int(cnt_row["cnt"]) if cnt_row else 0
                if cnt >= _MAX_QUEUE_PER_SESSION:
                    raise ValueError(f"单会话最多排队 {_MAX_QUEUE_PER_SESSION} 条消息")
                pos = int(cnt_row["max_pos"]) + 1 if cnt_row else 1
                conn.execute(
                    """
                    INSERT INTO queued_messages
                        (id, session_key, node_ip, name, pane, text, mode, position, status, error, created_at, updated_at)
                    VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'pending', '', ?, ?)
                    """,
                    (item_id, skey, node_ip, name, pane or "", clean, eff_mode, pos, now, now),
                )
                row = conn.execute(
                    "SELECT * FROM queued_messages WHERE id = ?",
                    (item_id,),
                ).fetchone()
                conn.execute("COMMIT")
                return self._row_to_queue_item(row)
            except Exception:
                conn.execute("ROLLBACK")
                raise

    def list_queue(
        self,
        node_ip: str,
        name: str,
        *,
        include_done: bool = False,
    ) -> list[dict[str, Any]]:
        skey = make_session_key(node_ip, name)
        with self._lock:
            conn = self._connect()
            if include_done:
                rows = conn.execute(
                    "SELECT * FROM queued_messages WHERE session_key = ? ORDER BY position ASC, created_at ASC",
                    (skey,),
                ).fetchall()
            else:
                rows = conn.execute(
                    "SELECT * FROM queued_messages WHERE session_key = ? AND status IN ('pending', 'dispatching') "
                    "ORDER BY position ASC, created_at ASC",
                    (skey,),
                ).fetchall()
            return [self._row_to_queue_item(r) for r in rows]

    def get_queue_item(self, item_id: str) -> dict[str, Any] | None:
        with self._lock:
            row = self._connect().execute(
                "SELECT * FROM queued_messages WHERE id = ?",
                (item_id,),
            ).fetchone()
            return self._row_to_queue_item(row) if row else None

    def update_queued(
        self,
        item_id: str,
        *,
        text: str | None = None,
        mode: str | None = None,
    ) -> dict[str, Any] | None:
        now = time.time()
        with self._lock:
            conn = self._connect()
            conn.execute("BEGIN IMMEDIATE")
            try:
                row = conn.execute(
                    "SELECT * FROM queued_messages WHERE id = ? AND status = 'pending'",
                    (item_id,),
                ).fetchone()
                if row is None:
                    conn.execute("COMMIT")
                    return None
                new_text = row["text"]
                if text is not None:
                    clean = text.strip()
                    if not clean:
                        raise ValueError("消息不能为空")
                    if len(clean.encode("utf-8")) > _MAX_QUEUE_TEXT_LEN:
                        raise ValueError("排队消息超过大小限制 (256 KiB)")
                    new_text = clean
                new_mode = row["mode"]
                if mode in ("queue", "steer"):
                    new_mode = mode
                conn.execute(
                    "UPDATE queued_messages SET text = ?, mode = ?, updated_at = ? WHERE id = ?",
                    (new_text, new_mode, now, item_id),
                )
                updated = conn.execute(
                    "SELECT * FROM queued_messages WHERE id = ?",
                    (item_id,),
                ).fetchone()
                conn.execute("COMMIT")
                return self._row_to_queue_item(updated) if updated else None
            except Exception:
                conn.execute("ROLLBACK")
                raise

    def delete_queued(self, item_id: str) -> bool:
        with self._lock:
            conn = self._connect()
            conn.execute("BEGIN IMMEDIATE")
            try:
                cur = conn.execute(
                    "DELETE FROM queued_messages WHERE id = ? AND status IN ('pending', 'failed', 'cancelled')",
                    (item_id,),
                )
                conn.execute("COMMIT")
                return cur.rowcount > 0
            except Exception:
                conn.execute("ROLLBACK")
                raise

    def move_queued(self, node_ip: str, name: str, item_id: str, direction: str) -> list[dict[str, Any]]:
        skey = make_session_key(node_ip, name)
        with self._lock:
            conn = self._connect()
            conn.execute("BEGIN IMMEDIATE")
            try:
                rows = conn.execute(
                    "SELECT id, position FROM queued_messages "
                    "WHERE session_key = ? AND status = 'pending' ORDER BY position ASC, created_at ASC",
                    (skey,),
                ).fetchall()
                ids = [str(r["id"]) for r in rows]
                if item_id in ids:
                    idx = ids.index(item_id)
                    swap_idx = idx - 1 if direction == "up" else idx + 1
                    if 0 <= swap_idx < len(ids):
                        ids[idx], ids[swap_idx] = ids[swap_idx], ids[idx]
                        now = time.time()
                        for pos, qid in enumerate(ids, start=1):
                            conn.execute(
                                "UPDATE queued_messages SET position = ?, updated_at = ? WHERE id = ?",
                                (pos, now, qid),
                            )
                conn.execute("COMMIT")
            except Exception:
                conn.execute("ROLLBACK")
                raise
        return self.list_queue(node_ip, name)

    def clear_queue(self, node_ip: str, name: str) -> int:
        skey = make_session_key(node_ip, name)
        with self._lock:
            conn = self._connect()
            conn.execute("BEGIN IMMEDIATE")
            try:
                cur = conn.execute(
                    "DELETE FROM queued_messages WHERE session_key = ? AND status = 'pending'",
                    (skey,),
                )
                conn.execute("COMMIT")
                return cur.rowcount
            except Exception:
                conn.execute("ROLLBACK")
                raise

    def list_sessions_with_pending_queue(self) -> list[tuple[str, str, str]]:
        with self._lock:
            rows = self._connect().execute(
                """
                SELECT DISTINCT session_key, node_ip, name
                  FROM queued_messages
                 WHERE status = 'pending'
                """
            ).fetchall()
            return [(str(r["session_key"]), str(r["node_ip"]), str(r["name"])) for r in rows]

    def claim_next_pending(self, node_ip: str, name: str) -> dict[str, Any] | None:
        skey = make_session_key(node_ip, name)
        now = time.time()
        with self._lock:
            conn = self._connect()
            conn.execute("BEGIN IMMEDIATE")
            try:
                # Never overlap two dispatches for the same session
                in_flight = conn.execute(
                    "SELECT 1 FROM queued_messages WHERE session_key = ? AND status = 'dispatching' LIMIT 1",
                    (skey,),
                ).fetchone()
                if in_flight is not None:
                    conn.execute("COMMIT")
                    return None
                row = conn.execute(
                    "SELECT * FROM queued_messages WHERE session_key = ? AND status = 'pending' "
                    "ORDER BY position ASC, created_at ASC LIMIT 1",
                    (skey,),
                ).fetchone()
                if row is None:
                    conn.execute("COMMIT")
                    return None
                conn.execute(
                    "UPDATE queued_messages SET status = 'dispatching', updated_at = ? WHERE id = ?",
                    (now, row["id"]),
                )
                claimed = conn.execute(
                    "SELECT * FROM queued_messages WHERE id = ?",
                    (row["id"],),
                ).fetchone()
                conn.execute("COMMIT")
                return self._row_to_queue_item(claimed) if claimed else None
            except Exception:
                conn.execute("ROLLBACK")
                raise

    def claim_item(self, item_id: str) -> dict[str, Any] | None:
        now = time.time()
        with self._lock:
            conn = self._connect()
            conn.execute("BEGIN IMMEDIATE")
            try:
                row = conn.execute(
                    "SELECT * FROM queued_messages WHERE id = ? AND status = 'pending'",
                    (item_id,),
                ).fetchone()
                if row is None:
                    conn.execute("COMMIT")
                    return None
                conn.execute(
                    "UPDATE queued_messages SET status = 'dispatching', updated_at = ? WHERE id = ?",
                    (now, item_id),
                )
                claimed = conn.execute(
                    "SELECT * FROM queued_messages WHERE id = ?",
                    (item_id,),
                ).fetchone()
                conn.execute("COMMIT")
                return self._row_to_queue_item(claimed) if claimed else None
            except Exception:
                conn.execute("ROLLBACK")
                raise

    def mark_dispatched(self, item_id: str, *, ok: bool, error: str = "") -> dict[str, Any] | None:
        now = time.time()
        new_status = "dispatched" if ok else "failed"
        with self._lock:
            conn = self._connect()
            conn.execute("BEGIN IMMEDIATE")
            try:
                conn.execute(
                    "UPDATE queued_messages SET status = ?, error = ?, updated_at = ? WHERE id = ?",
                    (new_status, (error or "")[:500], now, item_id),
                )
                # Prune old dispatched/failed records beyond latest 50 globally
                conn.execute(
                    """
                    DELETE FROM queued_messages
                     WHERE status IN ('dispatched', 'failed', 'cancelled')
                       AND id NOT IN (
                           SELECT id FROM queued_messages
                            WHERE status IN ('dispatched', 'failed', 'cancelled')
                            ORDER BY updated_at DESC
                            LIMIT 50
                       )
                    """
                )
                row = conn.execute(
                    "SELECT * FROM queued_messages WHERE id = ?",
                    (item_id,),
                ).fetchone()
                conn.execute("COMMIT")
                return self._row_to_queue_item(row) if row else None
            except Exception:
                conn.execute("ROLLBACK")
                raise

    # ---- Durable Command Receipts & Outbox Effects -----------------------------------------

    def _row_to_receipt(self, row: sqlite3.Row, *, idempotent_hit: bool = False) -> dict[str, Any]:
        result: dict[str, Any] = {}
        try:
            parsed = json.loads(row["result_json"] or "{}")
            if isinstance(parsed, dict):
                result = parsed
        except ValueError:
            pass
        return {
            "command_id": row["command_id"],
            "command_type": row["command_type"],
            "session_key": row["session_key"],
            "node_ip": row["node_ip"],
            "name": row["name"],
            "status": row["status"],
            "result": result,
            "error": row["error"],
            "created_at": float(row["created_at"]),
            "updated_at": float(row["updated_at"]),
            "idempotent_hit": idempotent_hit,
        }

    def _row_to_effect(self, row: sqlite3.Row) -> dict[str, Any]:
        payload: dict[str, Any] = {}
        try:
            parsed = json.loads(row["payload_json"] or "{}")
            if isinstance(parsed, dict):
                payload = parsed
        except ValueError:
            pass
        return {
            "effect_id": row["effect_id"],
            "command_id": row["command_id"],
            "session_key": row["session_key"],
            "effect_type": row["effect_type"],
            "payload": payload,
            "status": row["status"],
            "attempts": int(row["attempts"]),
            "last_error": row["last_error"],
            "created_at": float(row["created_at"]),
            "updated_at": float(row["updated_at"]),
        }

    def record_command_and_effect(
        self,
        *,
        command_id: str,
        command_type: str,
        node_ip: str,
        name: str,
        payload: dict[str, Any],
        effect_type: str = "",
    ) -> tuple[dict[str, Any], dict[str, Any] | None, bool]:
        """Atomically record a command receipt (+ optional outbox effect) with idempotency."""
        cid = (command_id or "").strip() or f"cmd_{secrets.token_hex(8)}"
        skey = make_session_key(node_ip, name)
        now = time.time()
        payload_str = json.dumps(payload, ensure_ascii=False, separators=(",", ":"))

        with self._lock:
            conn = self._connect()
            conn.execute("BEGIN IMMEDIATE")
            try:
                existing = conn.execute(
                    "SELECT * FROM command_receipts WHERE command_id = ?",
                    (cid,),
                ).fetchone()
                if existing is not None:
                    conn.execute("COMMIT")
                    return self._row_to_receipt(existing, idempotent_hit=True), None, True

                conn.execute(
                    """
                    INSERT INTO command_receipts
                        (command_id, command_type, session_key, node_ip, name, status,
                         payload_json, result_json, error, created_at, updated_at)
                    VALUES (?, ?, ?, ?, ?, 'accepted', ?, '{}', '', ?, ?)
                    """,
                    (cid, command_type, skey, node_ip, name, payload_str, now, now),
                )
                eff_row = None
                if effect_type:
                    eid = f"eff_{secrets.token_hex(8)}"
                    conn.execute(
                        """
                        INSERT INTO outbox_effects
                            (effect_id, command_id, session_key, effect_type, payload_json,
                             status, attempts, last_error, created_at, updated_at)
                        VALUES (?, ?, ?, ?, ?, 'pending', 0, '', ?, ?)
                        """,
                        (eid, cid, skey, effect_type, payload_str, now, now),
                    )
                    eff_row = conn.execute(
                        "SELECT * FROM outbox_effects WHERE effect_id = ?",
                        (eid,),
                    ).fetchone()
                cmd_row = conn.execute(
                    "SELECT * FROM command_receipts WHERE command_id = ?",
                    (cid,),
                ).fetchone()
                conn.execute("COMMIT")
                return (
                    self._row_to_receipt(cmd_row, idempotent_hit=False),
                    self._row_to_effect(eff_row) if eff_row is not None else None,
                    False,
                )
            except Exception:
                conn.execute("ROLLBACK")
                raise

    def mark_effect_running(self, effect_id: str, command_id: str) -> None:
        now = time.time()
        with self._lock:
            conn = self._connect()
            conn.execute("BEGIN IMMEDIATE")
            try:
                conn.execute(
                    "UPDATE outbox_effects SET status='running', attempts=attempts+1, updated_at=? WHERE effect_id=?",
                    (now, effect_id),
                )
                conn.execute(
                    "UPDATE command_receipts SET status='running', updated_at=? WHERE command_id=?",
                    (now, command_id),
                )
                conn.execute("COMMIT")
            except Exception:
                conn.execute("ROLLBACK")
                raise

    def complete_command(
        self,
        command_id: str,
        *,
        status: str,
        result: dict[str, Any] | None = None,
        error: str = "",
        effect_id: str = "",
    ) -> dict[str, Any] | None:
        now = time.time()
        res_str = json.dumps(result or {}, ensure_ascii=False, separators=(",", ":"))
        err_clean = (error or "")[:1000]
        with self._lock:
            conn = self._connect()
            conn.execute("BEGIN IMMEDIATE")
            try:
                conn.execute(
                    "UPDATE command_receipts SET status=?, result_json=?, error=?, updated_at=? WHERE command_id=?",
                    (status, res_str, err_clean, now, command_id),
                )
                if effect_id:
                    conn.execute(
                        "UPDATE outbox_effects SET status=?, last_error=?, updated_at=? WHERE effect_id=?",
                        (status, err_clean, now, effect_id),
                    )
                # Bounded retention: keep latest 500 command receipts & effects
                conn.execute(
                    """
                    DELETE FROM command_receipts
                     WHERE command_id NOT IN (
                         SELECT command_id FROM command_receipts ORDER BY created_at DESC LIMIT 500
                     )
                    """
                )
                conn.execute(
                    """
                    DELETE FROM outbox_effects
                     WHERE effect_id NOT IN (
                         SELECT effect_id FROM outbox_effects ORDER BY created_at DESC LIMIT 500
                     )
                    """
                )
                row = conn.execute(
                    "SELECT * FROM command_receipts WHERE command_id = ?",
                    (command_id,),
                ).fetchone()
                conn.execute("COMMIT")
                return self._row_to_receipt(row) if row else None
            except Exception:
                conn.execute("ROLLBACK")
                raise

    def get_command(self, command_id: str) -> dict[str, Any] | None:
        with self._lock:
            row = self._connect().execute(
                "SELECT * FROM command_receipts WHERE command_id = ?",
                (command_id,),
            ).fetchone()
            return self._row_to_receipt(row) if row else None

    def list_commands(self, *, session_key: str = "", limit: int = 50) -> list[dict[str, Any]]:
        lim = max(1, min(200, int(limit)))
        with self._lock:
            conn = self._connect()
            if session_key:
                rows = conn.execute(
                    "SELECT * FROM command_receipts WHERE session_key = ? ORDER BY created_at DESC LIMIT ?",
                    (session_key, lim),
                ).fetchall()
            else:
                rows = conn.execute(
                    "SELECT * FROM command_receipts ORDER BY created_at DESC LIMIT ?",
                    (lim,),
                ).fetchall()
            return [self._row_to_receipt(r) for r in rows]

    def stats(self) -> dict[str, Any]:
        with self._lock:
            conn = self._connect()
            ev_total = int(conn.execute("SELECT COUNT(*) FROM chat_events").fetchone()[0])
            sess_total = int(conn.execute("SELECT COUNT(*) FROM session_projections").fetchone()[0])
            q_pending = int(
                conn.execute("SELECT COUNT(*) FROM queued_messages WHERE status = 'pending'").fetchone()[0]
            )
            cmd_total = int(conn.execute("SELECT COUNT(*) FROM command_receipts").fetchone()[0])
        size_bytes = 0
        try:
            size_bytes = os.path.getsize(self.db_path)
        except OSError:
            pass
        return {
            "db_path": self.db_path,
            "events_total": ev_total,
            "sessions_total": sess_total,
            "queue_pending": q_pending,
            "commands_total": cmd_total,
            "size_bytes": size_bytes,
        }
