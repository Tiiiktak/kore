"""Per-node unified runtime dispatcher for Kore (Chat Transcripts, Structured Agents, Native PTY).

Runs identically in-process on the server's own host AND behind `kore-agent.py`'s
authenticated `/runtime` endpoint on remote client nodes — keeping local and remote
behavior 100% identical with pure Python stdlib.

NFS/GPFS safety:
- All hot state (structured event ledgers, PTY sockets/logs, hook state) lives strictly
  under host-local `KORE_RUNTIME_DIR` (default `/tmp/kore-<uid>`).
- Transcript JSONL reads resolve explicit hook/provider paths (no recursive `$HOME`
  globs) and fail closed on path traversal or symlink escape.
"""
from __future__ import annotations

import base64
import json
import os
import re
import shutil
import subprocess
import tempfile
import threading
import time
from typing import Any

from kore.backends.base import (
    SessionSpec,
    build_provider_command,
    normalize_session_name,
)
from kore.backends.native_pty import (
    NativePtyBackend,
    NativePtyClient,
    default_pty_socket_path,
    pty_runtime_dir,
)
from kore.chat.binding import (
    capture_pane_screen,
    inspect_tmux_pane as inspect_pane_process,
    resolve_pane_binding,
)
from kore.chat.registry import read_chat_delta, read_chat_history
from kore.chat.subagents import list_session_subagents, resolve_subagent_transcript
from kore.chat.tmux_probe import inspect_tmux_pane, send_tmux_screen_action
from kore.chat.runtime.acp import probe_agy_acp
from kore.chat.runtime.manager import (
    OwnershipConflictError,
    SessionNotFoundError,
    StructuredSessionManager,
)

_MANAGER_LOCK = threading.Lock()
_MANAGER: StructuredSessionManager | None = None
_MANAGER_DIR: str = ""

_CAP_LOCK = threading.Lock()
_CAP_CACHE: dict[str, Any] = {"at": 0.0, "data": None}
_CAP_TTL_S = 60.0

_PORT_TRACKER_LOCK = threading.Lock()
_PORT_TRACKER: Any = None

_PANE_CLEAN_RE = re.compile(r"[^A-Za-z0-9_-]")


def runtime_dir() -> str:
    return os.environ.get("KORE_RUNTIME_DIR") or os.path.join(
        tempfile.gettempdir(), f"kore-{os.getuid()}"
    )


def agent_state_dir() -> str:
    return os.path.join(runtime_dir(), "agent-state")


def get_structured_manager() -> StructuredSessionManager:
    global _MANAGER, _MANAGER_DIR
    rdir = runtime_dir()
    with _MANAGER_LOCK:
        if _MANAGER is None or _MANAGER_DIR != rdir:
            _MANAGER = StructuredSessionManager(runtime_dir=os.path.join(rdir, "structured"))
            _MANAGER_DIR = rdir
        return _MANAGER


def _pty_sock_exists() -> bool:
    return os.path.exists(default_pty_socket_path(runtime_dir()))


def get_pty_backend() -> NativePtyBackend:
    return NativePtyBackend(runtime_dir=runtime_dir())


def _read_hook_binding(session: str, pane_id: str = "") -> dict[str, Any]:
    """Read host-local hook metadata for a tmux session (and optional pane)."""
    sdir = agent_state_dir()
    candidates: list[str] = []
    if pane_id:
        clean = _PANE_CLEAN_RE.sub("", pane_id.lstrip("%"))
        if clean:
            candidates.append(os.path.join(sdir, f"{session}__p{clean}.json"))
    candidates.append(os.path.join(sdir, f"{session}.json"))

    for path in candidates:
        try:
            with open(path, encoding="utf-8") as fh:
                rec = json.load(fh)
            if isinstance(rec, dict):
                if pane_id and isinstance(rec.get("panes"), dict) and pane_id in rec["panes"]:
                    sub = rec["panes"][pane_id]
                    if isinstance(sub, dict):
                        return sub
                return rec
        except (OSError, ValueError):
            continue
    return {}


def _live_tmux_sessions() -> set[str] | None:
    """Return live local tmux session names (O(1) single tmux call), or None if unavailable."""
    try:
        ls = subprocess.run(
            ["tmux", "list-sessions", "-F", "#{session_name}"],
            capture_output=True,
            text=True,
            timeout=3.0,
        )
        if ls.returncode == 0:
            return {ln.strip() for ln in ls.stdout.splitlines() if ln.strip()}
    except Exception:  # noqa: BLE001
        pass
    return None


def _resolve_transcript_binding(
    session: str,
    *,
    pane: str = "",
    provider: str = "",
    cwd: str = "",
    screen_text: str = "",
) -> dict[str, Any]:
    snap = inspect_pane_process(session, pane=pane)
    eff_pane = (snap.pane_id if snap and snap.pane_id else "") or pane
    hook = _read_hook_binding(session, eff_pane)
    live_sessions = _live_tmux_sessions()
    sdir = agent_state_dir()

    binding = resolve_pane_binding(
        session,
        pane=eff_pane,
        snapshot=snap,
        hook_meta=hook,
        agent_state_dir=sdir,
        screen_text=screen_text,
        live_sessions=live_sessions,
        provider_hint=provider,
        cwd_hint=cwd,
    )
    if (
        binding.source == "unbound"
        and binding.provider == "claude"
        and snap is not None
        and not screen_text
    ):
        captured = capture_pane_screen(session, eff_pane)
        if captured:
            binding = resolve_pane_binding(
                session,
                pane=eff_pane,
                snapshot=snap,
                hook_meta=hook,
                agent_state_dir=sdir,
                screen_text=captured,
                live_sessions=live_sessions,
                provider_hint=provider,
                cwd_hint=cwd,
            )

    hook_state_eff = "idle"
    if binding.provider != "shell" and hook:
        raw_hstate = str(hook.get("state") or "idle").strip().lower()
        h_prov = str(hook.get("agent") or hook.get("provider") or "").strip().lower()
        # Only trust hook state when it matches the live binding (not a stale/ended prior agent).
        if (
            raw_hstate in ("busy", "waiting", "idle")
            and raw_hstate != "ended"
            and (not h_prov or h_prov == binding.provider)
            and (
                binding.source == "hook_pane"
                or not binding.provider_session_id
                or not hook.get("provider_session_id")
                or str(hook.get("provider_session_id")) == binding.provider_session_id
            )
        ):
            hook_state_eff = raw_hstate

    return {
        "provider": binding.provider,
        "provider_session_id": binding.provider_session_id,
        "transcript_path": binding.transcript_path,
        "cwd": binding.cwd,
        "state": hook_state_eff,
        "pane_id": binding.pane_id,
        "source": binding.source,
        "verified": binding.verified,
        "session_title": binding.session_title,
    }


