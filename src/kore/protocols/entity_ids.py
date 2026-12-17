"""Immutable UUID entity IDs and pluggable Block Type registry (REX-01).

100% Python stdlib only. Decouples session/window/block/node identity from
mutable human-readable labels and keeps server core free of hardcoded terminal
assumptions via a pluggable BlockTypeRegistry.
"""

from __future__ import annotations

import atexit
import fcntl
import json
import os
import re
import socket
import tempfile
import threading
import time
import uuid
from contextlib import contextmanager
from dataclasses import asdict, dataclass, field
from typing import Any, Callable, Iterator

ENTITY_KINDS: tuple[str, ...] = ("session", "window", "block", "node", "tunnel")
_KIND_RE = re.compile(r"^[a-z][a-z0-9_-]{0,31}\Z")
_ID_BODY_RE = re.compile(r"^[0-9a-f]{12,36}\Z")
_IP_V4_RE = re.compile(r"^\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3}\Z")
_TOMBSTONE_TTL_S = 7 * 24 * 3600.0

_LOCAL_IP_LOCK = threading.Lock()
_LOCAL_IP_CACHE: str = ""


def detect_local_node_ip() -> str:
    """Return this host's canonical egress IPv4 address (never caching loopback if KORE_NODE_IP changes)."""
    env_ip = os.environ.get("KORE_NODE_IP", "").strip()
    if env_ip and _IP_V4_RE.match(env_ip):
        if all(0 <= int(p) <= 255 for p in env_ip.split(".")):
            return env_ip
    global _LOCAL_IP_CACHE
    with _LOCAL_IP_LOCK:
        if _LOCAL_IP_CACHE:
            return _LOCAL_IP_CACHE
    ip = "127.0.0.1"
    try:
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        try:
            s.connect(("10.255.255.255", 1))
            cand = s.getsockname()[0]
        finally:
            s.close()
        if _IP_V4_RE.match(cand) and all(0 <= int(p) <= 255 for p in cand.split(".")):
            ip = cand
    except OSError:
        pass
    if ip == "127.0.0.1":
        try:
            cand = socket.gethostbyname(socket.gethostname())
            if _IP_V4_RE.match(cand) and all(0 <= int(p) <= 255 for p in cand.split(".")):
                ip = cand
        except OSError:
            pass
    with _LOCAL_IP_LOCK:
        _LOCAL_IP_CACHE = ip
    return ip


def normalize_node_ip(node_ip: str, *, local_ip: str | None = None) -> str:
    """Normalize loopback aliases (``127.0.0.1`` / ``localhost``) to the canonical local node IP."""
    raw = str(node_ip or "").strip()
    if raw in ("127.0.0.1", "localhost", "::1"):
        eff = (local_ip or "").strip() or detect_local_node_ip()
        if eff and eff not in ("127.0.0.1", "localhost", "::1"):
            return eff
        return "127.0.0.1"
    return raw


def normalize_entity_key(key: str, *, local_ip: str | None = None) -> str:
    """Normalize leading loopback host segment in entity keys (``127.0.0.1/<name>`` -> ``<local_ip>/<name>``)."""
    raw = str(key or "").strip()
    if not raw:
        return raw
    if raw in ("127.0.0.1", "localhost", "::1"):
        return normalize_node_ip(raw, local_ip=local_ip)
    for prefix in ("127.0.0.1/", "localhost/", "::1/"):
        if raw.startswith(prefix):
            eff = normalize_node_ip(prefix[:-1], local_ip=local_ip)
            if eff and eff not in ("127.0.0.1", "localhost", "::1"):
                return f"{eff}/{raw[len(prefix):]}"
            return raw
    return raw


def new_entity_id(kind: str) -> str:
    """Create an immutable entity ID such as ``session:<20-hex>`` or ``block:<20-hex>``."""
    k = str(kind or "").strip().lower()
    if not _KIND_RE.match(k):
        raise ValueError(f"invalid entity kind: {kind!r}")
    return f"{k}:{uuid.uuid4().hex[:20]}"


# Alias matching REX-01 acceptance criteria terminology.
make_id = new_entity_id


def parse_id(entity_id: str) -> tuple[str, str]:
    """Parse ``<kind>:<uuid_hex>`` into ``(kind, raw_uuid)``; raise ValueError if malformed."""
    raw = str(entity_id or "").strip()
    if ":" not in raw:
        raise ValueError(f"invalid entity id (missing ':'): {entity_id!r}")
    kind, body = raw.split(":", 1)
    if not _KIND_RE.match(kind) or not _ID_BODY_RE.match(body):
        raise ValueError(f"invalid entity id format: {entity_id!r}")
    return kind, body


