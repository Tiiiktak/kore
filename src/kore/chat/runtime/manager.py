"""Per-node StructuredSessionManager for ACP, Claude stream-json, and Codex app-server sessions.

Persists session metadata (``<id>.meta.json``) and append-only normalized
``ChatEvent`` v1 logs (``<id>.events.jsonl``) strictly inside host-local
``KORE_RUNTIME_DIR/structured`` (default ``/tmp/kore-<uid>/structured``),
never touching ``$HOME/.kore`` or shared network filesystems.
"""
from __future__ import annotations

import collections
import hashlib
import inspect
import json
import os
import re
import shlex
import shutil
import signal
import tempfile
import threading
import time
import uuid
from typing import Any, Callable

from ..events import PROTOCOL_VERSION, make_event
from .acp import AcpError, AcpSession
from .claude_stream import ClaudeStreamError, ClaudeStreamSession
from .codex_app_server import CodexAppServerError, CodexAppServerSession


class SessionNotFoundError(KeyError):
    """Raised when a requested structured session does not exist."""


class OwnershipConflictError(RuntimeError):
    """Raised when two live writers attempt to own the same provider conversation."""


_SAFE_ID_RE = re.compile(r"[^A-Za-z0-9._-]+")


def default_runtime_dir() -> str:
    """Return host-local structured runtime directory (never under ``$HOME``)."""
    base = os.environ.get("KORE_RUNTIME_DIR") or os.path.join(
        tempfile.gettempdir(), f"kore-{os.getuid()}"
    )
    return os.path.join(base, "structured")


def _safe_id(name: str) -> str:
    """Convert an arbitrary session name into a collision-resistant filename stem."""
    cleaned = _SAFE_ID_RE.sub("_", name.strip()).strip("._")
    if not cleaned:
        cleaned = "session"
    if cleaned == name and len(cleaned) <= 64:
        return cleaned
    digest = hashlib.sha1(name.encode("utf-8", "replace")).hexdigest()[:10]
    return f"{cleaned[:48]}-{digest}"


def _canonical_provider(provider: str) -> str:
    p = (provider or "").strip().lower()
    if p in ("agy", "antigravity", "antigravity-cli"):
        return "antigravity"
    if p == "acp":
        return "acp"
    if p in ("claude", "claude-code", "claude_code"):
        return "claude"
    if p in ("codex", "codex-cli", "codex_cli", "codex-app-server", "codex_app_server", "ducx"):
        return "codex"
    raise ValueError(f"unsupported structured runtime provider: {provider!r}")


def detect_capabilities(
    *,
    agy_bin: str = "agy",
    claude_bin: str = "claude",
    codex_bin: str = "codex",
) -> dict[str, Any]:
    """Detect structured runtime CLI availability on PATH without spawning subprocesses."""
    agy_path = shutil.which(agy_bin) or ""
    claude_path = shutil.which(claude_bin) or ""
    codex_path = shutil.which(codex_bin) or ""
    return {
        "antigravity": {
            "available": bool(agy_path),
            "structured": bool(agy_path),
            "binary": agy_path,
            "protocol": "acp",
        },
        "claude": {
            "available": bool(claude_path),
            "structured": bool(claude_path),
            "binary": claude_path,
            "protocol": "stream-json",
        },
        "codex": {
            "available": bool(codex_path),
            "structured": bool(codex_path),
            "binary": codex_path,
            "protocol": "app-server",
        },
    }


def _extract_context_pct_from_usage(ev: dict[str, Any]) -> int | None:
    if ev.get("type") != "usage":
        return None
    cp = ev.get("context_pct")
    if isinstance(cp, (int, float)) and not isinstance(cp, bool):
        return int(round(cp))
    used = ev.get("used")
    size = ev.get("size")
    if (
        isinstance(used, (int, float))
        and not isinstance(used, bool)
        and isinstance(size, (int, float))
        and not isinstance(size, bool)
        and used > 0
        and size > 0
    ):
        return round(used * 100 / size)
    return None


def _latest_context_pct(events: Any) -> int | None:
    latest: int | None = None
    for ev in events:
        if isinstance(ev, dict):
            pct = _extract_context_pct_from_usage(ev)
            if pct is not None:
                latest = pct
    return latest


def _pid_alive(pid: int) -> bool:
    if not isinstance(pid, int) or pid <= 0:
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


def _atomic_write_json(path: str, data: dict[str, Any]) -> None:
    parent = os.path.dirname(path)
    os.makedirs(parent, exist_ok=True)
    tmp = f"{path}.tmp.{os.getpid()}.{threading.get_ident()}"
    payload = json.dumps(data, indent=2, sort_keys=True, ensure_ascii=False) + "\n"
    with open(tmp, "w", encoding="utf-8") as fh:
        fh.write(payload)
        fh.flush()
    os.replace(tmp, path)


def _invoke_cmd_factory(factory: Callable[..., list[str]], **kwargs: Any) -> list[str]:
    """Call an injectable command factory, passing only keyword arguments it accepts."""
    try:
        sig = inspect.signature(factory)
    except (TypeError, ValueError):
        return list(factory(**kwargs))

    params = sig.parameters
    if any(p.kind == inspect.Parameter.VAR_KEYWORD for p in params.values()):
        return list(factory(**kwargs))
    accepted = {k: v for k, v in kwargs.items() if k in params}
    return list(factory(**accepted))


class _LiveRecord:
    """In-memory handle for an active structured session."""

    def __init__(
        self,
        *,
        session_id: str,
        name: str,
        provider: str,
        runtime: AcpSession | ClaudeStreamSession | CodexAppServerSession,
        meta: dict[str, Any],
        events_path: str,
        meta_path: str,
        ring_size: int = 1000,
        initial_seq: int = 0,
    ) -> None:
        self.id = session_id
        self.name = name
        self.provider = provider
        self.runtime = runtime
        self.meta = meta
        self.events_path = events_path
        self.meta_path = meta_path
        self.lock = threading.Lock()
        self.ring: collections.deque[dict[str, Any]] = collections.deque(maxlen=ring_size)
        self.ring_complete = initial_seq == 0
        self.seq = initial_seq
        self.turn_done = threading.Event()
        self.turn_done.set()
        self.last_turn_result: dict[str, Any] | None = None
        self.last_turn_error: Exception | None = None