def _has_live_terminal_session(session: str) -> bool:
    if not session:
        return False
    if pty_has(session):
        return True
    live = _live_tmux_sessions()
    return bool(live and session in live)


def _find_structured(session: str) -> dict[str, Any] | None:
    mgr = get_structured_manager()
    rec = mgr.get_session(session)
    if rec is None:
        prefix = os.environ.get("KORE_BRIDGE_PREFIX", "kore-")
        if prefix and session.startswith(prefix):
            rec = mgr.get_session(session[len(prefix):])
        elif prefix:
            rec = mgr.get_session(prefix + session)
    if rec is None:
        return None
    # Never let a dead/ended structured session record shadow a live tmux or native-pty session
    # of the same name (e.g. user closed structured session and later launched a tmux session).
    state = str(rec.get("state") or "").strip().lower()
    if state in ("ended", "dead", "stopped") and _has_live_terminal_session(session):
        return None
    return rec


def _structured_key(session: str) -> str:
    rec = _find_structured(session)
    return str(rec["name"]) if rec else session


# ------------------------------------------------------------------ chat ops


def chat_history(params: dict[str, Any]) -> dict[str, Any]:
    session = str(params.get("session") or "").strip()
    if not session:
        return {"ok": False, "error": "session required"}
    limit = max(1, min(500, int(params.get("limit") or 80)))
    before_offset = params.get("before_offset")
    before_int = int(before_offset) if before_offset is not None and str(before_offset) != "" else None
    pane = str(params.get("pane") or "").strip()
    provider = str(params.get("provider") or "").strip()
    cwd = str(params.get("cwd") or "").strip()

    # 1. Structured session (ACP / Claude stream-json) takes precedence
    srec = _find_structured(session)
    if srec is not None:
        mgr = get_structured_manager()
        hist = mgr.get_history(str(srec["name"]), after_seq=0, limit=limit)
        events = list(hist.get("events") or [])
        last_seq = events[-1]["seq"] if events else 0
        return {
            "ok": True,
            "provider": srec.get("provider", "agy"),
            "runtime": "structured",
            "session_id": session,
            "provider_session_id": srec.get("provider_session_id", ""),
            "binding_source": "structured",
            "binding_verified": True,
            "pane_id": "",
            "session_title": str(srec.get("title") or ""),
            "subagents": [],
            "events": events,
            "next_before_offset": None,
            "has_more": False,
            "end_offset": last_seq,
            "inode": 0,
            "size": len(events),
            "status": hist.get("status", srec.get("state", "idle")),
            "context_pct": hist.get("context_pct"),
            "runtime_mode": srec.get("runtime_mode", ""),
            "interaction_mode": srec.get("interaction_mode", "default"),
            "model": srec.get("model", ""),
            "effort": srec.get("effort", ""),
            "service_tier": srec.get("service_tier", ""),
            "available_modes": list(srec.get("available_modes") or []),
            "available_models": list(srec.get("available_models") or []),
            "transcript_bound": True,
        }

    # 2. Terminal-backed transcript overlay (tmux or native-pty)
    bind = _resolve_transcript_binding(session, pane=pane, provider=provider, cwd=cwd)
    is_pty = pty_has(session)
    probe = (
        {"status": bind["state"], "spinner": None, "terminal_draft": "",
         "prompt_screen": None, "permission_mode": "", "context_pct": None, "away": None}
        if is_pty
        else inspect_tmux_pane(session, pane_id=bind["pane_id"], hook_state=bind["state"])
    )
    tpath = bind["transcript_path"]
    if not tpath:
        return {
            "ok": True,
            "provider": bind["provider"],
            "runtime": "native-pty" if is_pty else "tmux",
            "session_id": session,
            "provider_session_id": bind["provider_session_id"],
            "binding_source": bind["source"],
            "binding_verified": bind["verified"],
            "pane_id": bind["pane_id"],
            "session_title": bind["session_title"],
            "subagents": [],
            "events": [],
            "next_before_offset": None,
            "has_more": False,
            "end_offset": 0,
            "inode": 0,
            "size": 0,
            "status": probe["status"],
            "spinner": probe["spinner"],
            "terminal_draft": probe["terminal_draft"],
            "prompt_screen": probe["prompt_screen"],
            "permission_mode": probe["permission_mode"],
            "context_pct": probe["context_pct"],
            "away": probe["away"],
            "transcript_bound": False,
        }

    try:
        res = read_chat_history(
            bind["provider"],
            tpath,
            session_id=session,
            before_offset=before_int,
            limit=limit,
        )
    except (ValueError, OSError) as exc:
        return {"ok": False, "error": f"transcript read failed: {exc}"}

    res["runtime"] = "native-pty" if is_pty else "tmux"
    res["session_id"] = session
    res["provider_session_id"] = bind["provider_session_id"]
    res["binding_source"] = bind["source"]
    res["binding_verified"] = bind["verified"]
    res["pane_id"] = bind["pane_id"]
    res["session_title"] = bind["session_title"]
    if before_int is None:
        res["subagents"] = list_session_subagents(bind["provider"], tpath)
    res["status"] = probe["status"]
    res["spinner"] = probe["spinner"]
    res["terminal_draft"] = probe["terminal_draft"]
    res["prompt_screen"] = probe["prompt_screen"]
    res["permission_mode"] = probe["permission_mode"]
    res["context_pct"] = probe["context_pct"]
    res["away"] = probe["away"]
    res["transcript_bound"] = True
    return res