def is_valid_entity_id(entity_id: str, expected_kind: str | None = None) -> bool:
    """Return True if *entity_id* is structurally valid (and matches *expected_kind* if given)."""
    try:
        kind, _ = parse_id(entity_id)
    except ValueError:
        return False
    if expected_kind is not None and kind != str(expected_kind).strip().lower():
        return False
    return True


class EntityRegistry:
    """Persistent immutable UUID registry mapping (kind, key) <-> entity_id + mutable label.

    NFS/GPFS discipline: loaded once at construction, served purely from memory on
    reads, and serialized across processes via ``flock`` on a sibling ``.lock`` file
    with reload-merge before atomic replace (mode 0600) only when mutated.
    """

    def __init__(
        self,
        path: str,
        *,
        on_persist: Callable[[dict[str, dict[str, Any]]], None] | None = None,
    ) -> None:
        self.path = os.path.abspath(os.path.expanduser(path))
        self._lock_path = f"{self.path}.lock"
        self._on_persist = on_persist
        self._mu = threading.Lock()
        self._by_id: dict[str, dict[str, Any]] = {}
        self._key_index: dict[tuple[str, str], str] = {}
        self._tombstones: dict[str, float] = {}
        self._file_sig: tuple[int, int, int] | None = None
        self._load()

    @staticmethod
    def _stat_sig(path: str) -> tuple[int, int, int] | None:
        try:
            st = os.stat(path)
            return (int(st.st_mtime_ns), int(st.st_size), int(st.st_ino))
        except OSError:
            return None

    @staticmethod
    def _prune_tombstones(tombstones: dict[str, float], now: float | None = None) -> dict[str, float]:
        if not tombstones:
            return {}
        ts_now = time.time() if now is None else now
        cutoff = ts_now - _TOMBSTONE_TTL_S
        return {
            eid: float(dt)
            for eid, dt in tombstones.items()
            if isinstance(eid, str) and is_valid_entity_id(eid) and float(dt) >= cutoff
        }

    @classmethod
    def _parse_entities_and_tombstones(
        cls, path: str
    ) -> tuple[dict[str, dict[str, Any]], dict[str, float], bool]:
        """Return ``(entities, tombstones, file_existed)`` parsed from *path*."""
        if not os.path.isfile(path):
            return {}, {}, False
        try:
            with open(path, "r", encoding="utf-8") as fh:
                data = json.load(fh)
        except (OSError, ValueError):
            return {}, {}, False
        if not isinstance(data, dict):
            return {}, {}, False
        entities = data.get("entities")
        if not isinstance(entities, dict):
            return {}, {}, False
        parsed: dict[str, dict[str, Any]] = {}
        for eid, rec in entities.items():
            if not isinstance(rec, dict) or not is_valid_entity_id(eid):
                continue
            kind = str(rec.get("kind") or "")
            key = str(rec.get("key") or "")
            if not kind or not key:
                continue
            parsed[eid] = {
                "entity_id": eid,
                "kind": kind,
                "key": key,
                "label": str(rec.get("label") or key),
                "block_type": str(rec.get("block_type") or ""),
                "meta": dict(rec.get("meta") or {}) if isinstance(rec.get("meta"), dict) else {},
                "created_at": float(rec.get("created_at") or 0.0),
                "updated_at": float(rec.get("updated_at") or 0.0),
            }
        raw_tombs = data.get("tombstones")
        tombs: dict[str, float] = {}
        if isinstance(raw_tombs, dict):
            for eid, ts in raw_tombs.items():
                if not isinstance(eid, str) or not is_valid_entity_id(eid):
                    continue
                try:
                    tombs[eid] = float(ts)
                except (TypeError, ValueError):
                    continue
        tombs = cls._prune_tombstones(tombs)
        # Drop any entity superseded by a tombstone in the same file.
        for eid, del_ts in tombs.items():
            rec = parsed.get(eid)
            if rec is not None and del_ts >= float(rec.get("updated_at") or 0.0):
                parsed.pop(eid, None)
        return parsed, tombs, True

    @classmethod
    def _parse_entities_file(cls, path: str) -> dict[str, dict[str, Any]]:
        parsed, _, _ = cls._parse_entities_and_tombstones(path)
        return parsed

    @staticmethod
    def _ensure_parent_dir(path: str) -> None:
        parent = os.path.dirname(path)
        if parent:
            os.makedirs(parent, mode=0o700, exist_ok=True)
            try:
                os.chmod(parent, 0o700)
            except OSError:
                pass

    @classmethod
    @contextmanager
    def _flock_path(cls, lock_path: str) -> Iterator[None]:
        cls._ensure_parent_dir(lock_path)
        flags = os.O_CREAT | os.O_RDWR | getattr(os, "O_CLOEXEC", 0)
        fd = os.open(lock_path, flags, 0o600)
        try:
            try:
                os.chmod(lock_path, 0o600)
            except OSError:
                pass
            fcntl.flock(fd, fcntl.LOCK_EX)
            try:
                yield
            finally:
                try:
                    fcntl.flock(fd, fcntl.LOCK_UN)
                except OSError:
                    pass
        finally:
            try:
                os.close(fd)
            except OSError:
                pass

    @classmethod
    def _atomic_write_entities(
        cls,
        path: str,
        by_id: dict[str, dict[str, Any]],
        tombstones: dict[str, float] | None = None,
    ) -> None:
        cls._ensure_parent_dir(path)
        tmp = f"{path}.tmp.{os.getpid()}.{threading.get_ident()}.{uuid.uuid4().hex[:8]}"
        payload: dict[str, Any] = {"version": 1, "entities": by_id}
        clean_tombs = cls._prune_tombstones(tombstones or {})
        if clean_tombs:
            payload["tombstones"] = clean_tombs
        try:
            fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
            try:
                with os.fdopen(fd, "w", encoding="utf-8") as fh:
                    json.dump(payload, fh, ensure_ascii=False, sort_keys=True)
            except Exception:
                try:
                    os.unlink(tmp)
                except OSError:
                    pass
                raise
            os.replace(tmp, path)
            try:
                os.chmod(path, 0o600)
            except OSError:
                pass
        except OSError:
            try:
                if os.path.exists(tmp):
                    os.unlink(tmp)
            except OSError:
                pass
            raise

    @staticmethod
    def _merge_tombstones(
        base: dict[str, float] | None,
        overlay: dict[str, float] | None,
    ) -> dict[str, float]:
        merged: dict[str, float] = {}
        for src in (base, overlay):
            if not src:
                continue
            for eid, ts in src.items():
                try:
                    f_ts = float(ts)
                except (TypeError, ValueError):
                    continue
                if f_ts > merged.get(eid, 0.0):
                    merged[eid] = f_ts
        return EntityRegistry._prune_tombstones(merged)

    @staticmethod
    def _merge_maps(
        base: dict[str, dict[str, Any]],
        overlay: dict[str, dict[str, Any]],
        *,
        removed_ids: set[str] | None = None,
        tombstones: dict[str, float] | None = None,
    ) -> dict[str, dict[str, Any]]:
        """Merge two entity maps preserving canonical IDs, latest metadata, and deletions."""
        merged: dict[str, dict[str, Any]] = {}
        key_owner: dict[tuple[str, str], str] = {}

        def _insert(eid: str, rec: dict[str, Any]) -> None:
            if removed_ids and eid in removed_ids:
                return
            if tombstones:
                del_ts = tombstones.get(eid)
                if del_ts is not None and del_ts >= float(rec.get("updated_at") or 0.0):
                    return
            kpair = (str(rec["kind"]), str(rec["key"]))
            existing_eid = merged.get(eid)
            if existing_eid is not None:
                if float(rec.get("updated_at") or 0.0) >= float(existing_eid.get("updated_at") or 0.0):
                    old_kpair = (str(existing_eid["kind"]), str(existing_eid["key"]))
                    if key_owner.get(old_kpair) == eid:
                        key_owner.pop(old_kpair, None)
                    merged[eid] = dict(rec)
                    key_owner[kpair] = eid
                return
            conflict_eid = key_owner.get(kpair)
            if conflict_eid is not None and conflict_eid != eid:
                # Keep canonical ID with earlier created_at; on tie, prefer already-present disk ID
                c_rec = merged[conflict_eid]
                c_ts = float(c_rec.get("created_at") or 0.0)
                r_ts = float(rec.get("created_at") or 0.0)
                if r_ts > 0 and (c_ts <= 0 or r_ts < c_ts):
                    merged.pop(conflict_eid, None)
                    merged[eid] = dict(rec)
                    key_owner[kpair] = eid
                return
            merged[eid] = dict(rec)
            key_owner[kpair] = eid

        for eid, rec in base.items():
            _insert(eid, rec)
        for eid, rec in overlay.items():
            _insert(eid, rec)
        return merged

    @classmethod
    def merge_entries_to_file(
        cls,
        path: str,
        entries: dict[str, dict[str, Any]],
        *,
        tombstones: dict[str, float] | None = None,
    ) -> None:
        """Process-safe locked reload-merge of *entries* (and deletions) into *path* (for async GPFS mirroring)."""
        target = os.path.abspath(os.path.expanduser(path))
        lock_path = f"{target}.lock"
        try:
            with cls._flock_path(lock_path):
                disk, disk_tombs, _ = cls._parse_entities_and_tombstones(target)
                merged_tombs = cls._merge_tombstones(disk_tombs, tombstones)
                merged = cls._merge_maps(disk, entries, tombstones=merged_tombs)
                cls._atomic_write_entities(target, merged, tombstones=merged_tombs)
        except OSError:
            pass

    def _rebuild_index_locked(self) -> None:
        self._key_index.clear()
        for eid, rec in self._by_id.items():
            k = str(rec["kind"])
            raw_key = str(rec["key"])
            self._key_index[(k, raw_key)] = eid
            norm_key = normalize_entity_key(raw_key)
            if norm_key != raw_key and (k, norm_key) not in self._key_index:
                self._key_index[(k, norm_key)] = eid

    def _load(self) -> None:
        sig = self._stat_sig(self.path)
        parsed, tombs, existed = self._parse_entities_and_tombstones(self.path)
        if existed:
            self._by_id = parsed
            self._tombstones = tombs
            self._file_sig = sig
            self._rebuild_index_locked()

    def _refresh_if_changed_locked(self) -> None:
        """Reload from local disk if another process replaced ``self.path``."""
        sig = self._stat_sig(self.path)
        if sig is None:
            if self._file_sig is not None:
                self._by_id = {}
                self._tombstones = {}
                self._file_sig = None
                self._rebuild_index_locked()
            return
        if sig == self._file_sig:
            return
        parsed, tombs, existed = self._parse_entities_and_tombstones(self.path)
        if existed:
            self._by_id = parsed
            self._tombstones = tombs
            self._file_sig = sig
            self._rebuild_index_locked()

    def _reload_merge_locked(self, *, removed_ids: set[str] | None = None) -> None:
        sig = self._stat_sig(self.path)
        disk, disk_tombs, existed = self._parse_entities_and_tombstones(self.path)
        merged_tombs = self._merge_tombstones(disk_tombs, self._tombstones)
        if removed_ids:
            now = time.time()
            for rid in removed_ids:
                merged_tombs[rid] = max(now, merged_tombs.get(rid, 0.0))
        self._tombstones = merged_tombs
        if not existed:
            if removed_ids or merged_tombs:
                self._by_id = self._merge_maps(
                    {}, self._by_id, removed_ids=removed_ids, tombstones=merged_tombs
                )
                self._rebuild_index_locked()
            return
        # When disk exists, it is authoritative for concurrent cross-process mutations
        # and deletions (tombstones prevent stale in-memory entries from resurrecting).
        self._by_id = self._merge_maps(
            disk, self._by_id, removed_ids=removed_ids, tombstones=merged_tombs
        )
        self._file_sig = sig
        self._rebuild_index_locked()

    def _save_locked(self) -> None:
        self._atomic_write_entities(self.path, self._by_id, tombstones=self._tombstones)
        self._file_sig = self._stat_sig(self.path)
        if self._on_persist is not None:
            snapshot = {eid: dict(rec) for eid, rec in self._by_id.items()}
            tombs = dict(self._tombstones)
            try:
                if tombs and hasattr(self._on_persist, "_on_persist_with_tombstones"):
                    self._on_persist._on_persist_with_tombstones(snapshot, tombs)  # type: ignore[attr-defined]
                else:
                    self._on_persist(snapshot)
            except Exception:  # noqa: BLE001
                pass

    def ensure(
        self,
        kind: str,
        key: str,
        *,
        label: str = "",
        block_type: str = "",
        meta: dict[str, Any] | None = None,
    ) -> str:
        """Return existing immutable entity_id for (kind, key) or mint and persist a new one."""
        k = str(kind or "").strip().lower()
        if not _KIND_RE.match(k):
            raise ValueError(f"invalid entity kind: {kind!r}")
        norm_key = normalize_entity_key(str(key or "").strip())
        if not norm_key:
            raise ValueError("entity key must be non-empty")

        now = time.time()
        with self._mu:
            self._refresh_if_changed_locked()
            # Fast read-only hit from memory (zero flock/write I/O when no mutation is needed)
            existing = self._key_index.get((k, norm_key))
            if existing and existing in self._by_id:
                rec = self._by_id[existing]
                needs_update = False
                if label and not rec.get("label"):
                    needs_update = True
                if block_type and not rec.get("block_type"):
                    needs_update = True
                if meta:
                    merged_meta = dict(rec.get("meta") or {})
                    merged_meta.update(meta)
                    if merged_meta != rec.get("meta"):
                        needs_update = True
                if not needs_update:
                    return existing

            with self._flock_path(self._lock_path):
                self._reload_merge_locked()
                existing = self._key_index.get((k, norm_key))
                if existing and existing in self._by_id:
                    rec = self._by_id[existing]
                    dirty = False
                    if label and not rec.get("label"):
                        rec["label"] = label
                        dirty = True
                    if block_type and not rec.get("block_type"):
                        rec["block_type"] = block_type
                        dirty = True
                    if meta:
                        merged = dict(rec.get("meta") or {})
                        merged.update(meta)
                        if merged != rec.get("meta"):
                            rec["meta"] = merged
                            dirty = True
                    if dirty:
                        rec["updated_at"] = now
                        self._save_locked()
                    return existing

                eid = new_entity_id(k)
                self._by_id[eid] = {
                    "entity_id": eid,
                    "kind": k,
                    "key": norm_key,
                    "label": label or norm_key,
                    "block_type": block_type,
                    "meta": dict(meta) if meta else {},
                    "created_at": now,
                    "updated_at": now,
                }
                self._key_index[(k, norm_key)] = eid
                try:
                    self._save_locked()
                except OSError:
                    self._by_id.pop(eid, None)
                    self._rebuild_index_locked()
                    raise
                return eid

    def resolve(self, entity_id: str) -> dict[str, Any] | None:
        """Look up metadata for an immutable entity_id."""
        with self._mu:
            self._refresh_if_changed_locked()
            rec = self._by_id.get(str(entity_id or ""))
            return dict(rec) if rec is not None else None

    def key_to_id(self, kind: str, key: str) -> str | None:
        """Return the immutable entity_id registered for (kind, key), or None."""
        k = str(kind or "").strip().lower()
        raw_key = str(key or "").strip()
        norm_key = normalize_entity_key(raw_key)
        with self._mu:
            self._refresh_if_changed_locked()
            return self._key_index.get((k, norm_key)) or self._key_index.get((k, raw_key))

    def set_label(self, entity_id: str, label: str) -> bool:
        """Update mutable human-readable label while keeping entity_id immutable."""
        target = str(entity_id or "")
        with self._mu:
            with self._flock_path(self._lock_path):
                self._reload_merge_locked()
                rec = self._by_id.get(target)
                if rec is None:
                    return False
                prev_label = rec.get("label")
                prev_updated = rec.get("updated_at")
                rec["label"] = str(label)
                rec["updated_at"] = time.time()
                try:
                    self._save_locked()
                except OSError:
                    rec["label"] = prev_label
                    rec["updated_at"] = prev_updated
                    raise
                return True

    def rebind_key(self, entity_id: str, new_key: str) -> bool:
        """Rebind a renamed key to an existing immutable entity_id."""
        norm_new = normalize_entity_key(str(new_key or "").strip())
        if not norm_new:
            return False
        target = str(entity_id or "")
        with self._mu:
            with self._flock_path(self._lock_path):
                self._reload_merge_locked()
                rec = self._by_id.get(target)
                if rec is None:
                    return False
                kind = str(rec["kind"])
                old_key = str(rec["key"])
                conflict = self._key_index.get((kind, norm_new))
                if conflict is not None and conflict != target:
                    return False
                prev_updated = rec.get("updated_at")
                rec["key"] = norm_new
                rec["updated_at"] = time.time()
                self._rebuild_index_locked()
                try:
                    self._save_locked()
                except OSError:
                    rec["key"] = old_key
                    rec["updated_at"] = prev_updated
                    self._rebuild_index_locked()
                    raise
                return True

    def remove(self, entity_id: str) -> bool:
        """Remove an entity from the registry and record a tombstone to prevent resurrection."""
        target = str(entity_id or "")
        with self._mu:
            with self._flock_path(self._lock_path):
                self._reload_merge_locked()
                rec = self._by_id.pop(target, None)
                if rec is None:
                    return False
                del_ts = max(time.time(), float(rec.get("updated_at") or 0.0) + 1e-6)
                prev_tomb = self._tombstones.get(target)
                self._tombstones[target] = del_ts
                self._rebuild_index_locked()
                try:
                    self._save_locked()
                except OSError:
                    self._by_id[target] = rec
                    if prev_tomb is None:
                        self._tombstones.pop(target, None)
                    else:
                        self._tombstones[target] = prev_tomb
                    self._rebuild_index_locked()
                    raise
                return True

    def list_entities(self, kind: str | None = None) -> list[dict[str, Any]]:
        """List all registered entities (optionally filtered by kind)."""
        want = str(kind).strip().lower() if kind else None
        with self._mu:
            self._refresh_if_changed_locked()
            return [
                dict(rec)
                for rec in self._by_id.values()
                if want is None or rec.get("kind") == want
            ]


