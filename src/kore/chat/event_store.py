"""Durable SQLite event log, session projections, and server-side message queue.

Pure Python standard library (`sqlite3`). Provides a single-transaction sink for
normalized ChatEvents + materialized session projections (inspired by T3 Code's
EventSink) plus a persistent per-session follow-up queue, durable command receipts,
and outbox effects.

Storage safety:
- Prefers host-local fast storage (SSD/NVMe) by default with periodic verified
  `sqlite3.Connection.backup()` snapshots to a durable backup path and automatic
  startup restore when the local DB is absent.
- Auto-detects network filesystems (NFS, GPFS, Lustre, CIFS, FUSE/SSHFS) via
  `/proc/mounts` and switches from `WAL` to `journal_mode=TRUNCATE` +
  `synchronous=FULL` to avoid `-shm` mmap lock corruption on shared filesystems.
"""
from __future__ import annotations

import atexit
from datetime import datetime, timezone
import json
import math
import os
import secrets
import shutil
import socket
import sqlite3
import tempfile
import threading
import time
import weakref
from typing import Any

def _parse_event_ts(raw: Any, default: float) -> float:
    """Parse numeric or ISO-8601 event timestamps cleanly without crashing ingest_batch."""
    if raw is None or raw == "" or isinstance(raw, bool):
        return default
    if isinstance(raw, (int, float)):
        val = float(raw)
        return val if math.isfinite(val) else default
    if isinstance(raw, str):
        s = raw.strip()
        if not s:
            return default
        try:
            val = float(s)
            return val if math.isfinite(val) else default
        except ValueError:
            pass
        try:
            iso = s[:-1] + "+00:00" if s.endswith(("Z", "z")) else s
            dt = datetime.fromisoformat(iso)
            if dt.tzinfo is None:
                dt = dt.replace(tzinfo=timezone.utc)
            return dt.timestamp()
        except ValueError:
            return default
    return default


def _parse_expected_revision(raw: Any) -> int | None:
    """Validate optional layout expected_revision strictly as an integer (raises ValueError)."""
    if raw is None:
        return None
    if isinstance(raw, bool):
        raise ValueError("expected_revision must be an integer, not bool")
    if isinstance(raw, int):
        return raw
    if isinstance(raw, str):
        s = raw.strip()
        if not s:
            return None
        try:
            return int(s)
        except ValueError as exc:
            raise ValueError(f"expected_revision must be an integer: {raw!r}") from exc
    if isinstance(raw, float):
        if math.isfinite(raw) and raw.is_integer():
            return int(raw)
        raise ValueError(f"expected_revision must be an integer: {raw!r}")
    raise ValueError(f"expected_revision must be an integer, got {type(raw).__name__}")


_DEFAULT_MAX_EVENTS_PER_SESSION = 2000
_MAX_QUEUE_PER_SESSION = 50
_MAX_QUEUE_TEXT_LEN = 256 * 1024  # 256 KiB

_NETWORK_FS_EXACT = frozenset({
    "nfs",
    "nfs4",
    "gpfs",
    "lustre",
    "cifs",
    "smb",
    "smb3",
    "smbfs",
    "ceph",
    "glusterfs",
    "afs",
    "9p",
    "fuse.sshfs",
    "fuse.s3fs",
    "fuse.gcsfuse",
    "fuse.glusterfs",
    "fuse.ceph",
})
_NETWORK_FS_PREFIXES = (
    "nfs",
    "gpfs",
    "lustre",
    "cifs",
    "smb",
    "fuse.sshfs",
)

# Status event keys that carry meaningful runtime/model/context state and must be
# preserved in the event log and projected into session_projections.meta.
_STATUS_META_KEYS = (
    "runtime_mode",
    "interaction_mode",
    "permission_mode",
    "model",
    "effort",
    "service_tier",
    "context_pct",
    "usage",
    "tokens",
    "message",
    "text",
    "detail",
    "reason",
    "error",
    "substate",
    "phase",
)

_REQUEST_EVENT_TYPES = frozenset({
    "permission",
    "permission_request",
    "question",
    "ask_user_question",
    "user_input",
    "plan_review",
    "runtime_request",
})

_MESSAGE_CAPABLE_REQUEST_TYPES = frozenset({
    "question",
    "ask_user_question",
    "user_input",
    "plan_review",
})

_RESOLUTION_EVENT_TYPES = frozenset({
    "permission_response",
    "permission_resolved",
    "question_answered",
    "plan_review_response",
    "runtime_request_resolved",
})

_RESOLVED_STATUSES = frozenset({
    "resolved",
    "answered",
    "approved",
    "accepted",
    "denied",
    "declined",
    "cancelled",
    "canceled",
    "expired",
})


def make_session_key(node_ip: str, name: str) -> str:
    return f"{(node_ip or '').strip()}/{(name or '').strip()}"


def _nearest_existing_realpath(path: str) -> str:
    cur = os.path.abspath(os.path.expanduser(path or "."))
    while cur and not os.path.exists(cur):
        parent = os.path.dirname(cur)
        if parent == cur:
            break
        cur = parent
    try:
        return os.path.realpath(cur)
    except OSError:
        return cur