def chat_delta(params: dict[str, Any]) -> dict[str, Any]:
    session = str(params.get("session") or "").strip()
    if not session:
        return {"ok": False, "error": "session required"}
    offset = max(0, int(params.get("offset") or 0))
    inode = max(0, int(params.get("inode") or 0))
    after_seq = max(0, int(params.get("after_seq") or 0))
    pane = str(params.get("pane") or "").strip()
    provider = str(params.get("provider") or "").strip()
    cwd = str(params.get("cwd") or "").strip()

    srec = _find_structured(session)
    if srec is not None:
        mgr = get_structured_manager()
        hist = mgr.get_history(str(srec["name"]), after_seq=after_seq or offset, limit=200)
        events = list(hist.get("events") or [])
        last_seq = events[-1]["seq"] if events else (after_seq or offset)
        return {
            "ok": True,
            "provider": srec.get("provider", "agy"),
            "runtime": "structured",
            "provider_session_id": srec.get("provider_session_id", ""),
            "binding_source": "structured",
            "binding_verified": True,
            "pane_id": "",
            "session_title": str(srec.get("title") or ""),
            "events": events,
            "offset": last_seq,
            "inode": 0,
            "size": last_seq,
            "compacted": False,
            "status": hist.get("status", srec.get("state", "idle")),
            "context_pct": hist.get("context_pct"),
            "runtime_mode": srec.get("runtime_mode", ""),
            "interaction_mode": srec.get("interaction_mode", "default"),
            "model": srec.get("model", ""),
            "effort": srec.get("effort", ""),
            "service_tier": srec.get("service_tier", ""),
            "available_modes": list(srec.get("available_modes") or []),
            "available_models": list(srec.get("available_models") or []),
            "transcript_bound": True,
        }

    bind = _resolve_transcript_binding(session, pane=pane, provider=provider, cwd=cwd)
    is_pty = pty_has(session)
    probe = (
        {"status": bind["state"], "spinner": None, "terminal_draft": "",
         "prompt_screen": None, "permission_mode": "", "context_pct": None, "away": None}
        if is_pty
        else inspect_tmux_pane(session, pane_id=bind["pane_id"], hook_state=bind["state"])
    )
    tpath = bind["transcript_path"]
    if not tpath:
        was_bound = offset > 0 or inode > 0
        return {
            "ok": True,
            "provider": bind["provider"],
            "runtime": "native-pty" if is_pty else "tmux",
            "provider_session_id": bind["provider_session_id"],
            "binding_source": bind["source"],
            "binding_verified": bind["verified"],
            "pane_id": bind["pane_id"],
            "session_title": bind["session_title"],
            "subagents": [],
            "events": [],
            "offset": 0,
            "inode": 0,
            "size": 0,
            "compacted": was_bound,
            "status": probe["status"],
            "spinner": probe["spinner"],
            "terminal_draft": probe["terminal_draft"],
            "prompt_screen": probe["prompt_screen"],
            "permission_mode": probe["permission_mode"],
            "context_pct": probe["context_pct"],
            "away": probe["away"],
            "transcript_bound": False,
        }

    try:
        res = read_chat_delta(
            bind["provider"],
            tpath,
            session_id=session,
            offset=offset,
            inode=inode,
        )
    except (ValueError, OSError) as exc:
        return {"ok": False, "error": f"transcript delta failed: {exc}"}

    res["runtime"] = "native-pty" if is_pty else "tmux"
    res["provider_session_id"] = bind["provider_session_id"]
    res["binding_source"] = bind["source"]
    res["binding_verified"] = bind["verified"]
    res["pane_id"] = bind["pane_id"]
    res["session_title"] = bind["session_title"]
    if res.get("events") or res.get("compacted"):
        res["subagents"] = list_session_subagents(bind["provider"], tpath)
    res["status"] = probe["status"]
    res["spinner"] = probe["spinner"]
    res["terminal_draft"] = probe["terminal_draft"]
    res["prompt_screen"] = probe["prompt_screen"]
    res["permission_mode"] = probe["permission_mode"]
    res["context_pct"] = probe["context_pct"]
    res["away"] = probe["away"]
    res["transcript_bound"] = True
    return res


def chat_subagent_history(params: dict[str, Any]) -> dict[str, Any]:
    """Read tail-first ChatEvents for a single subagent owned by *session*."""
    session = str(params.get("session") or "").strip()
    agent_id = str(params.get("agent_id") or "").strip()
    if not session or not agent_id:
        return {"ok": False, "error": "session and agent_id required"}
    limit = max(1, min(500, int(params.get("limit") or 80)))
    before_offset = params.get("before_offset")
    before_int = int(before_offset) if before_offset is not None and str(before_offset) != "" else None
    pane = str(params.get("pane") or "").strip()
    provider = str(params.get("provider") or "").strip()
    cwd = str(params.get("cwd") or "").strip()

    srec = _find_structured(session)
    if srec is not None:
        eff_provider = str(srec.get("provider") or "agy")
        main_tpath = ""
        sid = str(srec.get("provider_session_id") or "").strip()
        scwd = str(srec.get("cwd") or "").strip()
        if eff_provider == "claude" and sid and scwd:
            from kore.chat.binding import find_claude_transcript_for_session_id  # noqa: PLC0415
            main_tpath = find_claude_transcript_for_session_id(sid, scwd)
        sub_path = resolve_subagent_transcript(eff_provider, main_tpath, agent_id)
    else:
        bind = _resolve_transcript_binding(session, pane=pane, provider=provider, cwd=cwd)
        eff_provider = bind["provider"]
        main_tpath = bind["transcript_path"]
        sub_path = resolve_subagent_transcript(eff_provider, main_tpath, agent_id)

    if not sub_path:
        return {
            "ok": False,
            "error": f"subagent transcript not found for {agent_id!r}",
            "agent_id": agent_id,
            "provider": eff_provider,
        }

    try:
        res = read_chat_history(
            eff_provider,
            sub_path,
            session_id=f"{session}:{agent_id}",
            before_offset=before_int,
            limit=limit,
            allow_sidechain=True,
        )
    except (ValueError, OSError) as exc:
        return {"ok": False, "error": f"subagent transcript read failed: {exc}"}

    res["agent_id"] = agent_id
    res["session_id"] = session
    return res


def chat_capabilities(_params: dict[str, Any] | None = None) -> dict[str, Any]:
    now = time.time()
    with _CAP_LOCK:
        if _CAP_CACHE["data"] is not None and now - _CAP_CACHE["at"] < _CAP_TTL_S:
            return dict(_CAP_CACHE["data"])
    agy_info = probe_agy_acp(timeout=6.0)
    data = {
        "ok": True,
        "agy_acp": agy_info,
        "claude_stream": {"available": bool(shutil.which("claude"))},
        "codex_cli": {"available": bool(shutil.which("codex"))},
        "native_pty": {"available": True},
    }
    with _CAP_LOCK:
        _CAP_CACHE["at"] = now
        _CAP_CACHE["data"] = data
    return dict(data)


def chat_sessions(params: dict[str, Any] | None = None) -> dict[str, Any]:
    include_ended = bool((params or {}).get("include_ended", False))
    try:
        items = get_structured_manager().list_sessions(include_ended=include_ended)
        return {"ok": True, "sessions": items}
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": str(exc), "sessions": []}