def default_local_entity_registry_path(runtime_dir: str | None = None) -> str:
    """Return the canonical host-local ``<runtime_dir>/state/entities.json`` path.

    Shared by ``PtyDaemon``, ``BackendRouter``, ``TmuxBackend``, ``kore-bridge``,
    ``server.py``, and ``koreops`` so hot entity lookups/mutations stay on host-local
    disk and never block on GPFS/NFS ``flock``. Passing ``<runtime_dir>/pty``
    (i.e. ``pty_runtime_dir(...)``) automatically normalizes to ``<runtime_dir>``.
    """
    if runtime_dir:
        base = os.path.abspath(os.path.expanduser(runtime_dir))
    else:
        env_rt = os.environ.get("KORE_RUNTIME_DIR", "").strip()
        if env_rt:
            base = os.path.abspath(os.path.expanduser(env_rt))
        else:
            base = os.path.join(tempfile.gettempdir(), f"kore-{os.getuid()}")
    norm = os.path.normpath(base)
    if os.path.basename(norm) == "pty":
        parent = os.path.dirname(norm)
        if parent and parent != "/":
            norm = parent
    return os.path.join(norm, "state", "entities.json")


default_registry_path = default_local_entity_registry_path


def _read_bytes_bounded(path: str, *, timeout_s: float = 0.25) -> bytes | None:
    """Read *path* in a daemon thread with a strict wall-clock timeout (GPFS stall guard)."""
    result: list[bytes | None] = [None]
    done = threading.Event()

    def _worker() -> None:
        try:
            if os.path.isfile(path):
                with open(path, "rb") as fh:
                    result[0] = fh.read()
        except OSError:
            result[0] = None
        finally:
            done.set()

    th = threading.Thread(target=_worker, daemon=True, name="kore-entity-seed")
    th.start()
    if not done.wait(timeout=max(0.01, float(timeout_s))):
        return None
    return result[0]