def _unescape_mount_path(raw: str) -> str:
    return (
        raw.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
    )


def _detect_fs_type(path: str, *, mounts_path: str = "/proc/mounts") -> str:
    """Detect filesystem type for *path* via longest mount-point prefix in /proc/mounts."""
    target = _nearest_existing_realpath(path)
    best_len = -1
    best_fs = ""
    try:
        with open(mounts_path, encoding="utf-8", errors="ignore") as fh:
            for line in fh:
                parts = line.split()
                if len(parts) < 3:
                    continue
                mount_pt = _unescape_mount_path(parts[1])
                fstype = parts[2].strip().lower()
                if not mount_pt or not fstype:
                    continue
                if mount_pt == "/":
                    matched = True
                    mlen = 1
                else:
                    norm_mp = mount_pt.rstrip("/")
                    matched = target == norm_mp or target.startswith(norm_mp + "/")
                    mlen = len(norm_mp)
                if matched and mlen > best_len:
                    best_len = mlen
                    best_fs = fstype
    except OSError:
        return ""
    return best_fs


def _is_network_fs(fs_type: str) -> bool:
    ft = (fs_type or "").strip().lower()
    if not ft:
        return False
    return ft in _NETWORK_FS_EXACT or ft.startswith(_NETWORK_FS_PREFIXES)


def _is_local_writable_dir(
    target_dir: str,
    *,
    require_root: str = "",
    mounts_path: str = "/proc/mounts",
) -> bool:
    if require_root and not os.path.isdir(require_root):
        return False
    anc = _nearest_existing_realpath(target_dir)
    if not os.path.isdir(anc):
        return False
    if not os.access(anc, os.W_OK | os.X_OK):
        return False
    if _is_network_fs(_detect_fs_type(anc, mounts_path=mounts_path)):
        return False
    return True


def _state_home_dir() -> str:
    return os.path.abspath(os.path.expanduser(os.environ.get("KORE_STATE_HOME") or "~/.kore"))


def default_db_path(*, mounts_path: str = "/proc/mounts") -> str:
    """Resolve the default SQLite path, preferring host-local SSD over network storage.

    Precedence:
    1. Explicit `KORE_EVENTS_DB`.
    2. Explicit non-default `KORE_RUNTIME_DIR` (e.g. isolated instance/test runtime dir)
       if host-local & writable.
    3. `DSHOK_HOT_ROOT/kore/events.db` (host-local SSD hot tier).
    4. Explicit `KORE_STATE_HOME` (if set and host-local & writable) before host-wide
       `/ssd1`/`/data` hot dirs.
    5. Host-local `/ssd1/dshok-hot/kore` or `/data/dshok-hot/kore`.
    6. `KORE_RUNTIME_DIR/events.db` (including default `/tmp/kore-<uid>`).
    7. Host-local `/tmp/kore-<uid>/events.db` (never GPFS `~/.kore/events.db` unless
       `/tmp` is unavailable).
    """
    explicit = (os.environ.get("KORE_EVENTS_DB") or "").strip()
    if explicit:
        return os.path.abspath(os.path.expanduser(explicit))

    try:
        uid = os.getuid()
    except AttributeError:
        uid = 0
    default_tmp_dir = os.path.abspath(os.path.join(tempfile.gettempdir(), f"kore-{uid}"))

    runtime_dir = (os.environ.get("KORE_RUNTIME_DIR") or "").strip()
    abs_runtime = os.path.abspath(os.path.expanduser(runtime_dir)) if runtime_dir else ""
    if abs_runtime and abs_runtime != default_tmp_dir:
        if _is_local_writable_dir(abs_runtime, mounts_path=mounts_path):
            return os.path.join(abs_runtime, "events.db")

    hot_root = (os.environ.get("DSHOK_HOT_ROOT") or "").strip()
    if hot_root:
        cand_dir = os.path.abspath(os.path.join(os.path.expanduser(hot_root), "kore"))
        if _is_local_writable_dir(cand_dir, mounts_path=mounts_path):
            return os.path.join(cand_dir, "events.db")

    explicit_state_home = (os.environ.get("KORE_STATE_HOME") or "").strip()
    if explicit_state_home:
        cand_dir = os.path.abspath(os.path.expanduser(explicit_state_home))
        if _is_local_writable_dir(cand_dir, mounts_path=mounts_path):
            return os.path.join(cand_dir, "events.db")

    for root_dir, rel in (
        ("/ssd1", os.path.join("dshok-hot", "kore")),
        ("/data", os.path.join("dshok-hot", "kore")),
    ):
        cand_dir = os.path.join(root_dir, rel)
        if _is_local_writable_dir(cand_dir, require_root=root_dir, mounts_path=mounts_path):
            return os.path.join(cand_dir, "events.db")

    if abs_runtime and _is_local_writable_dir(abs_runtime, mounts_path=mounts_path):
        return os.path.join(abs_runtime, "events.db")

    if _is_local_writable_dir(default_tmp_dir, mounts_path=mounts_path):
        return os.path.join(default_tmp_dir, "events.db")

    return os.path.join(_state_home_dir(), "events.db")