def chat_create(params: dict[str, Any]) -> dict[str, Any]:
    name = str(params.get("name") or "").strip()
    provider = str(params.get("provider") or "agy").strip().lower()
    cwd = os.path.expanduser(str(params.get("cwd") or "~").strip())
    role = str(params.get("role") or "").strip()
    resume_id = str(params.get("resume_id") or "").strip()
    fork_from = str(params.get("fork_from") or "").strip()
    fork = bool(params.get("fork", False))
    binary = str(params.get("binary") or "").strip()
    extra_args = params.get("extra_args") if isinstance(params.get("extra_args"), list) else None
    env = params.get("env") if isinstance(params.get("env"), dict) else None
    model = str(params.get("model") or "").strip()
    effort = str(params.get("effort") or "").strip()
    service_tier = str(params.get("service_tier") or "").strip()
    permission_mode = str(params.get("permission_mode") or "").strip()
    runtime_mode = str(params.get("runtime_mode") or "").strip()
    interaction_mode = str(params.get("interaction_mode") or "default").strip()
    sandbox = str(params.get("sandbox") or "").strip()
    additional_dirs = params.get("additional_dirs") if isinstance(params.get("additional_dirs"), list) else None
    if not name:
        return {"ok": False, "error": "name required"}
    try:
        rec = get_structured_manager().create_session(
            name,
            provider,
            cwd,
            role=role,
            resume_id=resume_id,
            fork_from=fork_from,
            fork=fork,
            permission_mode=permission_mode,
            runtime_mode=runtime_mode,
            interaction_mode=interaction_mode,
            additional_dirs=additional_dirs,
            model=model,
            effort=effort,
            service_tier=service_tier,
            sandbox=sandbox,
            binary=binary,
            extra_args=extra_args,
            env=env,
        )
        return {"ok": True, "session": rec}
    except (ValueError, OwnershipConflictError, RuntimeError, OSError) as exc:
        return {"ok": False, "error": str(exc)}


def chat_send(params: dict[str, Any]) -> dict[str, Any]:
    session = str(params.get("session") or "").strip()
    text = str(params.get("text") or "")
    attachments = params.get("attachments") if isinstance(params.get("attachments"), list) else None
    if not session or (not text.strip() and not attachments):
        return {"ok": False, "error": "session and text or attachments required"}
    key = _structured_key(session)
    model = str(params.get("model") or "").strip() or None
    effort = str(params.get("effort") or "").strip() or None
    runtime_mode = str(params.get("runtime_mode") or "").strip() or None
    interaction_mode = str(params.get("interaction_mode") or "").strip() or None
    service_tier = str(params.get("service_tier") or "").strip() or None
    try:
        res = get_structured_manager().send_prompt(
            key,
            text,
            attachments=attachments,
            model=model,
            effort=effort,
            runtime_mode=runtime_mode,
            interaction_mode=interaction_mode,
            service_tier=service_tier,
        )
        return {"ok": True, "runtime": "structured", **res}
    except (SessionNotFoundError, ValueError, RuntimeError) as exc:
        return {"ok": False, "error": str(exc)}


def chat_cancel(params: dict[str, Any]) -> dict[str, Any]:
    session = str(params.get("session") or "").strip()
    force = bool(params.get("force", False))
    key = _structured_key(session)
    try:
        return get_structured_manager().cancel_turn(key, force=force)
    except (SessionNotFoundError, RuntimeError) as exc:
        return {"ok": False, "error": str(exc)}


def chat_permission(params: dict[str, Any]) -> dict[str, Any]:
    session = str(params.get("session") or "").strip()
    request_id = str(params.get("request_id") or "").strip()
    decision = str(params.get("decision") or "decline").strip()
    option_id = str(params.get("option_id") or "").strip()
    feedback = str(params.get("feedback") or "").strip()
    answers = params.get("answers") if isinstance(params.get("answers"), dict) else None
    interrupt = bool(params.get("interrupt", False))
    pane = str(params.get("pane") or "").strip()
    if request_id in ("tmux-screen", "tmux-draft") or _find_structured(session) is None:
        return send_tmux_screen_action(session, option_id or decision, pane_id=pane)
    key = _structured_key(session)
    try:
        return get_structured_manager().respond_permission(
            key,
            request_id,
            decision,
            option_id=option_id,
            feedback=feedback,
            answers=answers,
            interrupt=interrupt,
        )
    except (SessionNotFoundError, KeyError, ValueError, RuntimeError) as exc:
        return {"ok": False, "error": str(exc)}


def chat_set_mode(params: dict[str, Any]) -> dict[str, Any]:
    session = str(params.get("session") or "").strip()
    if not session:
        return {"ok": False, "error": "session required"}
    runtime_mode = str(params.get("runtime_mode") or params.get("permission_mode") or "").strip()
    interaction_mode = str(params.get("interaction_mode") or "").strip()
    key = _structured_key(session)
    try:
        return get_structured_manager().set_mode(
            key,
            runtime_mode=runtime_mode,
            interaction_mode=interaction_mode,
        )
    except (SessionNotFoundError, ValueError, RuntimeError) as exc:
        return {"ok": False, "error": str(exc)}


def chat_set_model(params: dict[str, Any]) -> dict[str, Any]:
    session = str(params.get("session") or "").strip()
    if not session:
        return {"ok": False, "error": "session required"}
    model = str(params.get("model") or "").strip()
    effort = str(params.get("effort") or "").strip()
    service_tier = str(params.get("service_tier") or "").strip()
    key = _structured_key(session)
    try:
        return get_structured_manager().set_model(
            key,
            model=model,
            effort=effort,
            service_tier=service_tier,
        )
    except (SessionNotFoundError, ValueError, RuntimeError) as exc:
        return {"ok": False, "error": str(exc)}


def chat_compact(params: dict[str, Any]) -> dict[str, Any]:
    session = str(params.get("session") or "").strip()
    if not session:
        return {"ok": False, "error": "session required"}
    instructions = str(params.get("instructions") or "").strip()
    key = _structured_key(session)
    try:
        return get_structured_manager().compact(key, instructions=instructions)
    except (SessionNotFoundError, ValueError, RuntimeError) as exc:
        return {"ok": False, "error": str(exc)}


def chat_steer(params: dict[str, Any]) -> dict[str, Any]:
    session = str(params.get("session") or "").strip()
    text = str(params.get("text") or "").strip()
    if not session or not text:
        return {"ok": False, "error": "session and text required"}
    interrupt = bool(params.get("interrupt", False))
    attachments = params.get("attachments") if isinstance(params.get("attachments"), list) else None
    key = _structured_key(session)
    try:
        return get_structured_manager().steer(
            key,
            text,
            interrupt=interrupt,
            attachments=attachments,
        )
    except (SessionNotFoundError, ValueError, RuntimeError) as exc:
        return {"ok": False, "error": str(exc)}


def chat_models(params: dict[str, Any]) -> dict[str, Any]:
    session = str(params.get("session") or "").strip()
    if not session:
        return {"ok": False, "error": "session required"}
    refresh = bool(params.get("refresh", False))
    key = _structured_key(session)
    try:
        return get_structured_manager().list_models(key, refresh=refresh)
    except (SessionNotFoundError, ValueError, RuntimeError) as exc:
        return {"ok": False, "error": str(exc)}


def chat_stop(params: dict[str, Any]) -> dict[str, Any]:
    session = str(params.get("session") or "").strip()
    remove = bool(params.get("remove", False))
    key = _structured_key(session)
    try:
        return get_structured_manager().stop_session(key, remove=remove)
    except SessionNotFoundError:
        return {"ok": False, "error": f"structured session {session!r} not found"}