class StructuredSessionManager:
    """Per-node persistent manager for structured agent sessions (ACP, Claude stream-json, Codex app-server)."""

    def __init__(
        self,
        runtime_dir: str | None = None,
        *,
        acp_cmd_factory: Callable[..., list[str]] | None = None,
        claude_cmd_factory: Callable[..., list[str]] | None = None,
        codex_cmd_factory: Callable[..., list[str]] | None = None,
        memory_ring_size: int = 1000,
        acp_init_timeout: float = 15.0,
        codex_init_timeout: float | None = None,
        prompt_timeout: float = 600.0,
    ) -> None:
        self.runtime_dir = os.path.abspath(runtime_dir or default_runtime_dir())
        self.locks_dir = os.path.join(self.runtime_dir, "locks")
        os.makedirs(self.runtime_dir, exist_ok=True)
        os.makedirs(self.locks_dir, exist_ok=True)

        self._acp_cmd_factory = acp_cmd_factory
        self._claude_cmd_factory = claude_cmd_factory
        self._codex_cmd_factory = codex_cmd_factory
        self._ring_size = max(50, int(memory_ring_size))
        self._acp_init_timeout = float(acp_init_timeout)
        if codex_init_timeout is None:
            raw_cit = (os.environ.get("KORE_CODEX_INIT_TIMEOUT") or "").strip()
            try:
                codex_init_timeout = float(raw_cit) if raw_cit else 45.0
            except ValueError:
                codex_init_timeout = 45.0
        self._codex_init_timeout = max(5.0, float(codex_init_timeout))
        self._prompt_timeout = float(prompt_timeout)
        self._manager_id = uuid.uuid4().hex

        self._lock = threading.RLock()
        self._live: dict[str, _LiveRecord] = {}
        self._subscribers: dict[str, list[Callable[[dict[str, Any]], None]]] = {}

    def detect_capabilities(
        self,
        *,
        agy_bin: str = "agy",
        claude_bin: str = "claude",
        codex_bin: str = "codex",
    ) -> dict[str, Any]:
        """Report structured runtime CLI availability for all supported providers."""
        return detect_capabilities(agy_bin=agy_bin, claude_bin=claude_bin, codex_bin=codex_bin)

    # -- Path helpers -----------------------------------------------------------

    def _meta_path(self, safe_id: str) -> str:
        return os.path.join(self.runtime_dir, f"{safe_id}.meta.json")

    def _events_path(self, safe_id: str) -> str:
        return os.path.join(self.runtime_dir, f"{safe_id}.events.jsonl")

    def _lock_path(self, provider: str, provider_session_id: str) -> str:
        key = _safe_id(f"{provider}--{provider_session_id}")
        return os.path.join(self.locks_dir, f"{key}.lock.json")

    # -- Exclusive ownership locks ---------------------------------------------

    def _acquire_owner_lock(
        self,
        session_name: str,
        provider: str,
        provider_session_id: str,
    ) -> dict[str, Any]:
        if not provider_session_id:
            return {}
        owner = f"structured:{session_name}"
        lock_file = self._lock_path(provider, provider_session_id)
        now = round(time.time(), 3)
        payload = {
            "owner": owner,
            "session_name": session_name,
            "provider": provider,
            "provider_session_id": provider_session_id,
            "pid": os.getpid(),
            "manager_id": self._manager_id,
            "acquired_at": now,
        }

        with self._lock:
            # Fast in-memory check against other live sessions in this manager.
            for other_name, rec in self._live.items():
                if (
                    other_name != session_name
                    and rec.provider == provider
                    and rec.meta.get("provider_session_id") == provider_session_id
                    and rec.meta.get("state") != "ended"
                ):
                    raise OwnershipConflictError(
                        f"conversation {provider}:{provider_session_id} is already owned by active session {other_name!r}"
                    )

            # Host-local filesystem lock check (covers multiple managers/processes).
            if os.path.isfile(lock_file):
                existing = self._read_json_safe(lock_file)
                if existing:
                    ex_owner = existing.get("owner")
                    ex_pid = existing.get("pid")
                    ex_mgr = existing.get("manager_id")
                    same_owner = ex_owner == owner and ex_mgr == self._manager_id
                    if not same_owner:
                        if ex_mgr == self._manager_id:
                            # Owned by another session in this manager — check if still live.
                            ex_name = str(existing.get("session_name") or "")
                            if ex_name in self._live and self._live[ex_name].meta.get("state") != "ended":
                                raise OwnershipConflictError(
                                    f"conversation {provider}:{provider_session_id} is already owned by {ex_owner}"
                                )
                        elif _pid_alive(ex_pid):
                            raise OwnershipConflictError(
                                f"conversation {provider}:{provider_session_id} is already owned by {ex_owner} (pid {ex_pid})"
                            )
                try:
                    os.unlink(lock_file)
                except OSError:
                    pass

            _atomic_write_json(lock_file, payload)
        return payload

    def _release_owner_lock(
        self,
        session_name: str,
        provider: str,
        provider_session_id: str,
    ) -> bool:
        if not provider_session_id:
            return False
        lock_file = self._lock_path(provider, provider_session_id)
        owner = f"structured:{session_name}"
        with self._lock:
            if not os.path.isfile(lock_file):
                return False
            existing = self._read_json_safe(lock_file)
            if existing and existing.get("owner") not in (owner, None):
                return False
            try:
                os.unlink(lock_file)
                return True
            except OSError:
                return False

    # -- Persistence helpers ----------------------------------------------------

    @staticmethod
    def _read_json_safe(path: str) -> dict[str, Any] | None:
        try:
            with open(path, "r", encoding="utf-8") as fh:
                data = json.load(fh)
            return data if isinstance(data, dict) else None
        except (OSError, json.JSONDecodeError):
            return None

    def _load_meta_by_name(self, name: str) -> dict[str, Any] | None:
        direct = self._read_json_safe(self._meta_path(_safe_id(name)))
        if direct and direct.get("name") == name:
            return direct
        try:
            for fname in os.listdir(self.runtime_dir):
                if not fname.endswith(".meta.json"):
                    continue
                meta = self._read_json_safe(os.path.join(self.runtime_dir, fname))
                if meta and meta.get("name") == name:
                    return meta
        except OSError:
            pass
        return None

    @staticmethod
    def _last_seq_from_jsonl(events_path: str) -> int:
        if not os.path.isfile(events_path):
            return 0
        last_seq = 0
        try:
            with open(events_path, "r", encoding="utf-8", errors="replace") as fh:
                for line in fh:
                    line = line.strip()
                    if not line:
                        continue
                    try:
                        obj = json.loads(line)
                        seq = obj.get("seq")
                        if isinstance(seq, int) and seq > last_seq:
                            last_seq = seq
                    except json.JSONDecodeError:
                        continue
        except OSError:
            pass
        return last_seq

    def _persist_meta(self, rec: _LiveRecord) -> None:
        rec.meta["updated_at"] = round(time.time(), 3)
        _atomic_write_json(rec.meta_path, rec.meta)

    def _record_and_broadcast(self, rec: _LiveRecord, ev: dict[str, Any]) -> dict[str, Any]:
        """Assign monotonic seq, persist to JSONL, update state, and fan out to subscribers."""
        ev_copy = dict(ev)
        ev_type = ev_copy.get("type", "")
        meta_dirty = False
        new_provider_sid = ""
        signal_turn_done = False

        with rec.lock:
            rec.seq += 1
            ev_copy["v"] = PROTOCOL_VERSION
            ev_copy["seq"] = rec.seq
            ev_copy["session_id"] = rec.name
            ev_copy["provider"] = rec.provider

            rec.ring.append(ev_copy)
            line = json.dumps(ev_copy, separators=(",", ":"), ensure_ascii=False) + "\n"
            with open(rec.events_path, "a", encoding="utf-8") as fh:
                fh.write(line)
                fh.flush()

            # Update session state from normalized events.
            cur_state = rec.meta.get("state", "idle")
            if (
                ev_type == "permission_request"
                or (ev_type == "question" and ev_copy.get("request_id") and not ev_copy.get("answered"))
                or (ev_type == "plan_review" and ev_copy.get("request_id") and ev_copy.get("status") == "pending")
            ):
                if cur_state != "waiting":
                    rec.meta["state"] = "waiting"
                    meta_dirty = True
            elif ev_type == "turn_end":
                if cur_state != "ended":
                    rec.meta["state"] = "idle"
                    meta_dirty = True
                signal_turn_done = True
            elif ev_type == "error":
                if cur_state != "ended":
                    rec.meta["state"] = "idle"
                    meta_dirty = True
                signal_turn_done = True
            elif ev_type == "usage":
                pct = _extract_context_pct_from_usage(ev_copy)
                if pct is not None and pct != rec.meta.get("context_pct"):
                    rec.meta["context_pct"] = pct
                    meta_dirty = True
            elif ev_type == "status":
                st = ev_copy.get("state")
                if st in ("idle", "busy", "waiting", "ended") and st != cur_state:
                    rec.meta["state"] = st
                    meta_dirty = True
                    if st in ("idle", "ended"):
                        signal_turn_done = True
                psid = ev_copy.get("provider_session_id")
                if isinstance(psid, str) and psid and psid != rec.meta.get("provider_session_id"):
                    rec.meta["provider_session_id"] = psid
                    new_provider_sid = psid
                    meta_dirty = True
                for mkey in ("model", "effort", "service_tier", "runtime_mode", "interaction_mode"):
                    mval = ev_copy.get(mkey)
                    if isinstance(mval, str) and mval and mval != rec.meta.get(mkey):
                        rec.meta[mkey] = mval
                        meta_dirty = True
                cp = ev_copy.get("context_pct")
                if isinstance(cp, (int, float)) and not isinstance(cp, bool):
                    cp_int = int(round(cp))
                    if cp_int != rec.meta.get("context_pct"):
                        rec.meta["context_pct"] = cp_int
                        meta_dirty = True
                if isinstance(rec.runtime, ClaudeStreamSession) and rec.runtime.model:
                    rec.meta["capabilities"] = rec.runtime.capabilities
                    meta_dirty = True

            if meta_dirty:
                self._persist_meta(rec)

        if new_provider_sid:
            try:
                lock_info = self._acquire_owner_lock(rec.name, rec.provider, new_provider_sid)
                with rec.lock:
                    rec.meta["owner_lock"] = lock_info
                    self._persist_meta(rec)
            except OwnershipConflictError:
                pass

        with self._lock:
            subs = list(self._subscribers.get(rec.name, ()))
        for cb in subs:
            try:
                cb(ev_copy)
            except Exception:
                pass
        if signal_turn_done:
            rec.turn_done.set()
        return ev_copy

    # -- Public session lifecycle API ------------------------------------------

    def create_session(
        self,
        name: str,
        provider: str,
        cwd: str,
        *,
        role: str = "",
        resume_id: str = "",
        fork_from: str = "",
        fork: bool = False,
        command: list[str] | None = None,
        permission_mode: str = "",
        runtime_mode: str = "",
        interaction_mode: str = "default",
        additional_dirs: list[str] | None = None,
        model: str = "",
        effort: str = "",
        service_tier: str = "",
        approval_policy: str = "",
        sandbox: str = "",
        binary: str = "",
        extra_args: list[str] | None = None,
        env: dict[str, str] | None = None,
        profile_id: str = "",
    ) -> dict[str, Any]:
        """Create and start a structured session (``antigravity``/``agy``, ``acp``, ``claude``, or ``codex``)."""
        if not name or not name.strip():
            raise ValueError("session name must be non-empty")
        canon = _canonical_provider(provider)
        abs_cwd = os.path.abspath(cwd)

        with self._lock:
            existing = self._live.get(name)
            if existing is not None and existing.meta.get("state") != "ended":
                raise ValueError(f"structured session {name!r} is already running")

        # Enforce exclusive write ownership before launching when resuming.
        is_fork = bool(fork_from or fork)
        pre_lock_sid = resume_id if (resume_id and not is_fork) else ""
        owner_lock: dict[str, Any] = {}
        if pre_lock_sid:
            owner_lock = self._acquire_owner_lock(name, canon, pre_lock_sid)

        sid = _safe_id(name)
        meta_path = self._meta_path(sid)
        events_path = self._events_path(sid)
        initial_seq = self._last_seq_from_jsonl(events_path)
        now = round(time.time(), 3)

        clean_extra = [str(a) for a in (extra_args or []) if str(a)]
        clean_env = {str(k): str(v) for k, v in (env or {}).items() if str(k)} if isinstance(env, dict) else {}
        eff_interaction = (interaction_mode or "default").strip().lower()
        if eff_interaction not in ("default", "plan"):
            eff_interaction = "default"
        eff_runtime_mode = (runtime_mode or permission_mode or "").strip()

        meta: dict[str, Any] = {
            "id": sid,
            "name": name,
            "provider": canon,
            "runtime": "structured",
            "cwd": abs_cwd,
            "role": role,
            "provider_session_id": resume_id or "",
            "state": "idle",
            "owner_pid": os.getpid(),
            "profile_id": (profile_id or "").strip(),
            "permission_mode": (permission_mode or "").strip(),
            "runtime_mode": eff_runtime_mode,
            "interaction_mode": eff_interaction,
            "model": (model or "").strip(),
            "effort": (effort or "").strip(),
            "service_tier": (service_tier or "").strip(),
            "sandbox": (sandbox or "").strip(),
            "available_modes": [],
            "available_models": [],
            "binary": (binary or "").strip(),
            "extra_args": list(clean_extra),
            "env": dict(clean_env),
            "created_at": now,
            "updated_at": now,
            "capabilities": {},
            "owner_lock": owner_lock or None,
        }

        # Holder so the event callback binds to the record once created.
        rec_holder: list[_LiveRecord] = []

        def _on_runtime_event(ev: dict[str, Any]) -> None:
            if rec_holder:
                self._record_and_broadcast(rec_holder[0], ev)

        merged_env: dict[str, str] | None = None
        if clean_env:
            merged_env = {**os.environ, **clean_env}

        runtime: AcpSession | ClaudeStreamSession | CodexAppServerSession
        try:
            if canon in ("antigravity", "acp"):
                if command is not None:
                    cmd: list[str] | None = list(command)
                elif canon == "acp":
                    if binary:
                        cmd = [binary, *clean_extra] if clean_extra else [binary, "acp"]
                    elif clean_extra:
                        cmd = list(clean_extra)
                    elif self._acp_cmd_factory is not None:
                        cmd = _invoke_cmd_factory(
                            self._acp_cmd_factory,
                            cwd=abs_cwd,
                            name=name,
                            provider=canon,
                            resume_id=resume_id,
                            fork_from=fork_from,
                        )
                    else:
                        if shutil.which("acp") is None:
                            raise ValueError(
                                "ACP structured runtime requires --binary or a configured profile binary (e.g. agy)"
                            )
                        cmd = ["acp"]
                else:
                    if binary or clean_extra:
                        cmd = [binary or "agy", "acp", "--stdio", *clean_extra]
                    elif self._acp_cmd_factory is not None:
                        cmd = _invoke_cmd_factory(
                            self._acp_cmd_factory,
                            cwd=abs_cwd,
                            name=name,
                            provider=canon,
                            resume_id=resume_id,
                            fork_from=fork_from,
                        )
                    else:
                        cmd = ["agy", "acp", "--stdio"]
                runtime = AcpSession(
                    abs_cwd,
                    command=cmd,
                    binary=binary,
                    args=clean_extra or None,
                    env=merged_env,
                    provider=canon,
                    runtime_mode=eff_runtime_mode,
                    interaction_mode=eff_interaction,
                    model=model,
                    on_event=_on_runtime_event,
                    init_timeout=self._acp_init_timeout,
                )
                rec = _LiveRecord(
                    session_id=sid,
                    name=name,
                    provider=canon,
                    runtime=runtime,
                    meta=meta,
                    events_path=events_path,
                    meta_path=meta_path,
                    ring_size=self._ring_size,
                    initial_seq=initial_seq,
                )
                rec_holder.append(rec)
                started = runtime.start(
                    resume_id=resume_id,
                    fork_from=fork_from,
                    additional_dirs=additional_dirs,
                )
                meta["provider_session_id"] = started.get("session_id") or resume_id or ""
                meta["capabilities"] = started.get("capabilities") or {}
                meta["available_modes"] = list(started.get("available_modes") or [])
                meta["available_models"] = runtime.list_models()
                if runtime.current_model_id:
                    meta["model"] = runtime.current_model_id
                if runtime.runtime_mode:
                    meta["runtime_mode"] = runtime.runtime_mode
                meta["interaction_mode"] = runtime.interaction_mode
            elif canon == "codex":
                eff_approval = approval_policy or permission_mode
                if command is not None:
                    cmd = list(command)
                elif clean_extra:
                    cmd = [binary or "codex", "app-server", *clean_extra]
                elif self._codex_cmd_factory is not None:
                    cmd = _invoke_cmd_factory(
                        self._codex_cmd_factory,
                        cwd=abs_cwd,
                        name=name,
                        resume_id=resume_id,
                        fork_from=fork_from,
                        model=model,
                        effort=effort,
                        approval_policy=eff_approval,
                        runtime_mode=runtime_mode,
                        interaction_mode=eff_interaction,
                        sandbox=sandbox,
                    )
                else:
                    cmd = None
                runtime = CodexAppServerSession(
                    abs_cwd,
                    command=cmd,
                    codex_bin=binary or "codex",
                    extra_args=clean_extra or None,
                    env=merged_env,
                    model=model,
                    effort=effort,
                    service_tier=service_tier,
                    approval_policy=eff_approval,
                    runtime_mode=runtime_mode,
                    interaction_mode=eff_interaction,
                    sandbox=sandbox,
                    provider=canon,
                    on_event=_on_runtime_event,
                    init_timeout=self._codex_init_timeout,
                )
                rec = _LiveRecord(
                    session_id=sid,
                    name=name,
                    provider=canon,
                    runtime=runtime,
                    meta=meta,
                    events_path=events_path,
                    meta_path=meta_path,
                    ring_size=self._ring_size,
                    initial_seq=initial_seq,
                )
                rec_holder.append(rec)
                started = runtime.start(
                    resume_id=resume_id,
                    fork_from=fork_from,
                )
                meta["provider_session_id"] = started.get("session_id") or resume_id or ""
                meta["capabilities"] = started.get("capabilities") or {}
                if runtime.model:
                    meta["model"] = runtime.model
                meta["runtime_mode"] = runtime.runtime_mode or eff_runtime_mode
                meta["interaction_mode"] = runtime.interaction_mode
            else:
                target_resume = fork_from or resume_id
                cmd = list(command) if command is not None else (
                    _invoke_cmd_factory(
                        self._claude_cmd_factory,
                        cwd=abs_cwd,
                        name=name,
                        resume_id=target_resume,
                        fork_from=fork_from,
                        fork_session=is_fork,
                        permission_mode=permission_mode,
                        runtime_mode=runtime_mode,
                        interaction_mode=eff_interaction,
                        model=model,
                        effort=effort,
                    )
                    if self._claude_cmd_factory is not None
                    else None
                )
                runtime = ClaudeStreamSession(
                    abs_cwd,
                    binary=binary or "claude",
                    command=cmd,
                    env=merged_env,
                    resume_id=target_resume,
                    fork_session=is_fork,
                    permission_mode=permission_mode,
                    runtime_mode=runtime_mode,
                    interaction_mode=eff_interaction,
                    model=model,
                    effort=effort,
                    service_tier=service_tier,
                    additional_dirs=additional_dirs,
                    extra_args=clean_extra or None,
                    include_partial_messages=(cmd is None),
                    provider=canon,
                    on_event=_on_runtime_event,
                )
                rec = _LiveRecord(
                    session_id=sid,
                    name=name,
                    provider=canon,
                    runtime=runtime,
                    meta=meta,
                    events_path=events_path,
                    meta_path=meta_path,
                    ring_size=self._ring_size,
                    initial_seq=initial_seq,
                )
                rec_holder.append(rec)
                runtime.start()
                meta["capabilities"] = runtime.capabilities
                meta["available_models"] = runtime.list_models()
                meta["runtime_mode"] = runtime.runtime_mode
                meta["interaction_mode"] = runtime.interaction_mode
                if is_fork:
                    meta["provider_session_id"] = ""

            # Record live child subprocess PID so cross-process stop can terminate orphans cleanly.
            meta["child_pid"] = runtime.pid

            # Acquire ownership lock on the concrete provider_session_id if discovered.
            actual_psid = meta.get("provider_session_id") or ""
            if actual_psid and actual_psid != pre_lock_sid:
                owner_lock = self._acquire_owner_lock(name, canon, actual_psid)
                meta["owner_lock"] = owner_lock

            with self._lock:
                self._live[name] = rec
            with rec.lock:
                self._persist_meta(rec)

            return dict(meta)
        except Exception:
            if pre_lock_sid:
                self._release_owner_lock(name, canon, pre_lock_sid)
            if rec_holder:
                try:
                    rec_holder[0].runtime.close()
                except Exception:
                    pass
            raise

    @staticmethod
    def _persisted_state(meta: dict[str, Any]) -> str:
        """Resolve state for a session not in this process's ``_live`` table.

        When another live process on the same host (e.g. ``write-agent`` while
        ``read-agent`` inspects) owns the session, preserve its persisted live
        state as long as ``owner_pid`` is alive.
        """
        st = str(meta.get("state") or "ended")
        if st == "ended":
            return "ended"
        owner_pid = meta.get("owner_pid")
        if isinstance(owner_pid, int) and owner_pid != os.getpid() and _pid_alive(owner_pid):
            return st
        return "ended"

    def list_sessions(self, *, include_ended: bool = True) -> list[dict[str, Any]]:
        """List structured sessions on this node (`include_ended=False` returns active only)."""
        by_name: dict[str, dict[str, Any]] = {}

        try:
            for fname in os.listdir(self.runtime_dir):
                if not fname.endswith(".meta.json"):
                    continue
                meta = self._read_json_safe(os.path.join(self.runtime_dir, fname))
                if not meta or not meta.get("name"):
                    continue
                m = dict(meta)
                m["state"] = self._persisted_state(m)
                by_name[m["name"]] = m
        except OSError:
            pass

        with self._lock:
            for name, rec in self._live.items():
                with rec.lock:
                    m = dict(rec.meta)
                    if not rec.runtime.alive and m.get("state") != "ended":
                        m["state"] = "ended"
                by_name[name] = m

        items = list(by_name.values())
        if not include_ended:
            items = [m for m in items if str(m.get("state") or "ended").lower() != "ended"]
        return sorted(items, key=lambda x: float(x.get("updated_at") or 0.0), reverse=True)

    def get_session(self, name: str) -> dict[str, Any] | None:
        """Return metadata for a live or persisted session, or ``None`` if absent."""
        with self._lock:
            rec = self._live.get(name)
        if rec is not None:
            with rec.lock:
                m = dict(rec.meta)
                if not rec.runtime.alive and m.get("state") != "ended":
                    m["state"] = "ended"
                return m
        persisted = self._load_meta_by_name(name)
        if persisted is not None:
            m = dict(persisted)
            m["state"] = self._persisted_state(m)
            return m
        return None

    def get_history(self, name: str, *, after_seq: int = 0, limit: int = 200) -> dict[str, Any]:
        """Return normalized ChatEvents after ``after_seq`` from memory ring or host-local JSONL."""
        limit = max(1, int(limit))
        after_seq = max(0, int(after_seq))

        with self._lock:
            rec = self._live.get(name)

        if rec is not None:
            with rec.lock:
                meta = dict(rec.meta)
                events_path = rec.events_path
                ring_ok = rec.ring_complete or (bool(rec.ring) and after_seq >= int(rec.ring[0].get("seq", 0)) - 1)
                if ring_ok:
                    filtered = [ev for ev in rec.ring if int(ev.get("seq", 0)) > after_seq]
                    has_more = len(filtered) > limit
                    sliced = filtered[:limit]
                    last_seq = int(sliced[-1]["seq"]) if sliced else (rec.seq if rec.seq > after_seq else after_seq)
                    ctx_pct = _latest_context_pct(rec.ring)
                    if ctx_pct is None:
                        ctx_pct = meta.get("context_pct")
                    st = meta.get("state", "idle")
                    return {
                        "session": name,
                        "events": sliced,
                        "last_seq": last_seq,
                        "has_more": has_more,
                        "state": st,
                        "status": st,
                        "context_pct": ctx_pct,
                        "runtime": "structured",
                        "transcript_bound": True,
                        "provider": meta.get("provider", ""),
                        "provider_session_id": meta.get("provider_session_id", ""),
                    }
        else:
            meta = self._load_meta_by_name(name)
            if meta is None:
                raise SessionNotFoundError(f"structured session not found: {name!r}")
            meta = dict(meta)
            meta["state"] = self._persisted_state(meta)
            events_path = self._events_path(str(meta.get("id") or _safe_id(name)))

        events: list[dict[str, Any]] = []
        has_more = False
        last_seq = after_seq
        latest_ctx_pct: int | None = meta.get("context_pct")
        if os.path.isfile(events_path):
            with open(events_path, "r", encoding="utf-8", errors="replace") as fh:
                for line in fh:
                    line = line.strip()
                    if not line:
                        continue
                    try:
                        ev = json.loads(line)
                    except json.JSONDecodeError:
                        continue
                    pct = _extract_context_pct_from_usage(ev)
                    if pct is not None:
                        latest_ctx_pct = pct
                    seq = int(ev.get("seq", 0))
                    if seq <= after_seq:
                        continue
                    if len(events) < limit:
                        events.append(ev)
                        last_seq = max(last_seq, seq)
                    else:
                        has_more = True

        st = meta.get("state", "ended")
        return {
            "session": name,
            "events": events,
            "last_seq": last_seq,
            "has_more": has_more,
            "state": st,
            "status": st,
            "context_pct": latest_ctx_pct,
            "runtime": "structured",
            "transcript_bound": True,
            "provider": meta.get("provider", ""),
            "provider_session_id": meta.get("provider_session_id", ""),
        }

    def subscribe(
        self,
        name: str,
        callback: Callable[[dict[str, Any]], None],
    ) -> Callable[[], None]:
        """Subscribe to real-time ChatEvents for session ``name``; returns an unsubscribe fn."""
        with self._lock:
            subs = self._subscribers.setdefault(name, [])
            subs.append(callback)

        def _unsubscribe() -> None:
            with self._lock:
                cur = self._subscribers.get(name)
                if cur and callback in cur:
                    cur.remove(callback)
                if cur is not None and not cur:
                    self._subscribers.pop(name, None)

        return _unsubscribe

    def _require_live(self, name: str) -> _LiveRecord:
        with self._lock:
            rec = self._live.get(name)
        if rec is None:
            raise SessionNotFoundError(f"no active structured session named {name!r}")
        return rec

    def send_prompt(
        self,
        name: str,
        text: str,
        *,
        attachments: list[dict[str, Any]] | None = None,
        model: str | None = None,
        effort: str | None = None,
        runtime_mode: str | None = None,
        interaction_mode: str | None = None,
        service_tier: str | None = None,
        wait: bool = False,
        timeout: float | None = None,
    ) -> dict[str, Any]:
        """Submit a user prompt turn to a live structured session."""
        rec = self._require_live(name)
        if not rec.runtime.alive:
            raise RuntimeError(f"structured session {name!r} is no longer alive")

        turn_timeout = self._prompt_timeout if timeout is None else float(timeout)

        with rec.lock:
            rec.meta["state"] = "busy"
            rec.last_turn_result = None
            rec.last_turn_error = None
            rec.turn_done.clear()
            if model:
                rec.meta["model"] = model
            if effort:
                rec.meta["effort"] = effort
            if service_tier:
                rec.meta["service_tier"] = service_tier
            if runtime_mode:
                rec.meta["runtime_mode"] = runtime_mode
            if interaction_mode:
                rec.meta["interaction_mode"] = interaction_mode
            self._persist_meta(rec)

        user_ev = self._record_and_broadcast(
            rec,
            make_event(
                "user_message",
                session_id=name,
                provider=rec.provider,
                text=text,
                attachments=attachments,
            ),
        )

        if isinstance(rec.runtime, AcpSession):
            acp_rt = rec.runtime

            def _run_acp_turn() -> None:
                try:
                    res = acp_rt.send(
                        text,
                        attachments=attachments,
                        model=model,
                        effort=effort,
                        runtime_mode=runtime_mode,
                        interaction_mode=interaction_mode,
                        service_tier=service_tier,
                        timeout=turn_timeout,
                    )
                    with rec.lock:
                        rec.last_turn_result = res
                        rec.meta["state"] = "idle"
                        self._persist_meta(rec)
                        rec.turn_done.set()
                except Exception as exc:
                    with rec.lock:
                        rec.last_turn_error = exc
                    self._record_and_broadcast(
                        rec,
                        make_event(
                            "error",
                            session_id=name,
                            provider=rec.provider,
                            message=str(exc),
                        ),
                    )
                    with rec.lock:
                        rec.turn_done.set()

            t = threading.Thread(target=_run_acp_turn, name=f"acp-turn-{rec.id}", daemon=True)
            t.start()

            if wait:
                if not rec.turn_done.wait(timeout=turn_timeout):
                    raise TimeoutError(f"prompt on {name!r} timed out after {turn_timeout}s")
                if rec.last_turn_error is not None:
                    raise rec.last_turn_error
                return {
                    "ok": True,
                    "name": name,
                    "state": rec.meta.get("state", "idle"),
                    "seq": user_ev["seq"],
                    "result": rec.last_turn_result,
                }
            return {"ok": True, "name": name, "state": "busy", "seq": user_ev["seq"]}

        if isinstance(rec.runtime, CodexAppServerSession):
            codex_rt = rec.runtime
            try:
                codex_rt.send(
                    text,
                    attachments=attachments,
                    model=model,
                    effort=effort,
                    runtime_mode=runtime_mode,
                    interaction_mode=interaction_mode,
                    service_tier=service_tier,
                    wait=False,
                    timeout=turn_timeout,
                )
            except Exception as exc:
                with rec.lock:
                    rec.last_turn_error = exc
                self._record_and_broadcast(
                    rec,
                    make_event(
                        "error",
                        session_id=name,
                        provider=rec.provider,
                        message=str(exc),
                    ),
                )
                with rec.lock:
                    rec.turn_done.set()
                raise
            if wait:
                if not rec.turn_done.wait(timeout=turn_timeout):
                    raise TimeoutError(f"prompt on {name!r} timed out after {turn_timeout}s")
                if rec.last_turn_error is not None:
                    raise rec.last_turn_error
                return {
                    "ok": True,
                    "name": name,
                    "state": rec.meta.get("state", "idle"),
                    "seq": user_ev["seq"],
                    "result": codex_rt._last_turn_result,
                }
            return {"ok": True, "name": name, "state": "busy", "seq": user_ev["seq"]}

        # ClaudeStreamSession
        claude_rt = rec.runtime
        claude_rt.send_prompt(
            text,
            attachments=attachments,
            model=model,
            effort=effort,
            runtime_mode=runtime_mode,
            interaction_mode=interaction_mode,
            service_tier=service_tier,
            wait=False,
            timeout=turn_timeout,
        )
        if wait:
            if not rec.turn_done.wait(timeout=turn_timeout):
                raise TimeoutError(f"prompt on {name!r} timed out after {turn_timeout}s")
            return {
                "ok": True,
                "name": name,
                "state": rec.meta.get("state", "idle"),
                "seq": user_ev["seq"],
                "result": claude_rt._last_result,
            }
        return {"ok": True, "name": name, "state": "busy", "seq": user_ev["seq"]}

    send = send_prompt

    def wait_idle(self, name: str, *, timeout: float = 30.0) -> bool:
        """Wait for an active session's current turn to finish."""
        rec = self._require_live(name)
        return rec.turn_done.wait(timeout=timeout)

    def cancel_turn(self, name: str, *, force: bool = False) -> dict[str, Any]:
        """Cancel the in-flight turn for a live structured session."""
        rec = self._require_live(name)
        rec.runtime.cancel(force=force)
        if isinstance(rec.runtime, AcpSession):
            self._record_and_broadcast(
                rec,
                make_event(
                    "status",
                    session_id=name,
                    provider=rec.provider,
                    state="idle",
                    detail="cancelled",
                ),
            )
        return {"ok": True, "name": name, "state": rec.meta.get("state", "idle")}

    cancel = cancel_turn

    def set_mode(
        self,
        name: str,
        *,
        runtime_mode: str = "",
        interaction_mode: str = "",
    ) -> dict[str, Any]:
        """Update runtime_mode and/or interaction_mode on a live structured session."""
        rec = self._require_live(name)
        res = rec.runtime.set_mode(runtime_mode=runtime_mode, interaction_mode=interaction_mode)
        with rec.lock:
            if res.get("runtime_mode"):
                rec.meta["runtime_mode"] = str(res["runtime_mode"])
            if res.get("interaction_mode"):
                rec.meta["interaction_mode"] = str(res["interaction_mode"])
            self._persist_meta(rec)
        return {"ok": True, "name": name, **res}

    def set_model(
        self,
        name: str,
        *,
        model: str = "",
        effort: str = "",
        service_tier: str = "",
    ) -> dict[str, Any]:
        """Update model / effort / service_tier on a live structured session."""
        rec = self._require_live(name)
        res = rec.runtime.set_model(model=model, effort=effort, service_tier=service_tier)
        with rec.lock:
            if res.get("model"):
                rec.meta["model"] = str(res["model"])
            if res.get("effort"):
                rec.meta["effort"] = str(res["effort"])
            if res.get("service_tier"):
                rec.meta["service_tier"] = str(res["service_tier"])
            self._persist_meta(rec)
        return {"ok": True, "name": name, **res}

    def compact(
        self,
        name: str,
        *,
        instructions: str = "",
        wait: bool = False,
        timeout: float | None = None,
    ) -> dict[str, Any]:
        """Trigger context compaction on a live structured session."""
        rec = self._require_live(name)
        if not rec.runtime.alive:
            raise RuntimeError(f"structured session {name!r} is no longer alive")
        turn_timeout = self._prompt_timeout if timeout is None else float(timeout)

        if isinstance(rec.runtime, AcpSession):
            acp_rt = rec.runtime
            with rec.lock:
                rec.meta["state"] = "busy"
                rec.last_turn_result = None
                rec.last_turn_error = None
                rec.turn_done.clear()
                self._persist_meta(rec)

            def _run_acp_compact() -> None:
                try:
                    res = acp_rt.compact(instructions=instructions, timeout=turn_timeout)
                    with rec.lock:
                        rec.last_turn_result = res
                        rec.meta["state"] = "idle"
                        self._persist_meta(rec)
                        rec.turn_done.set()
                except Exception as exc:
                    with rec.lock:
                        rec.last_turn_error = exc
                    self._record_and_broadcast(
                        rec,
                        make_event("error", session_id=name, provider=rec.provider, message=str(exc)),
                    )
                    with rec.lock:
                        rec.turn_done.set()

            threading.Thread(target=_run_acp_compact, name=f"acp-compact-{rec.id}", daemon=True).start()
            if wait:
                if not rec.turn_done.wait(timeout=turn_timeout):
                    raise TimeoutError(f"compact on {name!r} timed out after {turn_timeout}s")
                if rec.last_turn_error is not None:
                    raise rec.last_turn_error
                return {"ok": True, "name": name, "state": rec.meta.get("state", "idle"), "result": rec.last_turn_result}
            return {"ok": True, "name": name, "state": "busy"}

        if isinstance(rec.runtime, CodexAppServerSession):
            res = rec.runtime.compact(instructions=instructions, timeout=min(turn_timeout, 60.0))
            return {"ok": True, "name": name, **res}

        # ClaudeStreamSession
        res = rec.runtime.compact(instructions=instructions, wait=wait, timeout=turn_timeout)
        return {"ok": True, "name": name, **res}

    def steer(
        self,
        name: str,
        text: str,
        *,
        interrupt: bool = False,
        attachments: list[dict[str, Any]] | None = None,
        wait: bool = False,
        timeout: float | None = None,
    ) -> dict[str, Any]:
        """Steer a live structured session (native ``turn/steer`` on Codex, interrupt+send fallback elsewhere)."""
        rec = self._require_live(name)
        if not rec.runtime.alive:
            raise RuntimeError(f"structured session {name!r} is no longer alive")
        turn_timeout = self._prompt_timeout if timeout is None else float(timeout)

        user_ev = self._record_and_broadcast(
            rec,
            make_event(
                "user_message",
                session_id=name,
                provider=rec.provider,
                text=text,
                attachments=attachments,
                steered=True,
            ),
        )

        if isinstance(rec.runtime, AcpSession):
            acp_rt = rec.runtime
            with rec.lock:
                rec.meta["state"] = "busy"
                rec.last_turn_result = None
                rec.last_turn_error = None
                rec.turn_done.clear()
                self._persist_meta(rec)

            def _run_acp_steer() -> None:
                try:
                    res = acp_rt.steer(text, interrupt=interrupt, attachments=attachments, timeout=turn_timeout)
                    with rec.lock:
                        rec.last_turn_result = res
                        rec.meta["state"] = "idle"
                        self._persist_meta(rec)
                        rec.turn_done.set()
                except Exception as exc:
                    with rec.lock:
                        rec.last_turn_error = exc
                    self._record_and_broadcast(
                        rec,
                        make_event("error", session_id=name, provider=rec.provider, message=str(exc)),
                    )
                    with rec.lock:
                        rec.turn_done.set()

            threading.Thread(target=_run_acp_steer, name=f"acp-steer-{rec.id}", daemon=True).start()
            if wait:
                if not rec.turn_done.wait(timeout=turn_timeout):
                    raise TimeoutError(f"steer on {name!r} timed out after {turn_timeout}s")
                if rec.last_turn_error is not None:
                    raise rec.last_turn_error
                return {"ok": True, "name": name, "seq": user_ev["seq"], "mode": "cancel_and_send", "result": rec.last_turn_result}
            return {"ok": True, "name": name, "seq": user_ev["seq"], "mode": "cancel_and_send", "state": "busy"}

        if isinstance(rec.runtime, CodexAppServerSession):
            res = rec.runtime.steer(
                text,
                interrupt=interrupt,
                attachments=attachments,
                timeout=min(turn_timeout, 60.0),
            )
            with rec.lock:
                rec.meta["state"] = "busy"
                self._persist_meta(rec)
            return {"ok": True, "name": name, "seq": user_ev["seq"], **res}

        # ClaudeStreamSession
        res = rec.runtime.steer(
            text,
            interrupt=interrupt,
            attachments=attachments,
            wait=wait,
            timeout=turn_timeout,
        )
        with rec.lock:
            rec.meta["state"] = "busy" if not wait else rec.meta.get("state", "idle")
            self._persist_meta(rec)
        return {"ok": True, "name": name, "seq": user_ev["seq"], **res}

    def list_models(self, name: str, *, refresh: bool = False) -> dict[str, Any]:
        """Return available models for a live (or persisted) structured session."""
        with self._lock:
            rec = self._live.get(name)
        if rec is None:
            meta = self._load_meta_by_name(name)
            if meta is None:
                raise SessionNotFoundError(f"structured session not found: {name!r}")
            return {
                "ok": True,
                "name": name,
                "provider": meta.get("provider", ""),
                "current_model": meta.get("model", ""),
                "models": list(meta.get("available_models") or []),
            }
        if isinstance(rec.runtime, CodexAppServerSession):
            models = rec.runtime.list_models(refresh=refresh)
        else:
            models = rec.runtime.list_models()
        with rec.lock:
            rec.meta["available_models"] = list(models)
            self._persist_meta(rec)
        return {
            "ok": True,
            "name": name,
            "provider": rec.provider,
            "current_model": rec.meta.get("model", ""),
            "models": models,
        }

    def respond_permission(
        self,
        name: str,
        request_id: str,
        decision: str = "",
        option_id: str = "",
        *,
        feedback: str = "",
        answers: dict[str, Any] | None = None,
        interrupt: bool = False,
    ) -> dict[str, Any]:
        """Answer an awaiting permission or user-input prompt on a live structured session."""
        rec = self._require_live(name)
        if isinstance(rec.runtime, CodexAppServerSession):
            resolved = rec.runtime.respond_permission(
                request_id,
                decision,
                option_id=option_id,
                feedback=feedback,
                answers=answers,
                interrupt=interrupt,
            )
        elif isinstance(rec.runtime, AcpSession):
            resolved = rec.runtime.respond_permission(
                request_id,
                decision,
                option_id=option_id,
                feedback=feedback,
                answers=answers,
                interrupt=interrupt,
            )
        else:
            resolved = rec.runtime.respond_permission(
                request_id,
                decision,
                option_id=option_id,
                feedback=feedback,
                answers=answers,
                interrupt=interrupt,
            )
        if resolved:
            with rec.lock:
                if rec.meta.get("state") == "waiting":
                    rec.meta["state"] = "busy"
                    self._persist_meta(rec)
            detail_label = option_id or decision or ("answered" if answers else "resolved")
            self._record_and_broadcast(
                rec,
                make_event(
                    "status",
                    session_id=name,
                    provider=rec.provider,
                    state="busy",
                    detail=f"permission {detail_label}",
                    request_id=request_id,
                ),
            )
        return {
            "ok": resolved,
            "name": name,
            "request_id": request_id,
            "decision": decision,
            "option_id": option_id,
        }

    @staticmethod
    def _terminate_pid(pid: Any) -> None:
        if not isinstance(pid, int) or pid <= 1 or pid == os.getpid():
            return
        if not _pid_alive(pid):
            return
        try:
            os.kill(pid, signal.SIGTERM)
        except OSError:
            pass

    def _remove_session_files(self, sid: str) -> None:
        for path in (self._meta_path(sid), self._events_path(sid)):
            try:
                os.unlink(path)
            except OSError:
                pass

    def stop_session(self, name: str, *, remove: bool = False) -> dict[str, Any]:
        """Cleanly close a structured session, release its ownership lock, and persist/remove state."""
        with self._lock:
            rec = self._live.pop(name, None)

        if rec is None:
            persisted = self._load_meta_by_name(name)
            if persisted is None:
                raise SessionNotFoundError(f"structured session not found: {name!r}")
            sid = str(persisted.get("id") or _safe_id(name))
            psid = str(persisted.get("provider_session_id") or "")
            prov = str(persisted.get("provider") or "")
            self._terminate_pid(persisted.get("child_pid"))
            if psid and prov:
                self._release_owner_lock(name, prov, psid)
            if remove:
                self._remove_session_files(sid)
            else:
                updated = dict(persisted)
                updated["state"] = "ended"
                updated["owner_lock"] = None
                updated["child_pid"] = None
                updated["updated_at"] = round(time.time(), 3)
                try:
                    _atomic_write_json(self._meta_path(sid), updated)
                except OSError:
                    pass
            return {"ok": True, "name": name, "state": "ended", "removed": bool(remove)}

        try:
            rec.runtime.close()
        finally:
            psid = str(rec.meta.get("provider_session_id") or "")
            self._release_owner_lock(name, rec.provider, psid)
            with rec.lock:
                rec.meta["state"] = "ended"
                rec.meta["owner_lock"] = None
                rec.meta["child_pid"] = None
                rec.turn_done.set()
                if not remove:
                    self._persist_meta(rec)
            if remove:
                self._remove_session_files(rec.id)
            else:
                self._record_and_broadcast(
                    rec,
                    make_event(
                        "status",
                        session_id=name,
                        provider=rec.provider,
                        state="ended",
                        detail="stopped",
                    ),
                )
        return {"ok": True, "name": name, "state": "ended", "removed": bool(remove)}

    def close_all(self) -> None:
        """Stop all live structured sessions managed by this instance."""
        with self._lock:
            names = list(self._live.keys())
        for name in names:
            try:
                self.stop_session(name)
            except Exception:
                pass

    # -- Exclusive Conversation Handoff ----------------------------------------

    def handoff_from_terminal(
        self,
        name: str,
        provider: str,
        cwd: str,
        provider_session_id: str,
        mode: str = "resume",
        *,
        role: str = "",
        command: list[str] | None = None,
        permission_mode: str = "",
        runtime_mode: str = "",
        interaction_mode: str = "default",
        model: str = "",
        effort: str = "",
        sandbox: str = "",
        binary: str = "",
        extra_args: list[str] | None = None,
        env: dict[str, str] | None = None,
    ) -> dict[str, Any]:
        """Take over (``resume``) or branch (``fork``) a terminal conversation into structured mode.

        ``mode="resume"`` acquires an exclusive ownership lock on
        ``(provider, provider_session_id)`` so two writers cannot mutate the
        same conversation concurrently. ``mode="fork"`` branches a new
        conversation from ``provider_session_id`` without conflicting with the
        original writer.
        """
        norm_mode = (mode or "resume").strip().lower()
        if norm_mode not in ("resume", "fork"):
            raise ValueError(f"handoff mode must be 'resume' or 'fork', got {mode!r}")
        if not provider_session_id:
            raise ValueError("provider_session_id is required for terminal handoff")

        common_kwargs: dict[str, Any] = {
            "name": name,
            "provider": provider,
            "cwd": cwd,
            "role": role,
            "command": command,
            "permission_mode": permission_mode,
            "runtime_mode": runtime_mode,
            "interaction_mode": interaction_mode,
            "model": model,
            "effort": effort,
            "sandbox": sandbox,
            "binary": binary,
            "extra_args": extra_args,
            "env": env,
        }
        if norm_mode == "resume":
            return self.create_session(resume_id=provider_session_id, **common_kwargs)
        return self.create_session(fork_from=provider_session_id, **common_kwargs)

    def handoff_to_terminal_cmd(self, name: str, mode: str = "resume") -> dict[str, Any]:
        """Close structured session (releasing write ownership) and return CLI resume command."""
        norm_mode = (mode or "resume").strip().lower()
        if norm_mode not in ("resume", "fork"):
            raise ValueError(f"handoff mode must be 'resume' or 'fork', got {mode!r}")

        meta = self.get_session(name)
        if meta is None:
            raise SessionNotFoundError(f"structured session not found: {name!r}")

        provider = str(meta.get("provider") or "")
        cwd = str(meta.get("cwd") or "")
        target_sid = str(meta.get("provider_session_id") or "")
        custom_bin = str(meta.get("binary") or "").strip()
        custom_extra = [str(a) for a in (meta.get("extra_args") or []) if str(a)]
        custom_env = dict(meta.get("env") or {}) if isinstance(meta.get("env"), dict) else {}

        # For ACP fork handoff while still live, fork before closing if supported.
        with self._lock:
            live_rec = self._live.get(name)

        if (
            norm_mode == "fork"
            and provider in ("antigravity", "acp")
            and live_rec is not None
            and isinstance(live_rec.runtime, AcpSession)
            and live_rec.runtime.alive
            and target_sid
        ):
            sess_caps = live_rec.runtime.capabilities.get("sessionCapabilities") or {}
            if isinstance(sess_caps, dict) and sess_caps.get("fork"):
                try:
                    forked = live_rec.runtime.client.session_fork(target_sid, cwd)
                    if forked.get("sessionId"):
                        target_sid = str(forked["sessionId"])
                except AcpError:
                    pass

        elif (
            norm_mode == "fork"
            and provider == "codex"
            and live_rec is not None
            and isinstance(live_rec.runtime, CodexAppServerSession)
            and live_rec.runtime.alive
            and target_sid
        ):
            try:
                forked = live_rec.runtime.client.thread_fork(
                    target_sid, cwd=cwd, timeout=self._codex_init_timeout
                )
                forked_tid = CodexAppServerSession._extract_thread_id(forked)
                if forked_tid:
                    target_sid = forked_tid
            except CodexAppServerError:
                pass

        # Cleanly close structured session and release exclusive write lock.
        if live_rec is not None:
            self.stop_session(name)
        elif target_sid and provider:
            self._release_owner_lock(name, provider, target_sid)

        if not target_sid:
            raise RuntimeError(f"session {name!r} has no provider_session_id available for terminal handoff")

        from kore.providers.drivers import get_default_registry  # noqa: PLC0415

        driver = get_default_registry().get(provider)
        if driver is None:
            raise ValueError(f"unsupported provider for terminal handoff: {provider!r}")
        handoff_extra = list(custom_extra)
        if norm_mode == "fork" and driver.resume_fork_flag:
            handoff_extra.insert(0, driver.resume_fork_flag)
        cmd = driver.build_resume_argv(
            session_id=target_sid if driver.handoff_includes_session_id else "",
            binary=custom_bin,
            extra_args=handoff_extra,
            permission_mode="preserve",
        )

        env_prefix = "".join(f"{k}={shlex.quote(str(v))} " for k, v in custom_env.items())
        return {
            "ok": True,
            "name": name,
            "provider": provider,
            "mode": norm_mode,
            "provider_session_id": target_sid,
            "cwd": cwd,
            "binary": custom_bin,
            "extra_args": custom_extra,
            "env": custom_env,
            "command": cmd,
            "shell_command": f"{env_prefix}{shlex.join(cmd)}",
            "released_lock": True,
        }


StructuredRuntimeManager = StructuredSessionManager