class AsyncEntityMirror:
    """Coalescing background daemon thread that mirrors entity snapshots to durable storage."""

    def __init__(self) -> None:
        self._cond = threading.Condition()
        self._pending: dict[str, tuple[dict[str, dict[str, Any]], dict[str, float]]] = {}
        self._stopped = False
        self._thread: threading.Thread | None = None
        self._in_flight = False
        self._gen = 0
        self._done_gen = 0

    def _ensure_started_locked(self) -> None:
        if self._thread is None and not self._stopped:
            self._thread = threading.Thread(
                target=self._run, daemon=True, name="kore-entity-mirror"
            )
            self._thread.start()

    def submit(
        self,
        durable_path: str,
        entries: dict[str, dict[str, Any]],
        *,
        tombstones: dict[str, float] | None = None,
    ) -> None:
        with self._cond:
            if self._stopped:
                return
            prev_tombs = self._pending.get(durable_path, ({}, {}))[1]
            merged_tombs = EntityRegistry._merge_tombstones(prev_tombs, tombstones)
            self._pending[durable_path] = (entries, merged_tombs)
            self._gen += 1
            self._ensure_started_locked()
            self._cond.notify_all()

    def _run(self) -> None:
        while True:
            with self._cond:
                while not self._pending and not self._stopped:
                    self._cond.wait()
                if not self._pending and self._stopped:
                    return
                batch = list(self._pending.items())
                self._pending.clear()
                batch_gen = self._gen
                self._in_flight = True
            for target_path, (entries, tombstones) in batch:
                try:
                    if tombstones:
                        try:
                            EntityRegistry.merge_entries_to_file(
                                target_path, entries, tombstones=tombstones
                            )
                        except TypeError:
                            EntityRegistry.merge_entries_to_file(target_path, entries)
                    else:
                        EntityRegistry.merge_entries_to_file(target_path, entries)
                except Exception:  # noqa: BLE001
                    pass
            with self._cond:
                self._in_flight = False
                self._done_gen = max(self._done_gen, batch_gen)
                self._cond.notify_all()

    def flush(self, timeout: float = 2.0) -> bool:
        deadline = time.monotonic() + max(0.0, float(timeout))
        with self._cond:
            target = self._gen
            while self._done_gen < target or self._in_flight or self._pending:
                rem = deadline - time.monotonic()
                if rem <= 0:
                    return False
                self._cond.wait(timeout=rem)
            return True

    def stop(self, *, flush: bool = True, timeout: float = 2.0) -> None:
        if flush:
            self.flush(timeout=timeout)
        with self._cond:
            self._stopped = True
            self._cond.notify_all()
            th = self._thread
        if th is not None and th.is_alive():
            th.join(timeout=max(0.1, min(1.0, timeout)))