def chat_handoff_to_structured(params: dict[str, Any]) -> dict[str, Any]:
    source = str(params.get("source_session") or "").strip()
    new_name = str(params.get("new_name") or "").strip()
    provider = str(params.get("provider") or "").strip()
    cwd = str(params.get("cwd") or "").strip()
    mode = str(params.get("mode") or "resume").strip().lower()
    pane = str(params.get("pane") or "").strip()
    role = str(params.get("role") or "").strip()
    binary = str(params.get("binary") or "").strip()
    extra_args = params.get("extra_args") if isinstance(params.get("extra_args"), list) else None
    env = params.get("env") if isinstance(params.get("env"), dict) else None

    bind = _resolve_transcript_binding(source, pane=pane, provider=provider, cwd=cwd)
    eff_provider = provider or bind["provider"]
    eff_sid = str(params.get("provider_session_id") or bind["provider_session_id"]).strip()
    eff_cwd = os.path.expanduser(cwd or bind["cwd"] or "~")
    if eff_provider not in ("agy", "claude", "codex", "acp"):
        return {"ok": False, "error": f"structured handoff unsupported for provider {eff_provider!r}"}
    if not eff_sid:
        return {"ok": False, "error": "no provider_session_id bound to source session"}
    target_name = new_name or f"{source}-chat"
    try:
        rec = get_structured_manager().handoff_from_terminal(
            target_name,
            eff_provider,
            eff_cwd,
            eff_sid,
            mode="fork" if mode == "fork" else "resume",
            role=role,
            binary=binary,
            extra_args=extra_args,
            env=env,
        )
        return {"ok": True, "session": rec}
    except (ValueError, OwnershipConflictError, RuntimeError) as exc:
        return {"ok": False, "error": str(exc)}


def chat_handoff_to_terminal(params: dict[str, Any]) -> dict[str, Any]:
    source = str(params.get("source_session") or "").strip()
    mode = str(params.get("mode") or "resume").strip().lower()
    key = _structured_key(source)
    try:
        info = get_structured_manager().handoff_to_terminal_cmd(
            key, mode="fork" if mode == "fork" else "resume"
        )
        return {"ok": True, **info}
    except (SessionNotFoundError, ValueError, RuntimeError) as exc:
        return {"ok": False, "error": str(exc)}


# ------------------------------------------------------------------ native PTY ops


def pty_list(_params: dict[str, Any] | None = None) -> dict[str, Any]:
    if not _pty_sock_exists():
        return {"ok": True, "sessions": []}
    try:
        client = NativePtyClient(runtime_dir=runtime_dir())
        rows = client.list_sessions()
        return {"ok": True, "sessions": rows}
    except Exception as exc:  # noqa: BLE001
        return {"ok": True, "sessions": [], "warning": str(exc)}


def pty_has(session: str) -> bool:
    if not _pty_sock_exists():
        return False
    try:
        client = NativePtyClient(runtime_dir=runtime_dir())
        info = client.info(session)
        return bool(info)
    except Exception:  # noqa: BLE001
        return False


def pty_create(params: dict[str, Any]) -> dict[str, Any]:
    name = str(params.get("name") or "").strip()
    if not name:
        return {"ok": False, "error": "name required"}
    prefix = os.environ.get("KORE_BRIDGE_PREFIX", "kore-")
    full = normalize_session_name(name, prefix=prefix)
    provider = str(params.get("provider") or "shell").strip().lower()
    cwd = os.path.expanduser(str(params.get("cwd") or "~").strip())
    role = str(params.get("role") or "").strip()
    cols = max(20, min(400, int(params.get("cols") or 120)))
    rows = max(5, min(200, int(params.get("rows") or 36)))
    resume_id = str(params.get("resume_id") or "").strip()
    ephemeral = bool(params.get("ephemeral", False))
    binary = str(params.get("binary") or "").strip()
    extra_args = params.get("extra_args") if isinstance(params.get("extra_args"), list) else None
    raw_env = params.get("env") if isinstance(params.get("env"), dict) else {}
    env_dict: dict[str, str] = {str(k): str(v) for k, v in raw_env.items() if str(k)}
    node_ip = str(params.get("node_ip") or os.environ.get("KORE_NODE_IP") or "").strip()
    if node_ip and "KORE_NODE_IP" not in env_dict:
        env_dict["KORE_NODE_IP"] = node_ip

    # Inject virtual SSH_AUTH_SOCK when requested or globally enabled (REX-29)
    explicit_ssh_sock = str(params.get("ssh_auth_sock") or "").strip()
    virt_ssh_enabled = bool(params.get("virtual_ssh_agent")) or (
        os.environ.get("KORE_VIRTUAL_SSH_AGENT", "").strip().lower() in ("1", "true", "yes", "on")
    )
    if explicit_ssh_sock:
        env_dict["SSH_AUTH_SOCK"] = explicit_ssh_sock
    elif virt_ssh_enabled and "SSH_AUTH_SOCK" not in env_dict:
        try:
            from kore.multihost.port_tunnel import get_port_tunnel_manager  # noqa: PLC0415
            skey = f"{node_ip}/{full}" if node_ip else full
            env_dict["SSH_AUTH_SOCK"] = get_port_tunnel_manager().virtual_ssh_auth_sock(skey)
        except Exception:  # noqa: BLE001
            pass

    raw_cmd = params.get("command")
    cmd: list[str]
    if isinstance(raw_cmd, str) and raw_cmd.strip():
        cmd = ["/bin/sh", "-c", raw_cmd]
    elif isinstance(raw_cmd, (list, tuple)) and any(str(x) for x in raw_cmd):
        cmd = [str(x) for x in raw_cmd if str(x)]
    else:
        cmd = build_provider_command(
            provider,
            resume_id=resume_id,
            extra_args=extra_args,
            binary=binary,
        )
    spec = SessionSpec(
        name=full,
        cwd=cwd,
        role=role,
        provider=provider,  # type: ignore[arg-type]
        runtime="native-pty",
        view=str(params.get("view") or "terminal"),  # type: ignore[arg-type]
        cols=cols,
        rows=rows,
        command=list(cmd),
        env=env_dict or None,
        resume_id=resume_id,
        ephemeral=ephemeral,
    )
    try:
        meta = get_pty_backend().create(spec)
        meta_dict = meta.to_dict()
        if node_ip:
            meta_dict["node_ip"] = node_ip
        return {"ok": True, "session": meta_dict}
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": str(exc)}


