"""Immutable UUID entity IDs and pluggable Block Type registry (REX-01).

100% Python stdlib only. Decouples session/window/block/node identity from
mutable human-readable labels and keeps server core free of hardcoded terminal
assumptions via a pluggable BlockTypeRegistry.
"""

from __future__ import annotations

import json
import os
import re
import threading
import time
import uuid
from dataclasses import asdict, dataclass, field
from typing import Any

ENTITY_KINDS: tuple[str, ...] = ("session", "window", "block", "node", "tunnel")
_KIND_RE = re.compile(r"^[a-z][a-z0-9_-]{0,31}$")
_ID_BODY_RE = re.compile(r"^[0-9a-f]{12,36}$")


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
    reads, and persisted atomically (mode 0600) only when mutated.
    """

    def __init__(self, path: str) -> None:
        self.path = os.path.abspath(os.path.expanduser(path))
        self._mu = threading.Lock()
        self._by_id: dict[str, dict[str, Any]] = {}
        self._key_index: dict[tuple[str, str], str] = {}
        self._load()

    def _load(self) -> None:
        if not os.path.isfile(self.path):
            return
        try:
            with open(self.path, "r", encoding="utf-8") as fh:
                data = json.load(fh)
        except (OSError, ValueError):
            return
        if not isinstance(data, dict):
            return
        entities = data.get("entities")
        if not isinstance(entities, dict):
            return
        for eid, rec in entities.items():
            if not isinstance(rec, dict) or not is_valid_entity_id(eid):
                continue
            kind = str(rec.get("kind") or "")
            key = str(rec.get("key") or "")
            if not kind or not key:
                continue
            entry = {
                "entity_id": eid,
                "kind": kind,
                "key": key,
                "label": str(rec.get("label") or key),
                "block_type": str(rec.get("block_type") or ""),
                "meta": dict(rec.get("meta") or {}) if isinstance(rec.get("meta"), dict) else {},
                "created_at": float(rec.get("created_at") or 0.0),
                "updated_at": float(rec.get("updated_at") or 0.0),
            }
            self._by_id[eid] = entry
            self._key_index[(kind, key)] = eid

    def _save_locked(self) -> None:
        parent = os.path.dirname(self.path)
        if parent:
            os.makedirs(parent, mode=0o700, exist_ok=True)
            try:
                os.chmod(parent, 0o700)
            except OSError:
                pass
        tmp = f"{self.path}.tmp.{os.getpid()}.{threading.get_ident()}"
        payload = {"version": 1, "entities": self._by_id}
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
            os.replace(tmp, self.path)
            try:
                os.chmod(self.path, 0o600)
            except OSError:
                pass
        except OSError:
            try:
                if os.path.exists(tmp):
                    os.unlink(tmp)
            except OSError:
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
        norm_key = str(key or "").strip()
        if not norm_key:
            raise ValueError("entity key must be non-empty")

        now = time.time()
        with self._mu:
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
            self._save_locked()
            return eid

    def resolve(self, entity_id: str) -> dict[str, Any] | None:
        """Look up metadata for an immutable entity_id."""
        with self._mu:
            rec = self._by_id.get(str(entity_id or ""))
            return dict(rec) if rec is not None else None

    def key_to_id(self, kind: str, key: str) -> str | None:
        """Return the immutable entity_id registered for (kind, key), or None."""
        k = str(kind or "").strip().lower()
        norm_key = str(key or "").strip()
        with self._mu:
            return self._key_index.get((k, norm_key))

    def set_label(self, entity_id: str, label: str) -> bool:
        """Update mutable human-readable label while keeping entity_id immutable."""
        with self._mu:
            rec = self._by_id.get(str(entity_id or ""))
            if rec is None:
                return False
            rec["label"] = str(label)
            rec["updated_at"] = time.time()
            self._save_locked()
            return True

    def rebind_key(self, entity_id: str, new_key: str) -> bool:
        """Rebind a renamed key to an existing immutable entity_id."""
        norm_new = str(new_key or "").strip()
        if not norm_new:
            return False
        with self._mu:
            rec = self._by_id.get(str(entity_id or ""))
            if rec is None:
                return False
            kind = str(rec["kind"])
            old_key = str(rec["key"])
            conflict = self._key_index.get((kind, norm_new))
            if conflict is not None and conflict != entity_id:
                return False
            self._key_index.pop((kind, old_key), None)
            rec["key"] = norm_new
            rec["updated_at"] = time.time()
            self._key_index[(kind, norm_new)] = entity_id
            self._save_locked()
            return True

    def remove(self, entity_id: str) -> bool:
        """Remove an entity from the registry."""
        with self._mu:
            rec = self._by_id.pop(str(entity_id or ""), None)
            if rec is None:
                return False
            self._key_index.pop((str(rec["kind"]), str(rec["key"])), None)
            self._save_locked()
            return True

    def list_entities(self, kind: str | None = None) -> list[dict[str, Any]]:
        """List all registered entities (optionally filtered by kind)."""
        want = str(kind).strip().lower() if kind else None
        with self._mu:
            return [
                dict(rec)
                for rec in self._by_id.values()
                if want is None or rec.get("kind") == want
            ]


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