_DEFAULT_ENTITY_MIRROR = AsyncEntityMirror()
atexit.register(_DEFAULT_ENTITY_MIRROR.flush, 1.0)


class _MirrorPersistCallback:
    """Callable passed to ``EntityRegistry.on_persist`` that also propagates tombstones."""

    def __init__(self, durable_path: str, mirror: AsyncEntityMirror) -> None:
        self._durable_path = durable_path
        self._mirror = mirror

    def __call__(self, entries: dict[str, dict[str, Any]]) -> None:
        self._mirror.submit(self._durable_path, entries)

    def _on_persist_with_tombstones(
        self,
        entries: dict[str, dict[str, Any]],
        tombstones: dict[str, float],
    ) -> None:
        self._mirror.submit(self._durable_path, entries, tombstones=tombstones)


def open_local_entity_registry(
    local_path: str,
    *,
    durable_path: str | None = None,
    on_persist: Callable[[dict[str, dict[str, Any]]], None] | None = None,
    mirror: AsyncEntityMirror | None = None,
    seed_timeout_s: float = 0.25,
) -> EntityRegistry:
    """Open a host-local ``EntityRegistry`` with optional bounded cold-start seed & async mirror.

    Hot ``flock`` and atomic write operations stay strictly on *local_path* while
    durable updates coalesce asynchronously to *durable_path* when they differ.
    """
    norm_local = os.path.abspath(os.path.expanduser(local_path))
    EntityRegistry._ensure_parent_dir(norm_local)
    norm_durable = os.path.abspath(os.path.expanduser(durable_path)) if durable_path else ""
    eff_on_persist = on_persist
    if norm_durable and norm_durable != norm_local:
        if not os.path.isfile(norm_local):
            raw = _read_bytes_bounded(norm_durable, timeout_s=seed_timeout_s)
            if raw:
                try:
                    parsed = json.loads(raw.decode("utf-8"))
                    if isinstance(parsed, dict) and isinstance(parsed.get("entities"), dict):
                        with EntityRegistry._flock_path(f"{norm_local}.lock"):
                            if not os.path.isfile(norm_local):
                                tmp = f"{norm_local}.seed.{os.getpid()}.{threading.get_ident()}.{uuid.uuid4().hex[:8]}"
                                fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
                                try:
                                    with os.fdopen(fd, "wb") as fh:
                                        fh.write(raw)
                                    os.replace(tmp, norm_local)
                                    try:
                                        os.chmod(norm_local, 0o600)
                                    except OSError:
                                        pass
                                except OSError:
                                    try:
                                        if os.path.exists(tmp):
                                            os.unlink(tmp)
                                    except OSError:
                                        pass
                            else:
                                # Another process wrote norm_local while we read durable; merge safely.
                                local_ent, local_tombs, _ = EntityRegistry._parse_entities_and_tombstones(norm_local)
                                seed_ent = {
                                    eid: rec
                                    for eid, rec in parsed["entities"].items()
                                    if isinstance(rec, dict) and is_valid_entity_id(eid) and rec.get("kind") and rec.get("key")
                                }
                                raw_seed_tombs = parsed.get("tombstones") if isinstance(parsed.get("tombstones"), dict) else {}
                                merged_tombs = EntityRegistry._merge_tombstones(raw_seed_tombs, local_tombs)
                                merged = EntityRegistry._merge_maps(seed_ent, local_ent, tombstones=merged_tombs)
                                EntityRegistry._atomic_write_entities(norm_local, merged, tombstones=merged_tombs)
                except (ValueError, UnicodeDecodeError, OSError):
                    pass
        if eff_on_persist is None:
            eff_mirror = mirror if mirror is not None else _DEFAULT_ENTITY_MIRROR
            eff_on_persist = _MirrorPersistCallback(norm_durable, eff_mirror)
    return EntityRegistry(norm_local, on_persist=eff_on_persist)