def pty_write(params: dict[str, Any]) -> dict[str, Any]:
    session = str(params.get("session") or "").strip()
    data_b64 = str(params.get("data_b64") or "")
    submit = bool(params.get("submit", False))
    bracketed_paste = bool(params.get("bracketed_paste", False))
    if not session:
        return {"ok": False, "error": "session required"}
    try:
        raw = base64.b64decode(data_b64.encode("ascii"))
        if submit or bracketed_paste:
            client = NativePtyClient(runtime_dir=runtime_dir())
            if hasattr(client, "write_atomic"):
                written = client.write_atomic(
                    session,
                    raw,
                    submit=submit,
                    bracketed_paste=bracketed_paste,
                )
                return {"ok": True, "sent_bytes": int(written)}
        get_pty_backend().write(session, raw)
        return {"ok": True, "sent_bytes": len(raw)}
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": str(exc)}


def pty_resize(params: dict[str, Any]) -> dict[str, Any]:
    session = str(params.get("session") or "").strip()
    cols = max(20, min(400, int(params.get("cols") or 120)))
    rows = max(5, min(200, int(params.get("rows") or 36)))
    pixel_w = max(0, int(params.get("pixel_w") or 0))
    pixel_h = max(0, int(params.get("pixel_h") or 0))
    owner = str(params.get("owner") or "")
    force = bool(params.get("force", True))
    auto = bool(params.get("auto", False))
    try:
        client = NativePtyClient(runtime_dir=runtime_dir())
        if auto and owner:
            client.release_resize(session, owner)
            return {"ok": True, "cols": cols, "rows": rows, "auto": True}
        try:
            res = client.resize(
                session,
                cols,
                rows,
                pixel_w=pixel_w,
                pixel_h=pixel_h,
                owner=owner,
                force=force,
            )
        except TypeError:
            res = client.resize(session, cols, rows, owner=owner, force=force)
        return {"ok": bool(res.get("ok", True)), "cols": cols, "rows": rows, **res}
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": str(exc)}


def pty_kill(params: dict[str, Any]) -> dict[str, Any]:
    session = str(params.get("session") or "").strip()
    if not session:
        return {"ok": False, "error": "session required"}
    try:
        get_pty_backend().kill(session)
        return {"ok": True, "session": session}
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": str(exc)}


def pty_read(params: dict[str, Any]) -> dict[str, Any]:
    session = str(params.get("session") or "").strip()
    if not session:
        return {"ok": False, "error": "session required"}
    if not _pty_sock_exists():
        return {"ok": False, "error": f"session {session!r} not found"}
    lines = max(1, min(5000, int(params.get("lines") or 120)))
    ansi = bool(params.get("ansi", False))
    max_bytes = max(4096, min(2 * 1024 * 1024, int(params.get("max_bytes") or 262144)))
    try:
        return get_pty_backend().read_tail(session, lines=lines, ansi=ansi, max_bytes=max_bytes)
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": str(exc)}


def pty_promote(params: dict[str, Any]) -> dict[str, Any]:
    session = str(params.get("session") or "").strip()
    if not session:
        return {"ok": False, "error": "session required"}
    if not _pty_sock_exists():
        return {"ok": False, "error": f"session {session!r} not found"}
    try:
        return get_pty_backend().promote(session)
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": str(exc)}


def list_all_extra_sessions(_params: dict[str, Any] | None = None) -> dict[str, Any]:
    """Return both structured and native-pty sessions on this node in one call."""
    return {
        "ok": True,
        "structured": chat_sessions().get("sessions", []),
        "native_pty": pty_list().get("sessions", []),
    }


# ------------------------------------------------------------------ multihost & REX ops


def _get_port_tracker():
    global _PORT_TRACKER
    with _PORT_TRACKER_LOCK:
        if _PORT_TRACKER is None:
            from kore.multihost.port_tunnel import PortDiscoveryTracker  # noqa: PLC0415
            _PORT_TRACKER = PortDiscoveryTracker()
        return _PORT_TRACKER


def ports_list(params: dict[str, Any] | None = None) -> dict[str, Any]:
    """REX-28: Discover local TCP listening ports via `/proc/net/tcp*` and track deltas."""
    p = params or {}
    node_key = str(p.get("node_key") or "local")
    proc_root = str(p.get("proc_root") or "/proc")
    try:
        if proc_root != "/proc":
            from kore.multihost.port_tunnel import PortDiscoveryTracker  # noqa: PLC0415
            return PortDiscoveryTracker(proc_root=proc_root).scan(node_key)
        return _get_port_tracker().scan(node_key)
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}", "ports": []}


def upload_chunk(params: dict[str, Any]) -> dict[str, Any]:
    """REX-31: Stage a chunk for atomic file upload on this node."""
    try:
        from kore.multihost.kore_open import get_upload_manager  # noqa: PLC0415
        mgr = get_upload_manager()
        dest_dir = str(params.get("cwd") or params.get("dest_dir") or ".")
        filename = str(params.get("filename") or "")
        upload_id = str(params.get("upload_id") or "")
        data_b64 = str(params.get("data_b64") or "")
        session_key = str(params.get("session_key") or params.get("session") or "default")
        mode = int(params["mode"]) if params.get("mode") is not None else None
        mtime = float(params["mtime"]) if params.get("mtime") is not None else None
        return mgr.upload_chunk(
            upload_id=upload_id,
            dest_dir=dest_dir,
            filename=filename,
            data_b64=data_b64,
            session_key=session_key,
            mode=mode,
            mtime=mtime,
        )
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}


def upload_commit(params: dict[str, Any]) -> dict[str, Any]:
    """REX-31: Atomically commit a staged upload via `os.replace`."""
    upload_id = str(params.get("upload_id") or "").strip()
    if not upload_id:
        return {"ok": False, "error": "upload_id required"}
    try:
        from kore.multihost.kore_open import get_upload_manager  # noqa: PLC0415
        return get_upload_manager().upload_commit(upload_id)
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}


def upload_abort(params: dict[str, Any]) -> dict[str, Any]:
    """REX-31: Abort and remove a staged upload temp file."""
    upload_id = str(params.get("upload_id") or "").strip()
    if not upload_id:
        return {"ok": False, "error": "upload_id required"}
    try:
        from kore.multihost.kore_open import get_upload_manager  # noqa: PLC0415
        return {"ok": get_upload_manager().upload_abort(upload_id), "upload_id": upload_id}
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}


def ssh_agent_bind(params: dict[str, Any]) -> dict[str, Any]:
    """REX-29: Live-rebind or query per-session virtual `SSH_AUTH_SOCK`."""
    session_key = str(params.get("session_key") or params.get("session") or "").strip()
    if not session_key:
        return {"ok": False, "error": "session_key required"}
    target_sock = params.get("target_sock")
    try:
        from kore.multihost.port_tunnel import get_port_tunnel_manager  # noqa: PLC0415
        mgr = get_port_tunnel_manager()
        sock_path = mgr.virtual_ssh_auth_sock(session_key)
        if "target_sock" in params:
            mgr.bind_ssh_agent(session_key, None if target_sock is None else str(target_sock))
        return {
            "ok": True,
            "session_key": session_key,
            "virtual_sock": sock_path,
            "target_sock": None if target_sock is None else str(target_sock),
        }
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}