def _machine_id() -> str:
    """Stable short host identifier for sharding shared GPFS/NFS backup files."""
    for p in ("/etc/machine-id", "/var/lib/dbus/machine-id"):
        try:
            with open(p, encoding="utf-8") as fh:
                val = fh.read().strip()
            if val:
                clean = "".join(ch for ch in val if ch.isalnum() or ch in ("-", "_"))[:16]
                if clean:
                    return clean
        except OSError:
            continue
    host = (socket.gethostname() or "host").split(".")[0]
    clean = "".join(ch for ch in host if ch.isalnum() or ch in ("-", "_"))[:16]
    return clean or "host"


def _sharded_backup_path(target_path: str, *, mounts_path: str = "/proc/mounts") -> str:
    """Shard backup target by machine-ID when targeting a shared network filesystem (GPFS/NFS)."""
    abs_target = os.path.abspath(os.path.expanduser(target_path))
    if not _is_network_fs(_detect_fs_type(abs_target, mounts_path=mounts_path)):
        return abs_target
    mid = _machine_id()
    dname = os.path.dirname(abs_target)
    bname = os.path.basename(abs_target)
    if f".{mid}" in bname:
        return abs_target
    if bname.endswith(".bak"):
        sharded = f"{bname[:-4]}.{mid}.bak"
    else:
        sharded = f"{bname}.{mid}"
    return os.path.join(dname, sharded)


def default_backup_path(db_path: str, *, mounts_path: str = "/proc/mounts") -> str:
    """Resolve optional durable backup mirror path when the primary DB lives on local disk."""
    raw = os.environ.get("KORE_EVENTS_DB_BACKUP")
    if raw is not None:
        clean = raw.strip()
        if not clean or clean.lower() in ("0", "off", "none", "false"):
            return ""
        return _sharded_backup_path(clean, mounts_path=mounts_path)

    abs_db = os.path.abspath(os.path.expanduser(db_path))
    if _is_network_fs(_detect_fs_type(abs_db, mounts_path=mounts_path)):
        return ""
    state_home = _state_home_dir()
    primary_dir = os.path.dirname(abs_db)
    if _nearest_existing_realpath(primary_dir) == _nearest_existing_realpath(state_home):
        return ""
    return _sharded_backup_path(os.path.join(state_home, "events.db.bak"), mounts_path=mounts_path)


def _quick_check_db(path: str) -> bool:
    """Return True if *path* is a non-empty SQLite database passing PRAGMA quick_check."""
    try:
        if not os.path.isfile(path) or os.path.getsize(path) <= 0:
            return False
    except OSError:
        return False
    conn: sqlite3.Connection | None = None
    try:
        conn = sqlite3.connect(path, timeout=5.0)
        row = conn.execute("PRAGMA quick_check").fetchone()
        return bool(row and str(row[0]).lower() == "ok")
    except sqlite3.Error:
        return False
    finally:
        if conn is not None:
            try:
                conn.close()
            except sqlite3.Error:
                pass


def _pid_alive(pid: int) -> bool:
    if pid <= 0:
        return False
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    except OSError:
        return False


def _flush_weak_store(ref: weakref.ReferenceType["EventStore"]) -> None:
    store = ref()
    if store is not None:
        try:
            store.flush_backup()
        except Exception:  # noqa: BLE001
            pass