# ------------------------------------------------------------------ Pluggable Block Type Registry


@dataclass(frozen=True)
class BlockTypeSpec:
    """Metadata descriptor for a pluggable Block type."""

    type_id: str
    canonical_id: str
    display_name: str
    capabilities: tuple[str, ...] = ()
    default_view: str = ""
    metadata: dict[str, Any] = field(default_factory=dict)

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


class BlockTypeRegistry:
    """Zero-hardcoded-terminal pluggable Block type registry."""

    def __init__(self) -> None:
        self._mu = threading.Lock()
        self._by_type: dict[str, BlockTypeSpec] = {}
        self._by_canonical: dict[str, BlockTypeSpec] = {}

    def register(self, spec: BlockTypeSpec) -> None:
        tid = spec.type_id.strip().lower()
        cid = spec.canonical_id.strip().lower()
        if not tid or not cid:
            raise ValueError("type_id and canonical_id must be non-empty")
        with self._mu:
            self._by_type[tid] = spec
            self._by_canonical[cid] = spec

    def unregister(self, type_id: str) -> bool:
        tid = str(type_id or "").strip().lower()
        with self._mu:
            spec = self._by_type.pop(tid, None)
            if spec is None:
                return False
            self._by_canonical.pop(spec.canonical_id.strip().lower(), None)
            return True

    def get(self, type_id_or_canonical: str) -> BlockTypeSpec | None:
        key = str(type_id_or_canonical or "").strip().lower()
        with self._mu:
            return self._by_type.get(key) or self._by_canonical.get(key)

    def has(self, type_id_or_canonical: str) -> bool:
        return self.get(type_id_or_canonical) is not None

    def list_types(self) -> list[BlockTypeSpec]:
        with self._mu:
            return list(self._by_type.values())