def tunnels_list(params: dict[str, Any] | None = None) -> dict[str, Any]:
    """REX-27: List first-class Tunnel Blocks managed on this node."""
    try:
        from kore.multihost.port_tunnel import get_port_tunnel_manager  # noqa: PLC0415
        include_stopped = bool((params or {}).get("include_stopped", False))
        return {"ok": True, "tunnels": get_port_tunnel_manager().list_tunnels(include_stopped=include_stopped)}
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}", "tunnels": []}


def tunnel_create(params: dict[str, Any]) -> dict[str, Any]:
    """REX-27: Create (or adopt orphaned) `-L`/`-R` tunnel block."""
    try:
        from kore.multihost.port_tunnel import get_port_tunnel_manager  # noqa: PLC0415
        mgr = get_port_tunnel_manager()
        rec = mgr.create_tunnel(
            str(params.get("node_ip") or ""),
            direction=str(params.get("direction") or "L"),
            bind_port=int(params.get("bind_port") or 0),
            target_host=str(params.get("target_host") or "127.0.0.1"),
            target_port=int(params.get("target_port") or 0),
            ephemeral_oauth=bool(params.get("ephemeral_oauth", False)),
            bind_host=str(params.get("bind_host") or "127.0.0.1"),
            unix_bind_path=str(params.get("unix_bind_path") or ""),
            unix_target_path=str(params.get("unix_target_path") or ""),
            owner_session=str(params.get("owner_session") or ""),
            start_forwarder=bool(params.get("start_forwarder", True)),
            ttl_s=float(params.get("ttl_s") or 0.0),
        )
        return {"ok": True, "tunnel": rec.to_dict()}
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}


def tunnel_close(params: dict[str, Any]) -> dict[str, Any]:
    """REX-27: Close a managed tunnel block."""
    tid = str(params.get("tunnel_id") or "").strip()
    if not tid:
        return {"ok": False, "error": "tunnel_id required"}
    try:
        from kore.multihost.port_tunnel import get_port_tunnel_manager  # noqa: PLC0415
        return {"ok": get_port_tunnel_manager().close_tunnel(tid), "tunnel_id": tid}
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}


def _pty_daemon_rpc(op: str, payload: dict[str, Any]) -> dict[str, Any]:
    """Direct bridge to PtyDaemon ops (`own_block`, `close`, `undo_close`, `events_since`)."""
    if not _pty_sock_exists():
        return {"ok": False, "error": "native-pty daemon not running"}
    try:
        client = NativePtyClient(runtime_dir=runtime_dir())
        rpc_fn = getattr(client, "_rpc", None)
        if callable(rpc_fn):
            res = rpc_fn({"op": op, **payload})
            return res if isinstance(res, dict) else {"ok": True, "result": res}
        return {"ok": False, "error": f"NativePtyClient does not support op {op!r}"}
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}


def pty_own_block(params: dict[str, Any]) -> dict[str, Any]:
    """Forward per-block ownership queue action (`take`/`request`/`disown`) to PtyDaemon."""
    session = str(params.get("session") or "").strip()
    if not session:
        return {"ok": False, "error": "session required"}
    if not _pty_sock_exists():
        return {"ok": False, "error": "native-pty daemon not running"}
    try:
        client = NativePtyClient(runtime_dir=runtime_dir())
        return client.own_block(
            session,
            client_id=str(params.get("client_id") or ""),
            action=str(params.get("action") or "take"),
            cols=int(params.get("cols") or 0),
            rows=int(params.get("rows") or 0),
            pixel_w=int(params.get("pixel_w") or 0),
            pixel_h=int(params.get("pixel_h") or 0),
        )
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}


def pty_close(params: dict[str, Any]) -> dict[str, Any]:
    """Soft-close (undoable_for_secs > 0) or immediately close a native-pty session."""
    session = str(params.get("session") or "").strip()
    if not session:
        return {"ok": False, "error": "session required"}
    if not _pty_sock_exists():
        return {"ok": False, "error": "native-pty daemon not running"}
    secs = max(0, min(600, int(params.get("undoable_for_secs") or 0)))
    try:
        client = NativePtyClient(runtime_dir=runtime_dir())
        return client.close_session(session, undoable_for_secs=secs)
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}


def pty_list_undoable(_params: dict[str, Any] | None = None) -> dict[str, Any]:
    """List native-pty sessions currently held in the undo-close grace window."""
    if not _pty_sock_exists():
        return {"ok": True, "entries": []}
    try:
        client = NativePtyClient(runtime_dir=runtime_dir())
        entries = client.list_undoable()
        return {"ok": True, "entries": entries}
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}", "entries": []}


def pty_undo_close(params: dict[str, Any]) -> dict[str, Any]:
    """Forward undo-close (`close` / `restore` / `list`) action to PtyDaemon."""
    action = str(params.get("action") or "restore").strip().lower()
    if action == "close":
        return pty_close(params)
    if action == "list":
        return pty_list_undoable(params)
    target = str(params.get("undo_id") or params.get("session") or "").strip()
    if not target:
        return {"ok": False, "error": "undo_id or session required"}
    if not _pty_sock_exists():
        return {"ok": False, "error": "native-pty daemon not running"}
    try:
        client = NativePtyClient(runtime_dir=runtime_dir())
        return client.undo_close(target)
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}


def pty_activity(params: dict[str, Any] | None = None) -> dict[str, Any]:
    """Query OSC 7501 activity records held by PtyDaemon."""
    if not _pty_sock_exists():
        return {"ok": True, "records": []}
    try:
        client = NativePtyClient(runtime_dir=runtime_dir())
        return client.activity(str((params or {}).get("session") or ""))
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}", "records": []}


def pty_activity_ack(params: dict[str, Any]) -> dict[str, Any]:
    """Ack/clear an OSC 7501 activity record on PtyDaemon."""
    session = str(params.get("session") or "").strip()
    if not session:
        return {"ok": False, "error": "session required"}
    if not _pty_sock_exists():
        return {"ok": False, "error": "native-pty daemon not running"}
    try:
        client = NativePtyClient(runtime_dir=runtime_dir())
        rec_id = params.get("record_id")
        return client.activity_ack(session, record_id=None if rec_id is None else str(rec_id))
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}


def pty_events_since(params: dict[str, Any]) -> dict[str, Any]:
    """Forward `since_seq` incremental read query to PtyDaemon when available."""
    session = str(params.get("session") or "").strip()
    if not session:
        return {"ok": False, "error": "session required"}
    since_seq = max(0, int(params.get("since_seq") or 0))
    return _pty_daemon_rpc("pty_events_since", {
        "session": session,
        "since_seq": since_seq,
    })