class EventStore:
    """Thread-safe SQLite store for chat events, session projections, and queued runs."""

    def __init__(
        self,
        db_path: str | None = None,
        *,
        max_events_per_session: int = _DEFAULT_MAX_EVENTS_PER_SESSION,
        backup_path: str | None = None,
        backup_interval_s: float = 60.0,
        fs_type: str | None = None,
        mounts_path: str = "/proc/mounts",
    ) -> None:
        used_default_path = not (db_path and str(db_path).strip())
        resolved_db = default_db_path(mounts_path=mounts_path) if used_default_path else str(db_path)
        self.db_path = os.path.abspath(os.path.expanduser(resolved_db))
        self.max_events_per_session = max(100, int(max_events_per_session))
        self.backup_interval_s = max(0.0, float(backup_interval_s))
        self._mounts_path = mounts_path

        if backup_path is not None:
            self.backup_path = os.path.abspath(os.path.expanduser(backup_path)) if backup_path.strip() else ""
        elif used_default_path:
            self.backup_path = default_backup_path(self.db_path, mounts_path=mounts_path)
        elif os.environ.get("KORE_EVENTS_DB_BACKUP") is not None:
            self.backup_path = default_backup_path(self.db_path, mounts_path=mounts_path)
        else:
            self.backup_path = ""

        self.fs_type = (
            fs_type.strip().lower()
            if isinstance(fs_type, str)
            else _detect_fs_type(self.db_path, mounts_path=mounts_path)
        )
        self.is_network_fs = _is_network_fs(self.fs_type)
        self.journal_mode = "TRUNCATE" if self.is_network_fs else "WAL"
        self.restored_from_backup = False

        self._lock = threading.RLock()
        self._backup_mu = threading.Lock()
        self._backup_running = False
        self._dirty = False
        self._write_gen = 0
        self._closed = False
        self._last_backup_at = time.monotonic()
        self._last_backup_attempt_at = self._last_backup_at
        self._backup_consecutive_failures = 0
        self._backup_fail_backoff_s = 60.0
        self._conn: sqlite3.Connection | None = None

        self._maybe_restore_from_backup()
        self._init_db()
        if self.backup_path:
            atexit.register(_flush_weak_store, weakref.ref(self))

    def _maybe_restore_from_backup(self) -> None:
        if not self.backup_path:
            return
        try:
            needs_restore = (not os.path.exists(self.db_path)) or os.path.getsize(self.db_path) == 0
        except OSError:
            needs_restore = True
        if not needs_restore:
            return
        sharded_src = _sharded_backup_path(self.backup_path, mounts_path=self._mounts_path)
        src_path = ""
        for cand in (sharded_src, self.backup_path):
            if cand and _quick_check_db(cand):
                src_path = cand
                break
        if not src_path:
            return
        parent = os.path.dirname(self.db_path)
        if parent:
            os.makedirs(parent, exist_ok=True)
        tmp = f"{self.db_path}.restore.{os.getpid()}.{secrets.token_hex(4)}"
        try:
            shutil.copy2(src_path, tmp)
            if _quick_check_db(tmp):
                # Remove stale WAL/SHM sidecars from an older DB generation before installing backup
                for suffix in ("-wal", "-shm"):
                    try:
                        os.unlink(f"{self.db_path}{suffix}")
                    except FileNotFoundError:
                        pass
                    except OSError:
                        pass
                os.replace(tmp, self.db_path)
                self.restored_from_backup = True
            else:
                try:
                    os.unlink(tmp)
                except OSError:
                    pass
        except OSError:
            try:
                if os.path.exists(tmp):
                    os.unlink(tmp)
            except OSError:
                pass

    def _connect(self) -> sqlite3.Connection:
        with self._lock:
            if self._closed:
                raise sqlite3.ProgrammingError("Cannot operate on a closed EventStore.")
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
            if self.is_network_fs:
                # Avoid WAL -shm mmap corruption on NFSv3/GPFS/Lustre/CIFS mounts
                conn.execute("PRAGMA journal_mode=TRUNCATE")
                conn.execute("PRAGMA synchronous=FULL")
                conn.execute("PRAGMA busy_timeout=10000")
                self.journal_mode = "TRUNCATE"
            else:
                conn.execute("PRAGMA journal_mode=WAL")
                conn.execute("PRAGMA synchronous=NORMAL")
                conn.execute("PRAGMA busy_timeout=5000")
                self.journal_mode = "WAL"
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

                CREATE TABLE IF NOT EXISTS workspace_layouts (
                    profile TEXT PRIMARY KEY,
                    revision INTEGER NOT NULL DEFAULT 0,
                    payload_json TEXT NOT NULL DEFAULT '{}',
                    updated_by TEXT NOT NULL DEFAULT '',
                    updated_at REAL NOT NULL DEFAULT 0
                );
                """
            )
            self.retire_inflight_effects()
            self.recover_stale_requests(server_pid=os.getpid())

    def retire_inflight_effects(self) -> dict[str, int]:
        """Atomically recover crashed queue dispatches and retire in-flight outbox effects."""
        now = time.time()
        with self._lock:
            conn = self._connect()
            conn.execute("BEGIN IMMEDIATE")
            try:
                q_cur = conn.execute(
                    "UPDATE queued_messages SET status='pending', updated_at=? WHERE status='dispatching'",
                    (now,),
                )
                e_cur = conn.execute(
                    "UPDATE outbox_effects SET status='retired', last_error='retired on server restart', updated_at=? "
                    "WHERE status IN ('running', 'pending')",
                    (now,),
                )
                c_cur = conn.execute(
                    "UPDATE command_receipts SET status='retired', error='retired on server restart', updated_at=? "
                    "WHERE status IN ('running', 'accepted')",
                    (now,),
                )
                conn.execute("COMMIT")
            except Exception:
                conn.execute("ROLLBACK")
                raise
        return {
            "queued_recovered": int(q_cur.rowcount or 0),
            "effects_retired": int(e_cur.rowcount or 0),
            "commands_retired": int(c_cur.rowcount or 0),
        }

    def recover_stale_requests(
        self,
        *,
        live_pids: set[int] | None = None,
        server_pid: int | None = None,
    ) -> int:
        """Annotate unresolved interactive requests from dead/previous processes.

        Matches T3 Code post-restart recovery semantics:
        - `question` / `ask_user_question` / `user_input` / `plan_review` -> `response_capability = "message"`
        - `permission` / `permission_request` -> `response_capability = "not_resumable"`
        """
        updated = 0
        with self._lock:
            conn = self._connect()
            placeholders = ",".join("?" for _ in _REQUEST_EVENT_TYPES)
            rows = conn.execute(
                f"SELECT seq, session_key, event_type, payload_json FROM chat_events WHERE event_type IN ({placeholders})",
                tuple(_REQUEST_EVENT_TYPES),
            ).fetchall()
            if not rows:
                return 0

            # Preload session projection metadata (for session-level owner_pid)
            skeys = sorted({str(r["session_key"]) for r in rows})
            proj_pids: dict[str, int] = {}
            if skeys:
                p_ph = ",".join("?" for _ in skeys)
                for prow in conn.execute(
                    f"SELECT session_key, meta_json FROM session_projections WHERE session_key IN ({p_ph})",
                    tuple(skeys),
                ).fetchall():
                    try:
                        pmeta = json.loads(prow["meta_json"] or "{}")
                        if isinstance(pmeta, dict) and pmeta.get("owner_pid"):
                            proj_pids[str(prow["session_key"])] = int(pmeta["owner_pid"])
                    except (ValueError, TypeError):
                        pass

            # Preload resolved request_ids per session so already-answered requests are untouched
            res_ph = ",".join("?" for _ in _RESOLUTION_EVENT_TYPES)
            resolved_ids: set[tuple[str, str]] = set()
            for rrow in conn.execute(
                f"SELECT session_key, payload_json FROM chat_events WHERE event_type IN ({res_ph})",
                tuple(_RESOLUTION_EVENT_TYPES),
            ).fetchall():
                try:
                    rp = json.loads(rrow["payload_json"] or "{}")
                    rid = str(rp.get("request_id") or "") if isinstance(rp, dict) else ""
                    if rid:
                        resolved_ids.add((str(rrow["session_key"]), rid))
                except ValueError:
                    continue

            updates: list[tuple[str, int]] = []
            for row in rows:
                skey = str(row["session_key"])
                etype = str(row["event_type"])
                try:
                    payload = json.loads(row["payload_json"] or "{}")
                except ValueError:
                    continue
                if not isinstance(payload, dict):
                    continue
                if payload.get("resolved") is True:
                    continue
                st = str(payload.get("status") or "").strip().lower()
                if st in _RESOLVED_STATUSES:
                    continue
                cur_cap = str(payload.get("response_capability") or "").strip()
                if cur_cap in ("message", "not_resumable"):
                    continue
                rid = str(payload.get("request_id") or "")
                if rid and (skey, rid) in resolved_ids:
                    continue

                raw_pid = payload.get("owner_pid")
                if raw_pid is None:
                    raw_pid = proj_pids.get(skey, 0)
                try:
                    owner_pid = int(raw_pid or 0)
                except (ValueError, TypeError):
                    owner_pid = 0

                if live_pids is not None:
                    is_live = owner_pid > 0 and owner_pid in live_pids
                else:
                    if owner_pid <= 0:
                        is_live = False
                    elif server_pid is not None and owner_pid == server_pid:
                        is_live = True
                    else:
                        is_live = _pid_alive(owner_pid)

                if is_live:
                    continue

                req_kind = str(payload.get("kind") or etype).strip().lower()
                if etype in _MESSAGE_CAPABLE_REQUEST_TYPES or req_kind in _MESSAGE_CAPABLE_REQUEST_TYPES:
                    new_cap = "message"
                else:
                    new_cap = "not_resumable"

                payload["response_capability"] = new_cap
                updates.append((json.dumps(payload, ensure_ascii=False, separators=(",", ":")), int(row["seq"])))

            if not updates:
                return 0

            conn.execute("BEGIN IMMEDIATE")
            try:
                conn.executemany(
                    "UPDATE chat_events SET payload_json = ? WHERE seq = ?",
                    updates,
                )
                conn.execute("COMMIT")
                updated = len(updates)
            except Exception:
                conn.execute("ROLLBACK")
                raise

        if updated:
            self._mark_dirty()
        return updated

    # ---- Backup & Lifecycle ----------------------------------------------------------------

    def backup_to(self, target_path: str) -> bool:
        """Create a verified online SQLite backup at *target_path* via host-local staging.

        Holds `self._lock` ONLY for the host-local `src.backup(local_tmp_dst)` step;
        verification (`_quick_check_db`) and copy/atomic-replace to *target_path*
        (machine-ID sharded when targeting GPFS/NFS) run completely outside `self._lock`
        so slow network filesystems never stall live EventStore readers/writers.
        """
        eff_target = _sharded_backup_path(target_path, mounts_path=self._mounts_path)
        local_dir = os.path.dirname(self.db_path) or tempfile.gettempdir()
        os.makedirs(local_dir, exist_ok=True)
        local_tmp = os.path.join(
            local_dir,
            f".events.backup.{os.getpid()}.{secrets.token_hex(4)}.tmp",
        )
        remote_tmp = ""
        dst: sqlite3.Connection | None = None
        succeeded = False
        snap_gen = 0
        try:
            # 1. Host-local SQLite online backup (ONLY step holding self._lock)
            with self._lock:
                if self._closed:
                    return False
                src = self._connect()
                dst = sqlite3.connect(local_tmp, timeout=10.0)
                try:
                    src.backup(dst)
                finally:
                    dst.close()
                    dst = None
                with self._backup_mu:
                    snap_gen = self._write_gen

            # 2. Verify staged local backup OUTSIDE self._lock
            if not _quick_check_db(local_tmp):
                return False

            # 3. Copy & atomic-replace to target OUTSIDE self._lock
            parent = os.path.dirname(eff_target)
            if parent:
                os.makedirs(parent, exist_ok=True)
            same_fs = False
            try:
                same_fs = os.stat(local_dir).st_dev == os.stat(parent or ".").st_dev
            except OSError:
                same_fs = False

            if same_fs:
                try:
                    os.replace(local_tmp, eff_target)
                    local_tmp = ""
                except OSError:
                    same_fs = False

            if not same_fs:
                remote_tmp = f"{eff_target}.tmp.{os.getpid()}.{secrets.token_hex(4)}"
                shutil.copy2(local_tmp, remote_tmp)
                os.replace(remote_tmp, eff_target)
                remote_tmp = ""

            succeeded = True
            with self._backup_mu:
                now = time.monotonic()
                self._last_backup_at = now
                self._last_backup_attempt_at = now
                self._backup_consecutive_failures = 0
                if self._write_gen == snap_gen:
                    self._dirty = False
            return True
        except (sqlite3.Error, OSError):
            if dst is not None:
                try:
                    dst.close()
                except sqlite3.Error:
                    pass
            return False
        finally:
            if not succeeded:
                with self._backup_mu:
                    self._last_backup_attempt_at = time.monotonic()
                    self._backup_consecutive_failures += 1
            for p in (local_tmp, remote_tmp):
                if p:
                    try:
                        if os.path.exists(p):
                            os.unlink(p)
                    except OSError:
                        pass

    def flush_backup(self, *, force: bool = False) -> bool:
        """Flush a verified backup snapshot to `self.backup_path` if dirty (or forced)."""
        if not self.backup_path:
            return False
        with self._lock:
            if self._closed or self._conn is None:
                return False
        with self._backup_mu:
            if not force and not self._dirty:
                return False
        return self.backup_to(self.backup_path)

    def _mark_dirty(self) -> None:
        if not self.backup_path:
            return
        with self._lock:
            if self._closed:
                return
        should_spawn = False
        with self._backup_mu:
            self._write_gen += 1
            self._dirty = True
            now = time.monotonic()
            if self._backup_consecutive_failures > 0:
                min_interval = max(self.backup_interval_s, self._backup_fail_backoff_s)
                elapsed = now - self._last_backup_attempt_at
            else:
                min_interval = self.backup_interval_s
                elapsed = now - self._last_backup_at
            if (
                self.backup_interval_s > 0
                and not self._backup_running
                and elapsed >= min_interval
            ):
                self._backup_running = True
                should_spawn = True
        if should_spawn:
            def _bg_backup() -> None:
                try:
                    if not self._closed:
                        self.flush_backup(force=True)
                finally:
                    with self._backup_mu:
                        self._backup_running = False

            threading.Thread(
                target=_bg_backup,
                name="kore-eventstore-backup",
                daemon=True,
            ).start()

    def close(self) -> None:
        try:
            self.flush_backup()
        except Exception:  # noqa: BLE001
            pass
        with self._lock:
            self._closed = True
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

                if isinstance(meta, dict):
                    merged_meta = {**prev_meta, **meta}
                else:
                    merged_meta = dict(prev_meta)

                # Filter & classify incoming events in-memory first, extracting status metadata
                persist_candidates: list[tuple[str, str, str, str, float, str]] = []
                running_status = prev_status
                for ev in ev_list:
                    eid = str(ev.get("id") or "")
                    etype = str(ev.get("type") or "unknown")
                    if etype == "status":
                        has_meta = False
                        for mk in _STATUS_META_KEYS:
                            val = ev.get(mk)
                            if val is not None and val != "":
                                has_meta = True
                                if mk in (
                                    "runtime_mode",
                                    "interaction_mode",
                                    "permission_mode",
                                    "model",
                                    "effort",
                                    "service_tier",
                                    "context_pct",
                                ):
                                    merged_meta[mk] = val
                        ev_state = str(ev.get("state") or ev.get("status") or "").strip()
                        if ev_state:
                            if not status:
                                eff_status = ev_state
                        state_changed = bool(ev_state) and (ev_state != running_status)
                        if ev_state:
                            running_status = ev_state
                        # Keep every status event carrying meaningful metadata or a real state
                        # transition; skip only bare redundant idle heartbeats.
                        bare_redundant_heartbeat = (
                            not has_meta
                            and (
                                not ev_state
                                or (not state_changed)
                                or (ev_state == "idle" and status == "idle" and not prev_status)
                            )
                        )
                        if bare_redundant_heartbeat:
                            continue

                    eprov = str(ev.get("provider") or eff_provider)
                    epsid = str(ev.get("session_id") or eff_psid)
                    ets = _parse_event_ts(ev.get("ts"), now)
                    payload = json.dumps(ev, ensure_ascii=False, separators=(",", ":"))
                    persist_candidates.append((eid, etype, eprov, epsid, ets, payload))

                eff_since = now if (eff_status != prev_status or not prev_since) else prev_since

                # Deduplicate within the incoming batch (last write wins for same event_id)
                deduped_order: list[str] = []
                deduped_map: dict[str, tuple[str, str, str, str, float, str]] = {}
                for item in persist_candidates:
                    eid = item[0]
                    if eid not in deduped_map:
                        deduped_order.append(eid)
                    deduped_map[eid] = item

                # Pre-fetch existing rows in bulk chunks (avoids N individual SELECTs)
                existing_map: dict[str, tuple[int, str]] = {}
                if deduped_order:
                    chunk_size = 450
                    for i in range(0, len(deduped_order), chunk_size):
                        chunk = deduped_order[i : i + chunk_size]
                        ph = ",".join("?" for _ in chunk)
                        for erow in conn.execute(
                            f"SELECT seq, event_id, payload_json FROM chat_events "
                            f"WHERE session_key = ? AND event_id IN ({ph})",
                            (skey, *chunk),
                        ).fetchall():
                            existing_map[str(erow["event_id"])] = (
                                int(erow["seq"]),
                                str(erow["payload_json"]),
                            )

                to_insert: list[tuple[str, str, str, str, str, float, str]] = []
                to_update_del: list[tuple[int]] = []
                to_update_ins: list[tuple[str, str, str, str, str, float, str]] = []
                for eid in deduped_order:
                    _eid, etype, eprov, epsid, ets, payload = deduped_map[eid]
                    ex = existing_map.get(eid)
                    if ex is None:
                        to_insert.append((skey, eid, eprov, epsid, etype, ets, payload))
                    elif ex[1] != payload:
                        to_update_del.append((ex[0],))
                        to_update_ins.append((skey, eid, eprov, epsid, etype, ets, payload))

                inserted = 0
                updated = 0
                last_seq = prev_last_seq
                if to_insert:
                    conn.executemany(
                        """
                        INSERT INTO chat_events
                            (session_key, event_id, provider, provider_session_id, event_type, ts, payload_json)
                        VALUES (?, ?, ?, ?, ?, ?, ?)
                        """,
                        to_insert,
                    )
                    inserted = len(to_insert)
                if to_update_del:
                    # Delete + re-insert within the same transaction so AUTOINCREMENT assigns a fresh
                    # monotonic seq visible to incremental read_events(after_seq=...) readers.
                    conn.executemany("DELETE FROM chat_events WHERE seq = ?", to_update_del)
                    conn.executemany(
                        """
                        INSERT INTO chat_events
                            (session_key, event_id, provider, provider_session_id, event_type, ts, payload_json)
                        VALUES (?, ?, ?, ?, ?, ?, ?)
                        """,
                        to_update_ins,
                    )
                    updated = len(to_update_ins)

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

                changed = bool(
                    inserted > 0
                    or updated > 0
                    or row is None
                    or eff_status != prev_status
                    or eff_provider != prev_provider
                    or eff_runtime != prev_runtime
                    or eff_psid != prev_psid
                    or eff_cwd != prev_cwd
                    or eff_title != prev_title
                    or merged_meta != prev_meta
                )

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
                if conn.in_transaction:
                    conn.execute("ROLLBACK")
                raise

        if changed:
            self._mark_dirty()

        return {
            "session_key": skey,
            "inserted": inserted,
            "updated": updated,
            "changed": changed,
            "last_seq": last_seq,
            "event_count": ev_count,
            "status": eff_status,
            "status_since": eff_since,
        }

    # Alias for callers using the shorter name
    ingest = ingest_batch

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
            raise ValueError("message cannot be empty")
        if len(clean.encode("utf-8")) > _MAX_QUEUE_TEXT_LEN:
            raise ValueError("queued message exceeds size limit (256 KiB)")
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
                    raise ValueError(f"max {_MAX_QUEUE_PER_SESSION} queued messages per session")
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
            except Exception:
                conn.execute("ROLLBACK")
                raise
        self._mark_dirty()
        return self._row_to_queue_item(row)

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
                        raise ValueError("message cannot be empty")
                    if len(clean.encode("utf-8")) > _MAX_QUEUE_TEXT_LEN:
                        raise ValueError("queued message exceeds size limit (256 KiB)")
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
            except Exception:
                conn.execute("ROLLBACK")
                raise
        self._mark_dirty()
        return self._row_to_queue_item(updated) if updated else None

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
                deleted = cur.rowcount > 0
            except Exception:
                conn.execute("ROLLBACK")
                raise
        if deleted:
            self._mark_dirty()
        return deleted

    def move_queued(self, node_ip: str, name: str, item_id: str, direction: str) -> list[dict[str, Any]]:
        skey = make_session_key(node_ip, name)
        moved = False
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
                        conn.executemany(
                            "UPDATE queued_messages SET position = ?, updated_at = ? WHERE id = ?",
                            [(pos, now, qid) for pos, qid in enumerate(ids, start=1)],
                        )
                        moved = True
                conn.execute("COMMIT")
            except Exception:
                conn.execute("ROLLBACK")
                raise
        if moved:
            self._mark_dirty()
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
                removed = int(cur.rowcount or 0)
            except Exception:
                conn.execute("ROLLBACK")
                raise
        if removed:
            self._mark_dirty()
        return removed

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
            except Exception:
                conn.execute("ROLLBACK")
                raise
        self._mark_dirty()
        return self._row_to_queue_item(row) if row else None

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
            except Exception:
                conn.execute("ROLLBACK")
                raise
        self._mark_dirty()
        return (
            self._row_to_receipt(cmd_row, idempotent_hit=False),
            self._row_to_effect(eff_row) if eff_row is not None else None,
            False,
        )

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
            except Exception:
                conn.execute("ROLLBACK")
                raise
        self._mark_dirty()
        return self._row_to_receipt(row) if row else None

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

    # ---- Workspace Layout / Theme / Keybindings Sync (REX-20) ------------------------------

    def get_layout(self, profile: str = "default") -> dict[str, Any]:
        """Fetch server-persisted workspace layout, theme, and keybindings for *profile*."""
        prof = (str(profile or "default").strip() or "default")[:64]
        with self._lock:
            row = self._connect().execute(
                "SELECT profile, revision, payload_json, updated_by, updated_at "
                "FROM workspace_layouts WHERE profile = ?",
                (prof,),
            ).fetchone()
        if row is None:
            return {
                "profile": prof,
                "revision": 0,
                "payload": {},
                "updated_by": "",
                "updated_at": 0.0,
            }
        try:
            payload = json.loads(row["payload_json"] or "{}")
            if not isinstance(payload, dict):
                payload = {}
        except ValueError:
            payload = {}
        return {
            "profile": str(row["profile"]),
            "revision": int(row["revision"] or 0),
            "payload": payload,
            "updated_by": str(row["updated_by"] or ""),
            "updated_at": float(row["updated_at"] or 0.0),
        }

    def save_layout(
        self,
        payload: dict[str, Any],
        *,
        profile: str = "default",
        expected_revision: int | None = None,
        strict: bool = False,
        updated_by: str = "",
    ) -> dict[str, Any]:
        """Atomically persist workspace layout/theme/keybindings with a monotonic revision."""
        if not isinstance(payload, dict):
            raise ValueError("layout payload must be a JSON object")
        exp_rev = _parse_expected_revision(expected_revision)
        prof = (str(profile or "default").strip() or "default")[:64]
        encoded = json.dumps(payload, ensure_ascii=False, separators=(",", ":"))
        if len(encoded.encode("utf-8")) > 2 * 1024 * 1024:
            raise ValueError("layout payload exceeds 2 MiB limit")
        now = time.time()
        actor = str(updated_by or "")[:128]
        with self._lock:
            conn = self._connect()
            conn.execute("BEGIN IMMEDIATE")
            try:
                row = conn.execute(
                    "SELECT revision, payload_json, updated_by, updated_at "
                    "FROM workspace_layouts WHERE profile = ?",
                    (prof,),
                ).fetchone()
                prev_rev = int(row["revision"]) if row is not None else 0
                if strict and exp_rev is not None and exp_rev != prev_rev:
                    if conn.in_transaction:
                        conn.execute("ROLLBACK")
                    try:
                        cur_payload = json.loads(row["payload_json"] or "{}") if row is not None else {}
                    except ValueError:
                        cur_payload = {}
                    return {
                        "ok": False,
                        "conflict": True,
                        "profile": prof,
                        "revision": prev_rev,
                        "payload": cur_payload if isinstance(cur_payload, dict) else {},
                        "updated_by": str(row["updated_by"]) if row is not None else "",
                        "updated_at": float(row["updated_at"]) if row is not None else 0.0,
                    }
                # Server-authoritative monotonic revision: never let untrusted client values advance rev
                new_rev = prev_rev + 1
                conn.execute(
                    """
                    INSERT INTO workspace_layouts (profile, revision, payload_json, updated_by, updated_at)
                    VALUES (?, ?, ?, ?, ?)
                    ON CONFLICT(profile) DO UPDATE SET
                        revision = excluded.revision,
                        payload_json = excluded.payload_json,
                        updated_by = excluded.updated_by,
                        updated_at = excluded.updated_at
                    """,
                    (prof, new_rev, encoded, actor, now),
                )
                conn.execute("COMMIT")
            except Exception:
                if conn.in_transaction:
                    conn.execute("ROLLBACK")
                raise
        self._mark_dirty()
        return {
            "ok": True,
            "profile": prof,
            "revision": new_rev,
            "payload": dict(payload),
            "updated_by": actor,
            "updated_at": now,
        }

    def list_layouts(self) -> list[dict[str, Any]]:
        with self._lock:
            rows = self._connect().execute(
                "SELECT profile, revision, payload_json, updated_by, updated_at "
                "FROM workspace_layouts ORDER BY profile ASC"
            ).fetchall()
        out: list[dict[str, Any]] = []
        for r in rows:
            try:
                p = json.loads(r["payload_json"] or "{}")
                if not isinstance(p, dict):
                    p = {}
            except ValueError:
                p = {}
            out.append({
                "profile": str(r["profile"]),
                "revision": int(r["revision"] or 0),
                "payload": p,
                "updated_by": str(r["updated_by"] or ""),
                "updated_at": float(r["updated_at"] or 0.0),
            })
        return out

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
            "backup_path": self.backup_path,
            "fs_type": self.fs_type,
            "journal_mode": self.journal_mode,
            "restored_from_backup": self.restored_from_backup,
            "events_total": ev_total,
            "sessions_total": sess_total,
            "queue_pending": q_pending,
            "commands_total": cmd_total,
            "size_bytes": size_bytes,
        }