def build_default_block_registry() -> BlockTypeRegistry:
    """Create a BlockTypeRegistry seeded with Kore's built-in rich Block types."""
    reg = BlockTypeRegistry()
    builtins = (
        BlockTypeSpec(
            type_id="terminal",
            canonical_id="com.kore.terminal",
            display_name="Terminal",
            capabilities=("pty", "stream", "resize", "osc7501", "osc7577", "undo_close"),
            default_view="terminal",
            metadata={"flavor": "com.kore.terminal.shell"},
        ),
        BlockTypeSpec(
            type_id="chat",
            canonical_id="com.kore.chat",
            display_name="Structured Chat",
            capabilities=("stream", "composer", "steer", "permissions"),
            default_view="chat",
        ),
        BlockTypeSpec(
            type_id="files",
            canonical_id="com.kore.files",
            display_name="Files",
            capabilities=("browse", "read", "write", "upload"),
            default_view="files",
        ),
        BlockTypeSpec(
            type_id="browser",
            canonical_id="com.kore.browser",
            display_name="Web Preview",
            capabilities=("proxy", "ports", "iframe"),
            default_view="browser",
        ),
        BlockTypeSpec(
            type_id="tunnel",
            canonical_id="com.kore.tunnel",
            display_name="Port Tunnel",
            capabilities=("forward_local", "forward_remote", "ssh_agent"),
            default_view="tunnel",
        ),
        BlockTypeSpec(
            type_id="fs",
            canonical_id="com.kore.fs",
            display_name="File Transfer",
            capabilities=("atomic_cp", "upload", "quota"),
            default_view="fs",
        ),
        BlockTypeSpec(
            type_id="audio",
            canonical_id="com.kore.audio",
            display_name="Remote Audio",
            capabilities=("pcm16k_mono", "pcm48k_stereo"),
            default_view="audio",
        ),
    )
    for spec in builtins:
        reg.register(spec)
    return reg


DEFAULT_BLOCK_REGISTRY = build_default_block_registry()