def pty_snapshot(params: dict[str, Any]) -> dict[str, Any]:
    """Fetch a viewport-first snapshot (with mode_bits & scrollback) from PtyDaemon."""
    session = str(params.get("session") or "").strip()
    if not session:
        return {"ok": False, "error": "session required"}
    if not _pty_sock_exists():
        return {"ok": False, "error": "native-pty daemon not running"}
    compress = bool(params.get("compress", True))
    fmt = str(params.get("format") or params.get("fmt") or "wire")
    try:
        client = NativePtyClient(runtime_dir=runtime_dir())
        if hasattr(client, "snapshot"):
            return client.snapshot(session, compress=compress, fmt=fmt)
        return _pty_daemon_rpc("snapshot", {"session": session, "compress": compress, "format": fmt})
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}


def pty_format_slice(params: dict[str, Any]) -> dict[str, Any]:
    """Format a bounded viewport/scrollback slice from PtyDaemon."""
    session = str(params.get("session") or "").strip()
    if not session:
        return {"ok": False, "error": "session required"}
    if not _pty_sock_exists():
        return {"ok": False, "error": "native-pty daemon not running"}
    mode = str(params.get("mode") or "viewport")
    lines = max(1, min(10000, int(params.get("lines") or 120)))
    ansi = bool(params.get("ansi", False))
    max_bytes = max(4096, min(8 * 1024 * 1024, int(params.get("max_bytes") or 262144)))
    inline_limit = max(4096, min(8 * 1024 * 1024, int(params.get("inline_limit") or 524288)))
    try:
        client = NativePtyClient(runtime_dir=runtime_dir())
        if hasattr(client, "format_slice"):
            return client.format_slice(
                session,
                mode=mode,
                lines=lines,
                ansi=ansi,
                max_bytes=max_bytes,
                inline_limit=inline_limit,
            )
        return _pty_daemon_rpc("format", {
            "session": session,
            "mode": mode,
            "lines": lines,
            "ansi": ansi,
            "max_bytes": max_bytes,
            "inline_limit": inline_limit,
        })
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}


def pty_blob_read(params: dict[str, Any]) -> dict[str, Any]:
    """Read a UTF-8 boundary-safe chunk from PtyDaemon's BlobStore."""
    blob_id = str(params.get("blob_id") or "").strip()
    if not blob_id:
        return {"ok": False, "error": "blob_id required"}
    if not _pty_sock_exists():
        return {"ok": False, "error": "native-pty daemon not running"}
    offset = max(0, int(params.get("offset") or 0))
    max_bytes = max(1, min(4 * 1024 * 1024, int(params.get("max_bytes") or 65536)))
    try:
        client = NativePtyClient(runtime_dir=runtime_dir())
        if hasattr(client, "blob_read"):
            return client.blob_read(blob_id, offset=offset, max_bytes=max_bytes)
        return _pty_daemon_rpc("blob_read", {"blob_id": blob_id, "offset": offset, "max_bytes": max_bytes})
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}


def pty_client_disconnect(params: dict[str, Any]) -> dict[str, Any]:
    """Notify PtyDaemon that a WS client disconnected (starts ownership grace timer)."""
    client_id = str(params.get("client_id") or "").strip()
    if not client_id:
        return {"ok": False, "error": "client_id required"}
    if not _pty_sock_exists():
        return {"ok": True, "disconnected": False}
    grace_s = float(params.get("grace_s") if params.get("grace_s") is not None else 60.0)
    try:
        client = NativePtyClient(runtime_dir=runtime_dir())
        if hasattr(client, "client_disconnect"):
            return client.client_disconnect(client_id, grace_s=grace_s)
        return _pty_daemon_rpc("pty_client_disconnect", {"client_id": client_id, "grace_s": grace_s})
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}


def pty_client_reconnect(params: dict[str, Any]) -> dict[str, Any]:
    """Notify PtyDaemon that a WS client reconnected (cancels ownership grace timer)."""
    client_id = str(params.get("client_id") or "").strip()
    if not client_id:
        return {"ok": False, "error": "client_id required"}
    if not _pty_sock_exists():
        return {"ok": True, "reconnected": False}
    try:
        client = NativePtyClient(runtime_dir=runtime_dir())
        if hasattr(client, "client_reconnect"):
            return client.client_reconnect(client_id)
        return _pty_daemon_rpc("pty_client_reconnect", {"client_id": client_id})
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}


# ------------------------------------------------------------------ explicit router


_DISPATCH_TABLE = {
    "chat_history": chat_history,
    "chat_delta": chat_delta,
    "chat_subagent_history": chat_subagent_history,
    "chat_capabilities": chat_capabilities,
    "chat_sessions": chat_sessions,
    "chat_create": chat_create,
    "chat_send": chat_send,
    "chat_cancel": chat_cancel,
    "chat_permission": chat_permission,
    "chat_set_mode": chat_set_mode,
    "chat_set_model": chat_set_model,
    "chat_compact": chat_compact,
    "chat_steer": chat_steer,
    "chat_models": chat_models,
    "chat_stop": chat_stop,
    "chat_handoff_to_structured": chat_handoff_to_structured,
    "chat_handoff_to_terminal": chat_handoff_to_terminal,
    "pty_list": pty_list,
    "pty_create": pty_create,
    "pty_write": pty_write,
    "pty_resize": pty_resize,
    "pty_read": pty_read,
    "pty_promote": pty_promote,
    "pty_kill": pty_kill,
    "pty_close": pty_close,
    "pty_own_block": pty_own_block,
    "pty_undo_close": pty_undo_close,
    "pty_list_undoable": pty_list_undoable,
    "pty_activity": pty_activity,
    "pty_activity_ack": pty_activity_ack,
    "pty_events_since": pty_events_since,
    "pty_snapshot": pty_snapshot,
    "pty_format_slice": pty_format_slice,
    "pty_blob_read": pty_blob_read,
    "pty_client_disconnect": pty_client_disconnect,
    "pty_client_reconnect": pty_client_reconnect,
    "list_extra_sessions": list_all_extra_sessions,
    "ports_list": ports_list,
    "upload_chunk": upload_chunk,
    "upload_commit": upload_commit,
    "upload_abort": upload_abort,
    "ssh_agent_bind": ssh_agent_bind,
    "tunnels_list": tunnels_list,
    "tunnel_create": tunnel_create,
    "tunnel_close": tunnel_close,
}


def dispatch(op: str, params: dict[str, Any] | None = None) -> dict[str, Any]:
    fn = _DISPATCH_TABLE.get(op)
    if fn is None:
        return {"ok": False, "error": f"unknown runtime op {op!r}"}
    return fn(dict(params or {}))
