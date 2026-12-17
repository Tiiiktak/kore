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
import binascii
import json
import os
import re
import shutil
import subprocess
import tempfile
import threading
import time
from typing import Any

from kore.protocols.entity_ids import detect_local_node_ip, normalize_node_ip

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
    collect_descendant_processes,
    inspect_tmux_pane as inspect_pane_process,
    resolve_pane_binding,
    scan_proc_children,
)
from kore.chat.registry import read_chat_delta, read_chat_history
from kore.chat.subagents import list_session_subagents, resolve_subagent_transcript
from kore.chat.tmux_probe import (
    inspect_tmux_pane,
    parse_draft,
    parse_footer_meta,
    parse_prompt_screen,
    parse_spinner,
    send_tmux_screen_action,
)
from kore.providers.base import (
    BoundTerminalInfo,
    TerminalProcessSnapshot,
    normalize_fg_process,
    read_pid_start_ticks,
    read_proc_boot_time,
    read_proc_start_epoch,
)
from kore.providers.drivers import get_default_registry, normalize_provider_extra_roots
from kore.providers.session_binder import (
    ExclusiveClaimTable,
    extract_prompt_and_title,
    get_node_session_binder,
    resolve_display_title,
)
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
_CAP_IN_FLIGHT: threading.Event | None = None
_CAP_TTL_S = 60.0

_PORT_TRACKER_LOCK = threading.Lock()
_PORT_TRACKER: Any = None

_PANE_CLEAN_RE = re.compile(r"[^A-Za-z0-9_-]")
_SAFE_HOOK_SESSION_RE = re.compile(r"^[A-Za-z0-9._:-]{1,128}\Z")
_ENUM_TLS = threading.local()


def _safe_int(val: Any, default: int = 0) -> int:
    try:
        return int(val)
    except (TypeError, ValueError):
        return default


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


def _pty_daemon_reloading(*, max_age_s: float = 15.0) -> bool:
    """Return True while a daemon reload marker is fresh (< max_age_s)."""
    try:
        marker = os.path.join(pty_runtime_dir(runtime_dir()), "daemon.reloading")
        st = os.stat(marker)
    except OSError:
        return False
    try:
        return (time.time() - float(st.st_mtime)) < float(max_age_s)
    except (TypeError, ValueError):
        return False


def _pty_daemon_alive_on_host() -> bool:
    """Authoritative lock/pidfile probe via Slice-2 native_pty helper when available."""
    try:
        from kore.backends import native_pty as _npty  # noqa: PLC0415
        probe = getattr(_npty, "_probe_existing_daemon", None)
        if callable(probe):
            alive, _pid, _reason = probe(pty_runtime_dir(runtime_dir()))
            return bool(alive)
    except Exception:  # noqa: BLE001
        pass
    return False


def _pty_client(*, auto_start: bool = False) -> NativePtyClient:
    """Create a NativePtyClient defaulting to `auto_start=False` for all non-create ops."""
    local_ip = detect_local_node_ip()
    try:
        return NativePtyClient(runtime_dir=runtime_dir(), node_ip=local_ip, auto_start=auto_start)
    except TypeError:
        try:
            return NativePtyClient(runtime_dir=runtime_dir(), auto_start=auto_start)
        except TypeError:
            return NativePtyClient(runtime_dir=runtime_dir())


def get_pty_backend() -> NativePtyBackend:
    local_ip = detect_local_node_ip()
    try:
        return NativePtyBackend(runtime_dir=runtime_dir(), node_ip=local_ip)
    except TypeError:
        return NativePtyBackend(runtime_dir=runtime_dir())


def _safe_hook_path(sdir: str, filename: str) -> str | None:
    if not sdir or not filename or "/" in filename or "\\" in filename or ".." in filename or "\x00" in filename:
        return None
    base_real = os.path.realpath(sdir)
    cand = os.path.join(sdir, filename)
    cand_real = os.path.realpath(cand)
    if cand_real != base_real and not cand_real.startswith(base_real + os.sep):
        return None
    return cand


def _read_hook_binding(session: str, pane_id: str = "") -> dict[str, Any]:
    """Read host-local hook metadata for a tmux session (and optional pane)."""
    if (
        not isinstance(session, str)
        or not session
        or "/" in session
        or "\\" in session
        or ".." in session
        or "\x00" in session
        or not _SAFE_HOOK_SESSION_RE.match(session)
    ):
        return {}
    sdir = agent_state_dir()
    candidates: list[str] = []
    if pane_id:
        clean = _PANE_CLEAN_RE.sub("", pane_id.lstrip("%"))
        if clean:
            p = _safe_hook_path(sdir, f"{session}__p{clean}.json")
            if p:
                candidates.append(p)
    p_base = _safe_hook_path(sdir, f"{session}.json")
    if p_base:
        candidates.append(p_base)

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


_PTY_KEY_BYTES: dict[str, bytes] = {
    "1": b"1",
    "2": b"2",
    "3": b"3",
    "4": b"4",
    "5": b"5",
    "6": b"6",
    "7": b"7",
    "8": b"8",
    "9": b"9",
    "Escape": b"\x1b",
    "Enter": b"\r",
    "Up": b"\x1b[A",
    "Down": b"\x1b[B",
    "Right": b"\x1b[C",
    "Left": b"\x1b[D",
    "Tab": b"\t",
    "BTab": b"\x1b[Z",
    "C-c": b"\x03",
    "accept": b"1",
    "acceptForSession": b"2",
    "acceptAlways": b"2",
    "decline": b"\x1b",
    "cancel": b"\x1b",
    "allow": b"1",
    "approve": b"1",
    "allow_once": b"1",
    "allow_always": b"2",
    "deny": b"\x1b",
    "reject": b"\x1b",
    "reject_once": b"\x1b",
    "reject_always": b"\x1b",
}
_SHELL_FG_RE = re.compile(r"^-?(bash|zsh|sh|fish|dash|csh|tcsh|ksh|ash)$", re.IGNORECASE)
_ANSI_STRIP_RE = re.compile(r"\x1b\[[0-9;:?]*[A-Za-z]|\x1b\][^\x07]*\x07|\x1b[()][AB012]")


def _read_all_hook_bindings() -> dict[str, dict[str, Any]]:
    """Read all host-local `agent-state/*.json` records in one scan."""
    sdir = agent_state_dir()
    out: dict[str, dict[str, Any]] = {}
    if not sdir or not os.path.isdir(sdir):
        return out
    try:
        entries = list(os.scandir(sdir))
    except OSError:
        return out
    for entry in entries:
        if not entry.name.endswith(".json"):
            continue
        try:
            with open(entry.path, encoding="utf-8") as fh:
                rec = json.load(fh)
            if isinstance(rec, dict):
                out[entry.name[:-5]] = rec
        except (OSError, ValueError):
            continue
    return out


def _read_proc_cwd_safe(pid: int, proc_root: str = "/proc") -> str:
    if not isinstance(pid, int) or pid <= 0 or not proc_root:
        return ""
    try:
        return os.readlink(os.path.join(proc_root, str(pid), "cwd"))
    except OSError:
        return ""


def _build_snapshot_timing(
    pids: tuple[int, ...],
    *,
    proc_root: str = "/proc",
    btime: float = 0.0,
) -> tuple[dict[int, int], dict[int, float]]:
    ticks_map: dict[int, int] = {}
    epoch_map: dict[int, float] = {}
    for pid in pids:
        t = read_pid_start_ticks(pid, proc_root=proc_root)
        if t > 0:
            ticks_map[pid] = t
            if btime > 0.0:
                ep = read_proc_start_epoch(pid, proc_root=proc_root, btime=btime)
                if ep > 0.0:
                    epoch_map[pid] = ep
    return ticks_map, epoch_map


def inspect_pty_session(
    session: str,
    *,
    pty_info: dict[str, Any] | None = None,
    children_map: dict[int, list[int]] | None = None,
    proc_root: str = "/proc",
    btime: float | None = None,
) -> TerminalProcessSnapshot | None:
    """Build a unified `TerminalProcessSnapshot` for a live `native-pty` session."""
    info = pty_info
    if info is None:
        if not session or not _pty_sock_exists():
            return None
        try:
            client = _pty_client(auto_start=False)
            info = client.info(session)
        except Exception:  # noqa: BLE001
            return None
    if not isinstance(info, dict) or not info:
        return None
    status = str(info.get("status") or "running").strip().lower()
    is_dormant = status == "dormant" or bool(info.get("dormant"))
    if status not in ("running", "alive", "active", "", "dormant") and not is_dormant:
        return None

    name = str(info.get("name") or session).strip()
    root_pid = 0 if is_dormant else _safe_int(info.get("pid") or info.get("root_pid") or 0)
    fg_pid = 0 if is_dormant else (_safe_int(info.get("fg_pid") or 0) or root_pid)
    desc_pids, desc_cmds = (
        collect_descendant_processes(root_pid, proc_root=proc_root, children_map=children_map)
        if root_pid > 0
        else ((), {})
    )
    boot = read_proc_boot_time(proc_root) if btime is None else btime
    ticks_map, epoch_map = _build_snapshot_timing(desc_pids, proc_root=proc_root, btime=boot)

    live_cwd = str(
        info.get("live_cwd")
        or info.get("resolved_cwd")
        or ("" if is_dormant else _read_proc_cwd_safe(fg_pid, proc_root))
        or ("" if is_dormant else _read_proc_cwd_safe(root_pid, proc_root))
        or info.get("cwd")
        or ""
    ).strip()
    fg_proc = str(info.get("fg_process") or "").strip()
    if not fg_proc:
        if fg_pid and fg_pid in desc_cmds:
            fg_proc = normalize_fg_process(desc_cmds[fg_pid])
        elif root_pid and root_pid in desc_cmds:
            fg_proc = normalize_fg_process(desc_cmds[root_pid])
        else:
            fg_proc = str(
                info.get("detected_provider") or info.get("provider") or "shell"
            ).strip()

    return TerminalProcessSnapshot(
        session=name,
        runtime="native-pty",
        entity_id=str(info.get("entity_id") or "").strip(),
        root_pid=root_pid,
        fg_pid=fg_pid,
        fg_process=fg_proc,
        live_cwd=live_cwd,
        pane_id="",
        title=str(info.get("title") or "").strip(),
        command=fg_proc,
        descendant_pids=desc_pids,
        descendant_commands=desc_cmds,
        descendant_start_ticks=ticks_map,
        descendant_start_epoch=epoch_map,
    )


def probe_pty_screen(
    session: str,
    *,
    fg_cmd: str = "",
    hook_state: str = "idle",
    provider: str = "",
) -> dict[str, Any]:
    """Backend-agnostic live screen probe for `native-pty` (spinner, draft, prompt menu, footer)."""
    is_shell_provider = not provider or provider.strip().lower() == "shell"
    if is_shell_provider and fg_cmd and _SHELL_FG_RE.match(fg_cmd.strip()):
        return {
            "live": True,
            "cmd": fg_cmd.strip(),
            "away": {"cmd": fg_cmd.strip(), "shell": True},
            "status": "idle",
            "spinner": None,
            "terminal_draft": "",
            "prompt_screen": None,
            "permission_mode": "",
            "context_pct": None,
        }
    rd = pty_read({"session": session, "lines": 60, "ansi": True})
    if not isinstance(rd, dict) or not rd.get("ok"):
        return {
            "live": False,
            "cmd": fg_cmd,
            "away": None,
            "status": hook_state if hook_state in ("busy", "waiting", "idle") else "idle",
            "spinner": None,
            "terminal_draft": "",
            "prompt_screen": None,
            "permission_mode": "",
            "context_pct": None,
        }
    ansi_cap = str(rd.get("text") or "")
    plain_cap = _ANSI_STRIP_RE.sub("", ansi_cap)
    spin = parse_spinner(plain_cap)
    scr = parse_prompt_screen(plain_cap)
    dr = parse_draft(ansi_cap)
    mode, ctx_pct = parse_footer_meta(plain_cap)
    tail_low = "\n".join(plain_cap.splitlines()[-6:]).lower() if plain_cap else ""
    if scr is not None:
        status = "waiting"
    elif spin is not None:
        status = "busy"
    elif dr is not None:
        status = "idle"
    elif "esc to interrupt" in tail_low:
        status = "busy"
    else:
        status = hook_state if hook_state in ("busy", "waiting", "idle") else "idle"
    return {
        "live": True,
        "cmd": fg_cmd,
        "away": None,
        "status": status,
        "spinner": spin,
        "terminal_draft": dr or "",
        "prompt_screen": scr,
        "permission_mode": mode,
        "context_pct": ctx_pct,
    }


def send_pty_screen_action(session: str, option_id: str) -> dict[str, Any]:
    """Deliver interactive Chat View menu/permission/draft actions to a `native-pty` session."""
    act = (option_id or "").strip()
    if act == "clear-draft":
        # Match tmux_probe safety: only clear when draft is non-empty and agent is NOT busy
        # (prevents aborting an active turn or opening Claude's rewind menu on empty input).
        before = probe_pty_screen(session)
        if not before.get("terminal_draft") or before.get("spinner") or before.get("status") == "busy":
            return {
                "ok": False,
                "runtime": "native-pty",
                "action": act,
                "error": "cannot clear draft while agent is busy or draft is empty",
            }
        esc_b64 = base64.b64encode(b"\x1b").decode("ascii")
        r1 = pty_write({"session": session, "data_b64": esc_b64})
        if not r1.get("ok"):
            return r1
        time.sleep(0.25)
        r2 = pty_write({"session": session, "data_b64": esc_b64})
        if not r2.get("ok"):
            return r2
        after = probe_pty_screen(session)
        cleared = not bool(after.get("terminal_draft"))
        return {"ok": cleared, "runtime": "native-pty", "action": act}
    if act == "send-draft":
        raw = b"\r"
    elif act in _PTY_KEY_BYTES:
        raw = _PTY_KEY_BYTES[act]
    else:
        return {"ok": False, "error": f"unsupported pty screen action {act!r}"}
    res = pty_write({
        "session": session,
        "data_b64": base64.b64encode(raw).decode("ascii"),
    })
    if not res.get("ok"):
        return res
    return {"ok": True, "runtime": "native-pty", "action": act}


def _collect_structured_external_claimed(
    structured_rows: list[dict[str, Any]] | None = None,
) -> set[str]:
    """Collect transcript/session claim keys held by active structured sessions on this node."""
    rows = structured_rows
    if rows is None:
        try:
            rows = list(chat_sessions().get("sessions") or [])
        except Exception:  # noqa: BLE001
            rows = []
    reg = get_default_registry()
    claimed: set[str] = set()
    for sr in rows or []:
        if not isinstance(sr, dict):
            continue
        state = str(sr.get("state") or "").strip().lower()
        if state in ("ended", "dead", "stopped"):
            continue
        raw_prov = str(sr.get("detected_provider") or sr.get("provider") or "").strip()
        prov = reg.resolve_id(raw_prov) or raw_prov.lower()
        sid = str(sr.get("provider_session_id") or sr.get("bound_session_id") or "").strip()
        tp = str(sr.get("bound_transcript_path") or sr.get("transcript_path") or "").strip()
        key = ExclusiveClaimTable.make_key(prov, sid, tp)
        if key:
            claimed.add(key)
        if tp:
            claimed.add(os.path.realpath(os.path.expanduser(tp)))
    return claimed


def _bound_info_to_dict(
    info: BoundTerminalInfo,
    *,
    extra_roots: list[str] | None = None,
) -> dict[str, Any]:
    row = {
        "session": info.session,
        "entity_id": info.entity_id,
        "runtime": info.runtime,
        "live_cwd": info.live_cwd,
        "fg_pid": info.fg_pid or None,
        "fg_process": info.fg_process,
        "detected_provider": info.detected_provider,
        "agent_pid": info.agent_pid,
        "agent_start_ticks": info.agent_start_ticks,
        "bound_session_id": info.bound_session_id,
        "provider_session_id": info.bound_session_id,
        "bound_transcript_path": info.bound_transcript_path,
        "binding_confidence": info.binding_confidence,
        "binding_source": info.binding_source,
        "binding_verified": info.binding_verified,
        "first_prompt": info.first_prompt,
        "generated_title": info.generated_title,
        "title_source": info.title_source,
        "pane_id": info.pane_id,
        "has_transcript": info.has_transcript,
        "chat_capable": info.chat_capable,
        "native_title": info.native_title,
        "state": info.state,
        "state_since": info.state_since,
        "state_detail": info.state_detail,
    }
    if extra_roots is not None:
        row["extra_roots"] = list(extra_roots)
    return row


def _resolve_transcript_binding(
    session: str,
    *,
    pane: str = "",
    provider: str = "",
    cwd: str = "",
    screen_text: str = "",
) -> dict[str, Any]:
    """Resolve terminal transcript binding via a single full-universe `list_bound_terminals` pass."""
    bound = list_bound_terminals({
        "include_tmux": True,
        "include_pty": True,
        "target_session": session,
        "target_pane": pane,
        "target_provider": provider,
        "screen_text": screen_text,
    })
    pty_map = bound.get("native_pty") if isinstance(bound, dict) else None
    tmux_map = bound.get("tmux") if isinstance(bound, dict) else None

    row: dict[str, Any] | None = None
    is_pty = False
    if isinstance(pty_map, dict) and session in pty_map:
        row = pty_map[session]
        is_pty = True
    elif isinstance(tmux_map, dict) and session in tmux_map:
        row = tmux_map[session]
        is_pty = False

    if isinstance(row, dict):
        det_prov = str(row.get("detected_provider") or provider or "shell")
        bound_sid = str(row.get("bound_session_id") or row.get("provider_session_id") or "")
        bound_tp = str(row.get("bound_transcript_path") or "")
        extra_roots = list(row.get("extra_roots") or normalize_provider_extra_roots(det_prov))
        return {
            "provider": det_prov,
            "provider_session_id": bound_sid,
            "bound_session_id": bound_sid,
            "transcript_path": bound_tp,
            "bound_transcript_path": bound_tp,
            "cwd": str(row.get("live_cwd") or cwd or ""),
            "state": str(row.get("state") or "idle"),
            "pane_id": "" if is_pty else str(row.get("pane_id") or pane or ""),
            "source": str(row.get("binding_source") or "unbound"),
            "verified": bool(row.get("binding_verified", False)),
            "binding_confidence": str(row.get("binding_confidence") or "none"),
            "session_title": str(row.get("native_title") or row.get("generated_title") or ""),
            "first_prompt": str(row.get("first_prompt") or ""),
            "generated_title": str(row.get("generated_title") or ""),
            "title_source": str(row.get("title_source") or "cwd"),
            "fg_process": str(row.get("fg_process") or ""),
            "fg_pid": row.get("fg_pid") or 0,
            "extra_roots": extra_roots,
            "is_pty": is_pty,
        }

    # Preserve non-shell provider & last verified binding for exited/dormant native-pty sessions
    # (which inspect_pty_session skips once status == "exited") so chat history stays readable!
    binder = get_node_session_binder()
    pinfo_res = pty_info({"session": session}) if _pty_sock_exists() else None
    pmeta = pinfo_res.get("session") if isinstance(pinfo_res, dict) and pinfo_res.get("ok") else None
    if isinstance(pmeta, dict):
        last_known = binder.last_known_for(
            str(pmeta.get("entity_id") or ""),
            session=session,
            runtime="native-pty",
        )
        raw_prov = str(
            pmeta.get("detected_provider")
            or (last_known.get("detected_provider") if last_known else "")
            or pmeta.get("provider")
            or provider
            or ""
        ).strip().lower()
        if raw_prov and raw_prov != "shell":
            bound_sid = str(
                pmeta.get("bound_session_id")
                or pmeta.get("provider_session_id")
                or (last_known.get("bound_session_id") if last_known else "")
                or ""
            )
            bound_tp = str(
                pmeta.get("bound_transcript_path")
                or pmeta.get("transcript_path")
                or (last_known.get("bound_transcript_path") if last_known else "")
                or ""
            )
            if bound_tp and not os.path.isfile(bound_tp):
                bound_tp = ""
            b_conf = str(
                pmeta.get("binding_confidence")
                or (last_known.get("binding_confidence") if last_known else "")
                or "none"
            )
            b_src = str(
                (last_known.get("binding_source") if last_known else "")
                or ("preserved_post_exit" if (bound_tp or bound_sid) else "declared_provider")
            )
            b_ver = bool(
                (last_known.get("binding_verified") if last_known else False)
                or bool(bound_tp)
            )
            eff_cwd = str(pmeta.get("live_cwd") or pmeta.get("resolved_cwd") or pmeta.get("cwd") or cwd or "")
            fp = str(pmeta.get("first_prompt") or (last_known.get("first_prompt") if last_known else "") or "")
            nt = str(pmeta.get("generated_title") or (last_known.get("native_title") if last_known else "") or "")
            gen_title, title_src = resolve_display_title(
                native_title=nt,
                first_prompt=fp,
                cwd=eff_cwd,
                session_name=session,
            )
            extra_roots = normalize_provider_extra_roots(raw_prov)
            return {
                "provider": raw_prov,
                "provider_session_id": bound_sid,
                "bound_session_id": bound_sid,
                "transcript_path": bound_tp,
                "bound_transcript_path": bound_tp,
                "cwd": eff_cwd,
                "state": "idle",
                "pane_id": "",
                "source": b_src,
                "verified": b_ver,
                "binding_confidence": b_conf,
                "session_title": nt or gen_title,
                "first_prompt": fp,
                "generated_title": gen_title,
                "title_source": title_src,
                "fg_process": str(pmeta.get("fg_process") or ""),
                "fg_pid": pmeta.get("fg_pid") or 0,
                "extra_roots": extra_roots,
                "is_pty": True,
            }

    # Fallback when session is absent from both live native-pty and live tmux (e.g. exited/hook-only).
    hook = _read_hook_binding(session, pane)
    live_sessions = _live_tmux_sessions()
    sdir = agent_state_dir()
    binding = resolve_pane_binding(
        session,
        pane=pane,
        snapshot=None,
        hook_meta=hook,
        agent_state_dir=sdir,
        screen_text=screen_text,
        live_sessions=live_sessions,
        provider_hint=provider,
        cwd_hint=cwd,
    )
    hook_state_eff = "idle"
    if binding.provider != "shell" and hook:
        raw_hstate = str(hook.get("state") or "idle").strip().lower()
        h_prov = str(hook.get("agent") or hook.get("provider") or "").strip().lower()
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

    extra_roots = normalize_provider_extra_roots(binding.provider)
    fp, nt = (
        extract_prompt_and_title(
            binding.provider,
            binding.transcript_path,
            session_id=binding.provider_session_id,
            extra_roots=extra_roots,
        )
        if (binding.transcript_path or binding.provider_session_id) and binding.provider != "shell"
        else ("", "")
    )
    nt = binding.session_title or nt
    gen_title, title_src = resolve_display_title(
        native_title=nt,
        first_prompt=fp,
        cwd=binding.cwd or cwd,
        session_name=session,
    )
    conf_map = {
        "proc_session_file": "fd",
        "proc_fd": "fd",
        "proc_cmdline": "cmdline",
        "hook_pane": "hook",
        "screen_verified_cwd": "correlated",
        "single_cwd_candidate": "correlated",
    }
    return {
        "provider": binding.provider,
        "provider_session_id": binding.provider_session_id,
        "bound_session_id": binding.provider_session_id,
        "transcript_path": binding.transcript_path,
        "bound_transcript_path": binding.transcript_path,
        "cwd": binding.cwd,
        "state": hook_state_eff,
        "pane_id": binding.pane_id,
        "source": binding.source,
        "verified": binding.verified,
        "binding_confidence": conf_map.get(binding.source, "none"),
        "session_title": nt,
        "first_prompt": fp,
        "generated_title": gen_title,
        "title_source": title_src,
        "fg_process": "",
        "fg_pid": 0,
        "extra_roots": extra_roots,
        "is_pty": False,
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
        # If an exact live native-pty or tmux terminal session named `session` exists,
        # NEVER fall back to stripping/adding KORE_BRIDGE_PREFIX to match a different
        # structured session (prevents structured "dev" from shadowing terminal "kore-dev").
        if _has_live_terminal_session(session):
            return None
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
    is_pty = bool(bind.get("is_pty")) or pty_has(session)
    probe = (
        probe_pty_screen(
            session,
            fg_cmd=str(bind.get("fg_process") or ""),
            hook_state=bind["state"],
            provider=str(bind.get("provider") or ""),
        )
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
            "bound_session_id": bind.get("bound_session_id", bind["provider_session_id"]),
            "binding_confidence": bind.get("binding_confidence", "none"),
            "binding_source": bind["source"],
            "binding_verified": bind["verified"],
            "pane_id": bind["pane_id"],
            "session_title": bind["session_title"],
            "first_prompt": bind.get("first_prompt", ""),
            "generated_title": bind.get("generated_title", ""),
            "title_source": bind.get("title_source", "cwd"),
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
            extra_roots=bind.get("extra_roots"),
        )
    except (ValueError, OSError) as exc:
        return {"ok": False, "error": f"transcript read failed: {exc}"}

    res["runtime"] = "native-pty" if is_pty else "tmux"
    res["session_id"] = session
    res["provider_session_id"] = bind["provider_session_id"]
    res["bound_session_id"] = bind.get("bound_session_id", bind["provider_session_id"])
    res["binding_confidence"] = bind.get("binding_confidence", "none")
    res["binding_source"] = bind["source"]
    res["binding_verified"] = bind["verified"]
    res["pane_id"] = bind["pane_id"]
    res["session_title"] = bind["session_title"]
    res["first_prompt"] = bind.get("first_prompt", "")
    res["generated_title"] = bind.get("generated_title", "")
    res["title_source"] = bind.get("title_source", "cwd")
    if before_int is None:
        res["subagents"] = list_session_subagents(
            bind["provider"],
            tpath,
            extra_roots=bind.get("extra_roots"),
        )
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
    is_pty = bool(bind.get("is_pty")) or pty_has(session)
    probe = (
        probe_pty_screen(
            session,
            fg_cmd=str(bind.get("fg_process") or ""),
            hook_state=bind["state"],
            provider=str(bind.get("provider") or ""),
        )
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
            "bound_session_id": bind.get("bound_session_id", bind["provider_session_id"]),
            "binding_confidence": bind.get("binding_confidence", "none"),
            "binding_source": bind["source"],
            "binding_verified": bind["verified"],
            "pane_id": bind["pane_id"],
            "session_title": bind["session_title"],
            "first_prompt": bind.get("first_prompt", ""),
            "generated_title": bind.get("generated_title", ""),
            "title_source": bind.get("title_source", "cwd"),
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
            extra_roots=bind.get("extra_roots"),
        )
    except (ValueError, OSError) as exc:
        return {"ok": False, "error": f"transcript delta failed: {exc}"}

    res["runtime"] = "native-pty" if is_pty else "tmux"
    res["provider_session_id"] = bind["provider_session_id"]
    res["bound_session_id"] = bind.get("bound_session_id", bind["provider_session_id"])
    res["binding_confidence"] = bind.get("binding_confidence", "none")
    res["binding_source"] = bind["source"]
    res["binding_verified"] = bind["verified"]
    res["pane_id"] = bind["pane_id"]
    res["session_title"] = bind["session_title"]
    res["first_prompt"] = bind.get("first_prompt", "")
    res["generated_title"] = bind.get("generated_title", "")
    res["title_source"] = bind.get("title_source", "cwd")
    if res.get("events") or res.get("compacted"):
        res["subagents"] = list_session_subagents(
            bind["provider"],
            tpath,
            extra_roots=bind.get("extra_roots"),
        )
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
    extra_roots: list[str] | None = None
    if srec is not None:
        eff_provider = str(srec.get("provider") or "agy")
        main_tpath = ""
        sid = str(srec.get("provider_session_id") or "").strip()
        scwd = str(srec.get("cwd") or "").strip()
        extra_roots = normalize_provider_extra_roots(eff_provider)
        if eff_provider == "claude" and sid and scwd:
            from kore.chat.binding import find_claude_transcript_for_session_id  # noqa: PLC0415
            main_tpath = find_claude_transcript_for_session_id(sid, scwd, extra_roots=extra_roots)
        sub_path = resolve_subagent_transcript(
            eff_provider, main_tpath, agent_id, extra_roots=extra_roots
        )
    else:
        bind = _resolve_transcript_binding(session, pane=pane, provider=provider, cwd=cwd)
        eff_provider = bind["provider"]
        main_tpath = bind["transcript_path"]
        extra_roots = bind.get("extra_roots")
        sub_path = resolve_subagent_transcript(
            eff_provider, main_tpath, agent_id, extra_roots=extra_roots
        )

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
            extra_roots=extra_roots,
            allow_sidechain=True,
        )
    except (ValueError, OSError) as exc:
        return {"ok": False, "error": f"subagent transcript read failed: {exc}"}

    res["agent_id"] = agent_id
    res["session_id"] = session
    return res


def chat_capabilities(_params: dict[str, Any] | None = None) -> dict[str, Any]:
    global _CAP_IN_FLIGHT
    now = time.time()
    wait_ev: threading.Event | None = None
    with _CAP_LOCK:
        if _CAP_CACHE["data"] is not None and now - _CAP_CACHE["at"] < _CAP_TTL_S:
            return dict(_CAP_CACHE["data"])
        if _CAP_IN_FLIGHT is not None:
            wait_ev = _CAP_IN_FLIGHT
        else:
            _CAP_IN_FLIGHT = threading.Event()
    if wait_ev is not None:
        wait_ev.wait(timeout=8.0)
        with _CAP_LOCK:
            if _CAP_CACHE["data"] is not None:
                return dict(_CAP_CACHE["data"])
    try:
        agy_info = probe_agy_acp(timeout=6.0)
        data = {
            "ok": True,
            "agy_acp": agy_info,
            "claude_stream": {"available": bool(shutil.which("claude"))},
            "codex_cli": {"available": bool(shutil.which("codex"))},
            "native_pty": {"available": True},
        }
        with _CAP_LOCK:
            _CAP_CACHE["at"] = time.time()
            _CAP_CACHE["data"] = data
        return dict(data)
    finally:
        with _CAP_LOCK:
            ev = _CAP_IN_FLIGHT
            _CAP_IN_FLIGHT = None
        if ev is not None:
            ev.set()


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
    profile_id = str(params.get("profile_id") or "").strip()
    additional_dirs = params.get("additional_dirs") if isinstance(params.get("additional_dirs"), list) else None
    if not name:
        return {"ok": False, "error": "name required"}
    try:
        mgr = get_structured_manager()
        create_kwargs: dict[str, Any] = {
            "role": role,
            "resume_id": resume_id,
            "fork_from": fork_from,
            "fork": fork,
            "permission_mode": permission_mode,
            "runtime_mode": runtime_mode,
            "interaction_mode": interaction_mode,
            "additional_dirs": additional_dirs,
            "model": model,
            "effort": effort,
            "service_tier": service_tier,
            "sandbox": sandbox,
            "binary": binary,
            "extra_args": extra_args,
            "env": env,
            "profile_id": profile_id,
        }
        try:
            rec = mgr.create_session(name, provider, cwd, **create_kwargs)
        except TypeError:
            create_kwargs.pop("profile_id", None)
            rec = mgr.create_session(name, provider, cwd, **create_kwargs)
        if profile_id and isinstance(rec, dict) and not rec.get("profile_id"):
            rec["profile_id"] = profile_id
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
    if request_id in ("tmux-screen", "tmux-draft", "pty-screen", "pty-draft") or _find_structured(session) is None:
        if pty_has(session):
            return send_pty_screen_action(session, option_id or decision)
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
    srec = _find_structured(session)
    if srec is not None:
        try:
            return get_structured_manager().list_models(str(srec["name"]), refresh=refresh)
        except SessionNotFoundError:
            pass
        except (ValueError, RuntimeError) as exc:
            return {"ok": False, "error": str(exc)}

    pane = str(params.get("pane") or "").strip()
    provider = str(params.get("provider") or "").strip()
    cwd = str(params.get("cwd") or "").strip()
    bind = _resolve_transcript_binding(session, pane=pane, provider=provider, cwd=cwd)
    is_pty = bool(bind.get("is_pty")) or pty_has(session)
    eff_provider = str(bind.get("provider") or provider or "").strip().lower()
    cap = get_default_registry().capabilities_for(eff_provider) if eff_provider else None
    canon_prov = cap.id if cap is not None else eff_provider
    models = (
        [{"id": mid, "label": mid, "provider": canon_prov} for mid in cap.default_models if mid]
        if cap is not None
        else []
    )
    return {
        "ok": True,
        "name": session,
        "provider": canon_prov,
        "runtime": "native-pty" if is_pty else "tmux",
        "current_model": "",
        "models": models,
    }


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
    explicit_sid = str(params.get("provider_session_id") or "").strip()
    if not explicit_sid and bind.get("provider_session_id") and not bind.get("verified"):
        return {
            "ok": False,
            "error": "source session binding is not verified; refusing to resume unverified transcript",
        }
    eff_sid = explicit_sid or str(bind["provider_session_id"] or "").strip()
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
        # During a PtyDaemon reload (socket briefly unlinked while the owner flips over),
        # report a transient error instead of an empty `ok=True` roster, so upper layers
        # (BackendRouter.RuntimeRouteCache, roster) never cache "no sessions" across reload.
        if _pty_daemon_reloading() or _pty_daemon_alive_on_host():
            return {"ok": False, "sessions": [], "error": "daemon_reloading"}
        return {"ok": True, "sessions": []}
    try:
        client = _pty_client(auto_start=False)
        rows = client.list_sessions()
        return {"ok": True, "sessions": rows}
    except Exception as exc:  # noqa: BLE001
        if _pty_daemon_reloading():
            return {"ok": False, "sessions": [], "error": "daemon_reloading"}
        return {"ok": False, "sessions": [], "error": f"{type(exc).__name__}: {exc}"}


def pty_has(session: str) -> bool:
    if not _pty_sock_exists():
        return False
    try:
        client = _pty_client(auto_start=False)
        info = client.info(session)
        return bool(info)
    except Exception:  # noqa: BLE001
        return False


_DORMANT_PASSTHROUGH_FIELDS = (
    "status",
    "dormant",
    "bound_session_id",
    "bound_transcript_path",
    "binding_confidence",
    "detected_provider",
    "provider",
    "first_prompt",
    "generated_title",
    "title_source",
    "fg_process",
    "fg_pid",
    "cwd",
    "live_cwd",
    "resolved_cwd",
    "role",
    "provider_session_id",
    "has_transcript",
    "chat_capable",
    "entity_id",
    "block_id",
    "block_type",
    "title",
    "resume_binary",
)


def pty_wake(params: dict[str, Any]) -> dict[str, Any]:
    """Wake a dormant native-pty session (persisted VtStore checkpoint -> resumed PTY)."""
    session = str(params.get("session") or params.get("name") or "").strip()
    if not session:
        return {"ok": False, "error": "session required"}
    if not _pty_sock_exists():
        if _pty_daemon_reloading() or _pty_daemon_alive_on_host():
            return {"ok": False, "error": "daemon_reloading", "session": session}
        return {"ok": False, "error": f"session {session!r} not found", "session": session}
    payload: dict[str, Any] = {"session": session, "name": session}
    raw_cmd = params.get("command")
    norm_cmd: str | list[str] | None = None
    if raw_cmd is not None:
        if isinstance(raw_cmd, str):
            if "\x00" in raw_cmd:
                return {"ok": False, "error": "command contains NUL", "session": session}
            norm_cmd = raw_cmd
        elif isinstance(raw_cmd, (list, tuple)):
            items = [str(x) for x in raw_cmd if x is not None and str(x)]
            if any("\x00" in x for x in items):
                return {"ok": False, "error": "command contains NUL", "session": session}
            norm_cmd = items
        else:
            return {"ok": False, "error": "command must be a string or list of strings", "session": session}
        payload["command"] = norm_cmd
    wake_keys = (
        "cwd",
        "provider",
        "resume_id",
        "auto_wake",
        "cols",
        "rows",
        "server_url",
        "wb_token",
        "node_label",
        "ssh_auth_sock",
        "hosts_hint",
        "bin_dir",
    )
    for k in wake_keys:
        if params.get(k) is not None:
            payload[k] = params[k]
    try:
        client = _pty_client(auto_start=False)
        wake_fn = getattr(client, "wake", None)
        if callable(wake_fn):
            kw: dict[str, Any] = {}
            if norm_cmd is not None:
                kw["command"] = norm_cmd
            for k in wake_keys:
                if params.get(k) is not None:
                    kw[k] = params[k]
            try:
                res = wake_fn(session, **kw)
            except TypeError:
                res = wake_fn(session)
            return res if isinstance(res, dict) else {"ok": True, "session": session, "result": res}
        return _pty_daemon_rpc("wake", payload)
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}", "session": session}


def pty_reload(params: dict[str, Any] | None = None) -> dict[str, Any]:
    """Reload the local PtyDaemon with zero dropped shims/sessions."""
    p = params or {}
    timeout = max(1.0, float(p.get("timeout") or 10.0))
    try:
        client = _pty_client(auto_start=False)
        reload_fn = getattr(client, "reload", None)
        if callable(reload_fn):
            try:
                res = reload_fn(timeout=timeout)
            except TypeError:
                res = reload_fn()
            return res if isinstance(res, dict) else {"ok": True, "reloading": True}
        return _pty_daemon_rpc("reload", {"timeout": timeout}, timeout=timeout)
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}


_BINDING_FIELDS = (
    "detected_provider",
    "provider",
    "bound_session_id",
    "provider_session_id",
    "bound_transcript_path",
    "binding_confidence",
    "binding_source",
    "binding_verified",
    "first_prompt",
    "generated_title",
    "title_source",
    "fg_process",
    "resume_binary",
    "resume_argv",
    "cwd",
    "live_cwd",
    "title",
)


def pty_update_binding(params: dict[str, Any]) -> dict[str, Any]:
    """Persist SessionBinder results onto the local PtyDaemon session/VtStore checkpoint."""
    session = str(params.get("session") or params.get("name") or "").strip()
    if not session:
        return {"ok": False, "error": "session required"}
    if not _pty_sock_exists():
        if _pty_daemon_reloading() or _pty_daemon_alive_on_host():
            return {"ok": False, "error": "daemon_reloading", "session": session}
        return {"ok": False, "error": "native-pty daemon not running", "session": session}
    payload: dict[str, Any] = {"session": session, "name": session}
    for k in _BINDING_FIELDS:
        val = params.get(k)
        if val is None:
            continue
        # Empty strings never overwrite persisted valid bindings (partial binder refreshes).
        if isinstance(val, str) and val == "":
            continue
        payload[k] = val
    try:
        client = _pty_client(auto_start=False)
        upd_fn = getattr(client, "update_binding", None)
        if callable(upd_fn):
            kw = {k: v for k, v in payload.items() if k not in ("session", "name")}
            try:
                res = upd_fn(session, **kw)
            except TypeError:
                res = upd_fn(session, kw)
            return res if isinstance(res, dict) else {"ok": True, "session": session}
        return _pty_daemon_rpc("update_binding", payload)
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}", "session": session}


def pty_info(params: dict[str, Any]) -> dict[str, Any]:
    """Query live introspection metadata for a single native-pty session."""
    session = str(params.get("session") or params.get("name") or "").strip()
    if not session:
        return {"ok": False, "error": "session required"}
    if not _pty_sock_exists():
        return {"ok": False, "error": f"session {session!r} not found"}
    try:
        client = _pty_client(auto_start=False)
        info = client.info(session)
        if not isinstance(info, dict) or not info:
            return {"ok": False, "error": f"session {session!r} not found"}
        return {"ok": True, "session": info}
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}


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
    model = str(params.get("model") or "").strip()
    effort = str(params.get("effort") or "").strip()
    permission_mode = str(params.get("permission_mode") or "").strip()
    runtime_mode = str(params.get("runtime_mode") or "").strip()
    interaction_mode = str(params.get("interaction_mode") or "").strip()
    service_tier = str(params.get("service_tier") or "").strip()
    sandbox = str(params.get("sandbox") or "").strip()
    profile_id = str(params.get("profile_id") or "").strip()
    raw_env = params.get("env") if isinstance(params.get("env"), dict) else {}
    env_dict: dict[str, str] = {str(k): str(v) for k, v in raw_env.items() if str(k)}
    node_ip = normalize_node_ip(
        str(params.get("node_ip") or os.environ.get("KORE_NODE_IP") or detect_local_node_ip()).strip()
    )
    if node_ip and "KORE_NODE_IP" not in env_dict:
        env_dict["KORE_NODE_IP"] = node_ip
    server_url = str(params.get("server_url") or "").strip()
    if server_url:
        env_dict.setdefault("KORE_SERVER_URL", server_url)
        env_dict.setdefault("KORE_SERVER", server_url)
    wb_token = str(params.get("wb_token") or "").strip()
    if wb_token:
        env_dict.setdefault("KORE_WB_TOKEN", wb_token)
    node_label = str(params.get("node_label") or "").strip()
    if node_label:
        env_dict.setdefault("KORE_NODE_LABEL", node_label)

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
        eff_perm = runtime_mode or permission_mode or (
            "plan" if interaction_mode.lower() == "plan" else ""
        )
        merged_extra: list[str] = [str(a) for a in (extra_args or []) if str(a)]
        if effort and not effort.startswith("-") and not any(c.isspace() or c == "\x00" for c in effort):
            if provider in ("claude", "agy", "antigravity") and not any(
                t == "--effort" or t.startswith("--effort=") for t in merged_extra
            ):
                merged_extra.extend(["--effort", effort])
        if sandbox and not sandbox.startswith("-") and not any(c.isspace() or c == "\x00" for c in sandbox):
            sb_low = sandbox.lower().replace("_", "-")
            if provider == "codex" and not any(
                t in ("-s", "--sandbox", "--dangerously-bypass-approvals-and-sandbox")
                or t.startswith("--sandbox=")
                for t in merged_extra
            ):
                if sb_low in ("read-only", "workspace-write", "danger-full-access"):
                    merged_extra.extend(["--sandbox", sb_low])
            elif provider in ("agy", "antigravity") and "--sandbox" not in merged_extra:
                if sb_low in ("1", "true", "yes", "on", "read-only", "workspace-write"):
                    merged_extra.append("--sandbox")
        cmd = build_provider_command(
            provider,
            resume_id=resume_id,
            extra_args=merged_extra or None,
            binary=binary,
            model=model,
            permission_mode=eff_perm,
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
        for k, v in (
            ("profile_id", profile_id),
            ("model", model),
            ("effort", effort),
            ("permission_mode", permission_mode),
            ("runtime_mode", runtime_mode),
            ("interaction_mode", interaction_mode),
            ("service_tier", service_tier),
            ("sandbox", sandbox),
        ):
            if v:
                meta_dict[k] = v
        return {"ok": True, "session": meta_dict}
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": str(exc)}


def pty_write(params: dict[str, Any]) -> dict[str, Any]:
    session = str(params.get("session") or "").strip()
    data_b64 = str(params.get("data_b64") or "")
    submit = bool(params.get("submit", False))
    bracketed_paste = bool(params.get("bracketed_paste", False))
    raw_delay = params.get("submit_delay_ms")
    submit_delay_ms = int(raw_delay) if raw_delay is not None else None
    if not session:
        return {"ok": False, "error": "session required"}
    if not _pty_sock_exists():
        return {"ok": False, "error": f"session {session!r} not found"}
    try:
        try:
            raw = base64.b64decode(data_b64.encode("ascii"), validate=True)
        except (binascii.Error, UnicodeEncodeError, ValueError) as exc:
            return {"ok": False, "error": f"invalid base64 payload: {exc}"}
        client = _pty_client(auto_start=False)
        if submit or bracketed_paste or submit_delay_ms is not None:
            if hasattr(client, "write_atomic"):
                if submit_delay_ms is not None:
                    try:
                        written = client.write_atomic(
                            session,
                            raw,
                            submit=submit,
                            bracketed_paste=bracketed_paste,
                            submit_delay_ms=submit_delay_ms,
                        )
                    except TypeError:
                        written = client.write_atomic(
                            session,
                            raw,
                            submit=submit,
                            bracketed_paste=bracketed_paste,
                        )
                else:
                    written = client.write_atomic(
                        session,
                        raw,
                        submit=submit,
                        bracketed_paste=bracketed_paste,
                    )
                return {"ok": True, "sent_bytes": int(written)}
        written = client.write(session, raw)
        return {"ok": True, "sent_bytes": int(written) if isinstance(written, int) else len(raw)}
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": str(exc)}


def pty_resize(params: dict[str, Any]) -> dict[str, Any]:
    session = str(params.get("session") or "").strip()
    raw_cols = int(params.get("cols") or 0)
    raw_rows = int(params.get("rows") or 0)
    cols = max(20, min(400, raw_cols or 120))
    rows = max(5, min(200, raw_rows or 36))
    pixel_w = max(0, int(params.get("pixel_w") or 0))
    pixel_h = max(0, int(params.get("pixel_h") or 0))
    owner = str(params.get("owner") or "")
    force = bool(params.get("force", True))
    auto = bool(params.get("auto", False))
    if not _pty_sock_exists():
        return {"ok": False, "error": f"session {session!r} not found"}
    try:
        client = _pty_client(auto_start=False)
        if auto and owner and (raw_cols <= 0 or raw_rows <= 0):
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
        return {"ok": False, "error": "session required", "killed": False}
    if not _pty_sock_exists():
        return {"ok": False, "session": session, "killed": False, "error": f"session {session!r} not found"}
    try:
        client = _pty_client(auto_start=False)
        killed = bool(client.kill(session))
        res: dict[str, Any] = {"ok": killed, "session": session, "killed": killed}
        if not killed:
            res["error"] = f"session {session!r} not found"
        return res
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "session": session, "killed": False, "error": str(exc)}


def pty_kill_many(params: dict[str, Any]) -> dict[str, Any]:
    raw_sessions = params.get("sessions") or params.get("names") or []
    if not isinstance(raw_sessions, (list, tuple)):
        return {"ok": False, "error": "sessions list required", "results": {}}
    names = [str(s or "").strip() for s in raw_sessions if str(s or "").strip()]
    if not names:
        return {"ok": True, "results": {}}
    if not _pty_sock_exists():
        return {"ok": False, "error": "native-pty daemon not running", "results": {n: False for n in names}}
    remove = bool(params.get("remove", True))
    try:
        client = _pty_client(auto_start=False)
        results = client.kill_many(names, remove=remove)
        return {"ok": True, "results": results}
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": str(exc), "results": {n: False for n in names}}


def pty_read(params: dict[str, Any]) -> dict[str, Any]:
    session = str(params.get("session") or "").strip()
    if not session:
        return {"ok": False, "error": "session required"}
    if not _pty_sock_exists():
        return {"ok": False, "error": f"session {session!r} not found"}
    lines = max(1, min(5000, int(params.get("lines") or 120)))
    ansi = bool(params.get("ansi", False))
    screen = bool(params.get("screen", False))
    max_bytes = max(4096, min(2 * 1024 * 1024, int(params.get("max_bytes") or 262144)))
    try:
        client = _pty_client(auto_start=False)
        if screen:
            try:
                return client.read_tail(session, lines=lines, ansi=ansi, max_bytes=max_bytes, screen=True)
            except TypeError:
                pass
        return client.read_tail(session, lines=lines, ansi=ansi, max_bytes=max_bytes)
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": str(exc)}


def pty_promote(params: dict[str, Any]) -> dict[str, Any]:
    session = str(params.get("session") or "").strip()
    if not session:
        return {"ok": False, "error": "session required"}
    if not _pty_sock_exists():
        return {"ok": False, "error": f"session {session!r} not found"}
    try:
        client = _pty_client(auto_start=False)
        return client.promote(session)
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": str(exc)}


def _collect_local_tmux_snapshots(
    *,
    prefix: str | None = None,
    children_map: dict[int, list[int]] | None = None,
    proc_root: str = "/proc",
    btime: float = 0.0,
) -> list[TerminalProcessSnapshot]:
    """Snapshot live local tmux sessions in one tmux call.

    Pass ``prefix=""`` to enumerate ALL local tmux sessions (required for full-universe
    claim tracking so non-prefixed tmux sessions are never evicted); omit ``prefix`` (None)
    to default to ``KORE_BRIDGE_PREFIX``.
    """
    _ENUM_TLS.tmux_ok = True
    fmt = (
        "#{session_name}\t#{pane_id}\t#{pane_pid}\t"
        "#{pane_current_command}\t#{pane_current_path}\t#{pane_title}"
    )
    try:
        r = subprocess.run(
            ["tmux", "list-sessions", "-F", fmt],
            capture_output=True,
            text=True,
            timeout=4.0,
        )
    except Exception:  # noqa: BLE001
        _ENUM_TLS.tmux_ok = False
        return []
    if r.returncode != 0:
        err_low = (r.stderr or "").lower()
        # "no server running" / "no sessions" is a legitimate empty state, not a transient error.
        if not any(m in err_low for m in ("no server running", "no sessions", "failed to connect")):
            _ENUM_TLS.tmux_ok = False
        return []
    if not r.stdout:
        return []

    eff_prefix = os.environ.get("KORE_BRIDGE_PREFIX", "kore-") if prefix is None else prefix
    snaps: list[TerminalProcessSnapshot] = []
    for line in r.stdout.splitlines():
        if not line.strip():
            continue
        parts = line.split("\t")
        if len(parts) < 5:
            continue
        sname = parts[0].strip()
        if not sname or (eff_prefix and not sname.startswith(eff_prefix)):
            continue
        pane_id = parts[1].strip()
        pane_pid = int(parts[2].strip()) if parts[2].strip().isdigit() else 0
        cmd = parts[3].strip()
        live_cwd = parts[4].strip()
        title = "\t".join(parts[5:]) if len(parts) > 5 else ""
        desc_pids, desc_cmds = (
            collect_descendant_processes(pane_pid, proc_root=proc_root, children_map=children_map)
            if pane_pid > 0
            else ((), {})
        )
        ticks_map, epoch_map = _build_snapshot_timing(desc_pids, proc_root=proc_root, btime=btime)
        fg_pid = desc_pids[-1] if desc_pids else pane_pid
        fg_proc = normalize_fg_process(desc_cmds.get(fg_pid), cmd) if fg_pid in desc_cmds else normalize_fg_process([cmd], cmd)
        snaps.append(
            TerminalProcessSnapshot(
                session=sname,
                runtime="tmux",
                entity_id=f"tmux:{sname}",
                root_pid=pane_pid,
                fg_pid=fg_pid,
                fg_process=fg_proc,
                live_cwd=live_cwd,
                pane_id=pane_id,
                title=title,
                command=cmd,
                descendant_pids=desc_pids,
                descendant_commands=desc_cmds,
                descendant_start_ticks=ticks_map,
                descendant_start_epoch=epoch_map,
            )
        )
    return snaps


def _build_hooks_lookup(all_hooks: dict[str, dict[str, Any]], snapshots: list[TerminalProcessSnapshot]) -> dict[str, dict[str, Any]]:
    hooks_map: dict[str, dict[str, Any]] = {}
    for snap in snapshots:
        ekey = snap.entity_id or f"{snap.runtime}:{snap.session}"
        rec: dict[str, Any] | None = None
        if snap.pane_id:
            clean_p = _PANE_CLEAN_RE.sub("", snap.pane_id.lstrip("%"))
            if clean_p and isinstance(all_hooks.get(f"{snap.session}__p{clean_p}"), dict):
                rec = all_hooks[f"{snap.session}__p{clean_p}"]
        if rec is None:
            base = all_hooks.get(snap.session)
            if isinstance(base, dict):
                panes_map = base.get("panes")
                if snap.pane_id and isinstance(panes_map, dict) and isinstance(panes_map.get(snap.pane_id), dict):
                    rec = panes_map[snap.pane_id]
                else:
                    rec = base
        if rec is not None:
            hooks_map[ekey] = rec
            hooks_map[snap.session] = rec
    return hooks_map


def list_bound_terminals(params: dict[str, Any] | None = None) -> dict[str, Any]:
    """Run unified 2-pass `SessionBinder` across live `tmux` AND `native-pty` sessions on this node."""
    p = params or {}
    include_tmux = bool(p.get("include_tmux", True))
    include_pty = bool(p.get("include_pty", True))
    prefix = str(p.get("prefix") or "")
    target_session = str(p.get("target_session") or "").strip()
    target_pane = str(p.get("target_pane") or "").strip()
    target_provider = str(p.get("target_provider") or "").strip().lower()
    target_screen = str(p.get("screen_text") or "")
    raw_screens = p.get("screen_texts")
    screen_texts_map: dict[str, str] = (
        {str(k): str(v) for k, v in raw_screens.items() if k and isinstance(v, str) and v}
        if isinstance(raw_screens, dict)
        else {}
    )
    structured_rows = p.get("structured_rows") if isinstance(p.get("structured_rows"), list) else None
    raw_ext = p.get("external_claimed")
    ext_claimed: set[str] = set(_collect_structured_external_claimed(structured_rows))
    if isinstance(raw_ext, (list, tuple, set)):
        for item in raw_ext:
            if isinstance(item, str) and item.strip():
                ext_claimed.add(item.strip())

    children_map = scan_proc_children()
    btime = read_proc_boot_time()
    snaps: list[TerminalProcessSnapshot] = []
    tmux_idx_by_name: dict[str, int] = {}
    pty_names_seen: set[str] = set()

    tmux_enum_ok = True
    pty_enum_ok = True
    target_injected = False
    declared_providers: dict[str, str] = {}
    binder = get_node_session_binder()

    if include_tmux:
        # Enumerate ALL live local tmux sessions (prefix="") for claim tracking so non-prefixed
        # tmux sessions keep their claims and are counted as siblings; filter output by `prefix` below.
        _ENUM_TLS.tmux_ok = True
        for tsnap in _collect_local_tmux_snapshots(
            prefix="",
            children_map=children_map,
            btime=btime,
        ):
            tmux_idx_by_name[tsnap.session] = len(snaps)
            snaps.append(tsnap)
        tmux_enum_ok = bool(getattr(_ENUM_TLS, "tmux_ok", True))
    if include_pty:
        pty_res = pty_list()
        pty_enum_ok = bool(isinstance(pty_res, dict) and pty_res.get("ok", False))
        pty_rows = pty_res.get("sessions", []) if isinstance(pty_res, dict) else []
        for pr in pty_rows:
            if not isinstance(pr, dict):
                continue
            pname = str(pr.get("name") or "").strip()
            if not pname:
                continue
            decl_p = str(pr.get("detected_provider") or pr.get("provider") or "").strip().lower()
            ent_id = str(pr.get("entity_id") or "").strip()
            if decl_p and decl_p != "shell":
                if ent_id:
                    declared_providers[ent_id] = decl_p
                declared_providers[f"native-pty:{pname}"] = decl_p
                declared_providers[pname] = decl_p
                p_sid = str(pr.get("bound_session_id") or pr.get("provider_session_id") or "")
                p_tp = str(pr.get("bound_transcript_path") or pr.get("transcript_path") or "")
                if p_sid or p_tp:
                    binder.seed_last_known(
                        ent_id or f"native-pty:{pname}",
                        session=pname,
                        runtime="native-pty",
                        provider=decl_p,
                        bound_session_id=p_sid,
                        bound_transcript_path=p_tp,
                        binding_confidence=str(pr.get("binding_confidence") or "none"),
                        binding_source="preserved_post_exit" if p_tp else "declared_provider",
                        binding_verified=bool(p_tp),
                        first_prompt=str(pr.get("first_prompt") or ""),
                        generated_title=str(pr.get("generated_title") or ""),
                        title_source=str(pr.get("title_source") or "cwd"),
                    )
            psnap = inspect_pty_session(
                pname,
                pty_info=pr,
                children_map=children_map,
                btime=btime,
            )
            if psnap is not None:
                pty_names_seen.add(psnap.session)
                snaps.append(psnap)

    if target_session and target_provider and target_provider != "shell":
        declared_providers.setdefault(target_session, target_provider)

    # Ensure an explicitly targeted session (e.g. non-prefixed tmux session, specific split pane,
    # or unit-tested session) participates in the SAME full-universe batch pass!
    if target_session:
        if include_pty and target_session not in pty_names_seen and pty_has(target_session):
            psnap = inspect_pty_session(
                target_session,
                children_map=children_map,
                btime=btime,
            )
            if psnap is not None:
                pty_names_seen.add(psnap.session)
                snaps.append(psnap)
                target_injected = True
        if include_tmux and target_session not in pty_names_seen:
            existing_idx = tmux_idx_by_name.get(target_session)
            need_inspect = existing_idx is None or (
                bool(target_pane) and snaps[existing_idx].pane_id != target_pane
            )
            if need_inspect:
                pane_snap = inspect_pane_process(target_session, pane=target_pane)
                if pane_snap is not None:
                    ticks_map, epoch_map = _build_snapshot_timing(
                        pane_snap.descendant_pids, btime=btime
                    )
                    fg_pid = pane_snap.descendant_pids[-1] if pane_snap.descendant_pids else pane_snap.pane_pid
                    fg_proc = (
                        normalize_fg_process(pane_snap.descendant_commands.get(fg_pid), pane_snap.command)
                        if fg_pid in pane_snap.descendant_commands
                        else normalize_fg_process([pane_snap.command], pane_snap.command)
                    )
                    tsnap = TerminalProcessSnapshot(
                        session=target_session,
                        runtime="tmux",
                        entity_id=f"tmux:{target_session}",
                        root_pid=pane_snap.pane_pid,
                        fg_pid=fg_pid,
                        fg_process=fg_proc,
                        live_cwd=pane_snap.live_cwd,
                        pane_id=pane_snap.pane_id or target_pane,
                        title=pane_snap.title,
                        command=pane_snap.command,
                        descendant_pids=pane_snap.descendant_pids,
                        descendant_commands=pane_snap.descendant_commands,
                        descendant_start_ticks=ticks_map,
                        descendant_start_epoch=epoch_map,
                    )
                    if existing_idx is not None:
                        snaps[existing_idx] = tsnap
                    else:
                        tmux_idx_by_name[target_session] = len(snaps)
                        snaps.append(tsnap)
                        target_injected = True

    snap_by_entity: dict[str, TerminalProcessSnapshot] = {}
    for s in snaps:
        ekey = s.entity_id or f"{s.runtime}:{s.session}"
        snap_by_entity[ekey] = s
        if target_session and target_screen and s.session == target_session:
            screen_texts_map[ekey] = target_screen
            screen_texts_map[s.session] = target_screen

    all_hooks = _read_all_hook_bindings()
    hooks_map = _build_hooks_lookup(all_hooks, snaps)

    def _screen_fn(s: TerminalProcessSnapshot) -> str:
        ek = s.entity_id or f"{s.runtime}:{s.session}"
        cached = screen_texts_map.get(ek) or screen_texts_map.get(s.session)
        if cached:
            return cached
        if s.runtime == "native-pty":
            if _safe_int(s.root_pid or 0) <= 0:
                return ""
            rd = pty_read({"session": s.session, "lines": 60, "ansi": False})
            return str(rd.get("text") or "") if isinstance(rd, dict) and rd.get("ok") else ""
        return capture_pane_screen(s.session, s.pane_id, lines=60)

    is_full_universe = bool(
        include_tmux
        and include_pty
        and tmux_enum_ok
        and pty_enum_ok
        and not target_injected
    )
    resolved = binder.resolve_batch(
        snaps,
        hooks=hooks_map,
        external_claimed=ext_claimed,
        screen_texts=screen_texts_map or None,
        screen_fn=_screen_fn,
        full_universe=is_full_universe,
        declared_providers=declared_providers or None,
    )
    tmux_out: dict[str, dict[str, Any]] = {}
    pty_out: dict[str, dict[str, Any]] = {}
    for ekey, info in resolved.items():
        snap = snap_by_entity.get(ekey)
        extra_roots = normalize_provider_extra_roots(
            info.detected_provider,
            pids=snap.descendant_pids if snap is not None else (),
        )
        row = _bound_info_to_dict(info, extra_roots=extra_roots)
        if info.runtime == "tmux":
            if prefix and not info.session.startswith(prefix) and info.session != target_session:
                continue
            tmux_out[info.session] = row
        else:
            pty_out[info.session] = row
    return {"ok": True, "tmux": tmux_out, "native_pty": pty_out}


def list_all_extra_sessions(_params: dict[str, Any] | None = None) -> dict[str, Any]:
    """Return both structured and SessionBinder-enriched native-pty sessions on this node."""
    structured_rows = chat_sessions().get("sessions", [])
    enriched_structured: list[dict[str, Any]] = []
    for sr in structured_rows:
        if not isinstance(sr, dict):
            continue
        row = dict(sr)
        prov = str(row.get("provider") or "agy")
        sid = str(row.get("provider_session_id") or "")
        cwd = str(row.get("cwd") or "")
        fp = str(row.get("first_prompt") or "").strip()
        nt = str(row.get("title") or "").strip()
        gen_title, title_src = resolve_display_title(
            native_title=nt,
            first_prompt=fp,
            cwd=cwd,
            session_name=str(row.get("name") or ""),
        )
        row.setdefault("detected_provider", prov)
        row.setdefault("fg_process", prov)
        row.setdefault("fg_pid", None)
        row.setdefault("live_cwd", cwd)
        row.setdefault("bound_session_id", sid)
        row.setdefault("bound_transcript_path", "")
        row.setdefault("binding_confidence", "hook")
        row.setdefault("binding_source", "structured")
        row.setdefault("binding_verified", True)
        row.setdefault("first_prompt", fp)
        row.setdefault("generated_title", gen_title)
        row.setdefault("title_source", title_src)
        enriched_structured.append(row)

    pty_rows = pty_list().get("sessions", [])
    enriched_pty: list[dict[str, Any]] = []
    if pty_rows:
        # Run ONE full-universe binding pass (tmux + native-pty + structured external_claimed)
        # so sibling_count and ExclusiveClaimTable always reflect ALL live terminals on the node!
        bound_all = list_bound_terminals({
            "include_tmux": True,
            "include_pty": True,
            "structured_rows": structured_rows,
        })
        by_pty_name: dict[str, dict[str, Any]] = (
            bound_all.get("native_pty") if isinstance(bound_all, dict) and isinstance(bound_all.get("native_pty"), dict) else {}
        )

        for pr in pty_rows:
            if not isinstance(pr, dict):
                continue
            row = dict(pr)
            pname = str(row.get("name") or "").strip()
            is_dormant = (
                str(row.get("status") or "").strip().lower() == "dormant"
                or bool(row.get("dormant"))
            )
            if is_dormant:
                row["status"] = "dormant"
                row["dormant"] = True
                row["state"] = "dormant"
                row["alive"] = False
                for k in _DORMANT_PASSTHROUGH_FIELDS:
                    if k in pr and pr.get(k) is not None:
                        row[k] = pr[k]
            info = by_pty_name.get(pname)
            if isinstance(info, dict):
                if is_dormant:
                    # Daemon checkpoint metadata is authoritative for dormant sessions;
                    # only fill gaps from SessionBinder (no live screen/proc to probe).
                    for k in (
                        "live_cwd", "resolved_cwd", "fg_pid", "fg_process",
                        "detected_provider", "provider", "bound_session_id",
                        "provider_session_id", "bound_transcript_path",
                        "binding_confidence", "binding_source", "binding_verified",
                        "first_prompt", "generated_title", "title_source",
                        "has_transcript", "chat_capable",
                    ):
                        v = info.get(k)
                        if v not in (None, "") and not row.get(k):
                            row[k] = v
                    row["status"] = "dormant"
                    row["dormant"] = True
                    row["state"] = "dormant"
                    row["alive"] = False
                    row.setdefault("live_cwd", row.get("resolved_cwd") or row.get("cwd") or "")
                    row.setdefault("resolved_cwd", row["live_cwd"])
                else:
                    row["live_cwd"] = str(info.get("live_cwd") or row.get("resolved_cwd") or row.get("cwd") or "")
                    row["resolved_cwd"] = row["live_cwd"]
                    row["fg_pid"] = info.get("fg_pid") or None
                    row["fg_process"] = str(info.get("fg_process") or "")
                    det_prov = str(info.get("detected_provider") or "shell")
                    row["detected_provider"] = det_prov
                    row["provider"] = det_prov
                    bsid = str(info.get("bound_session_id") or "")
                    row["bound_session_id"] = bsid
                    row["provider_session_id"] = bsid
                    row["bound_transcript_path"] = str(info.get("bound_transcript_path") or "")
                    row["binding_confidence"] = str(info.get("binding_confidence") or "none")
                    row["binding_source"] = str(info.get("binding_source") or "unbound")
                    row["binding_verified"] = bool(info.get("binding_verified", False))
                    row["first_prompt"] = str(info.get("first_prompt") or "")
                    row["generated_title"] = str(info.get("generated_title") or "")
                    row["title_source"] = str(info.get("title_source") or "cwd")
                    row["has_transcript"] = bool(info.get("has_transcript", False))
                    row["chat_capable"] = bool(info.get("chat_capable", False))
                    row["state"] = str(info.get("state") or "idle")
                    if info.get("state_since") is not None:
                        row["state_since"] = info["state_since"]
                    if info.get("state_detail"):
                        row["state_detail"] = info["state_detail"]
            else:
                last_known = get_node_session_binder().last_known_for(
                    str(row.get("entity_id") or ""),
                    session=pname,
                    runtime="native-pty",
                )
                prov = str(
                    row.get("detected_provider")
                    or (last_known.get("detected_provider") if last_known else "")
                    or row.get("provider")
                    or "shell"
                )
                lcwd = str(row.get("live_cwd") or row.get("resolved_cwd") or row.get("cwd") or "")
                bsid = str(
                    row.get("bound_session_id")
                    or row.get("provider_session_id")
                    or (last_known.get("bound_session_id") if last_known else "")
                    or ""
                )
                btp = str(
                    row.get("bound_transcript_path")
                    or row.get("transcript_path")
                    or (last_known.get("bound_transcript_path") if last_known else "")
                    or ""
                )
                if btp and not os.path.isfile(btp):
                    btp = ""
                fp = str(row.get("first_prompt") or (last_known.get("first_prompt") if last_known else "") or "")
                nt = str(row.get("generated_title") or (last_known.get("native_title") if last_known else "") or "")
                gen_title, title_src = resolve_display_title(
                    native_title=nt,
                    first_prompt=fp,
                    cwd=lcwd,
                    session_name=pname,
                )
                row.setdefault("live_cwd", lcwd)
                row.setdefault("resolved_cwd", lcwd)
                row.setdefault("fg_pid", None)
                row.setdefault("fg_process", str(row.get("fg_process") or prov))
                row["detected_provider"] = prov
                row["provider"] = prov
                row["bound_session_id"] = bsid
                row["provider_session_id"] = bsid
                row["bound_transcript_path"] = btp
                row["binding_confidence"] = str(
                    row.get("binding_confidence")
                    or (last_known.get("binding_confidence") if last_known else "")
                    or "none"
                )
                row["binding_source"] = str(
                    (last_known.get("binding_source") if last_known and (bsid or btp) else "")
                    or ("preserved_post_exit" if (bsid or btp) else ("proc_shell" if prov == "shell" else "declared_provider"))
                )
                row["binding_verified"] = bool(
                    (last_known.get("binding_verified") if last_known and (bsid or btp) else False)
                    or bool(btp)
                    or prov == "shell"
                )
                row["first_prompt"] = fp
                row["generated_title"] = gen_title
                row["title_source"] = title_src
                row["has_transcript"] = bool(btp)
                row["chat_capable"] = bool(btp) or prov in ("claude", "codex", "agy", "acp")
                if is_dormant:
                    row["status"] = "dormant"
                    row["dormant"] = True
                    row["state"] = "dormant"
                    row["alive"] = False
            enriched_pty.append(row)

    return {
        "ok": True,
        "structured": enriched_structured,
        "native_pty": enriched_pty,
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


def _pty_daemon_rpc(
    op: str, payload: dict[str, Any], *, timeout: float = 5.0
) -> dict[str, Any]:
    """Direct bridge to PtyDaemon ops (`own_block`, `close`, `undo_close`, `events_since`)."""
    if not _pty_sock_exists():
        if _pty_daemon_reloading() or _pty_daemon_alive_on_host():
            return {"ok": False, "error": "daemon_reloading"}
        return {"ok": False, "error": "native-pty daemon not running"}
    try:
        client = _pty_client(auto_start=False)
        rpc_fn = getattr(client, "_rpc", None)
        if callable(rpc_fn):
            req = {"op": op, **payload}
            try:
                res = rpc_fn(req, timeout=timeout)
            except TypeError:
                res = rpc_fn(req)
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
        client = _pty_client(auto_start=False)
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
        client = _pty_client(auto_start=False)
        return client.close_session(session, undoable_for_secs=secs)
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}


def pty_list_undoable(_params: dict[str, Any] | None = None) -> dict[str, Any]:
    """List native-pty sessions currently held in the undo-close grace window."""
    if not _pty_sock_exists():
        return {"ok": True, "entries": []}
    try:
        client = _pty_client(auto_start=False)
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
        client = _pty_client(auto_start=False)
        return client.undo_close(target)
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}


def pty_activity(params: dict[str, Any] | None = None) -> dict[str, Any]:
    """Query OSC 7501 activity records held by PtyDaemon."""
    if not _pty_sock_exists():
        return {"ok": True, "records": []}
    try:
        client = _pty_client(auto_start=False)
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
        client = _pty_client(auto_start=False)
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
    """Fetch a viewport-first snapshot (with mode_bits & optional scrollback) from PtyDaemon."""
    session = str(params.get("session") or "").strip()
    if not session:
        return {"ok": False, "error": "session required"}
    if not _pty_sock_exists():
        return {"ok": False, "error": "native-pty daemon not running"}
    compress = bool(params.get("compress", True))
    fmt = str(params.get("format") or params.get("fmt") or "wire")
    include_scrollback = bool(params.get("include_scrollback", True))
    max_sb = params.get("max_scrollback_bytes")
    try:
        client = _pty_client(auto_start=False)
        if not include_scrollback:
            if hasattr(client, "snapshot"):
                try:
                    return client.snapshot(session, compress=compress, fmt=fmt, include_scrollback=False)
                except TypeError:
                    pass
            return _pty_daemon_rpc("pty_snapshot", {
                "session": session,
                "compress": compress,
                "format": fmt,
                "include_scrollback": False,
                "max_scrollback_bytes": 0,
            })
        if hasattr(client, "snapshot"):
            if max_sb is not None:
                try:
                    return client.snapshot(session, compress=compress, fmt=fmt, max_scrollback_bytes=int(max_sb))
                except TypeError:
                    pass
            return client.snapshot(session, compress=compress, fmt=fmt)
        return _pty_daemon_rpc("pty_snapshot", {"session": session, "compress": compress, "format": fmt})
    except Exception as exc:  # noqa: BLE001
        return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}


def pty_recovery_snapshot(params: dict[str, Any]) -> dict[str, Any]:
    """Fetch a viewport-only Mode-2026 recovery snapshot from PtyDaemon."""
    session = str(params.get("session") or "").strip()
    if not session:
        return {"ok": False, "error": "session required"}
    if not _pty_sock_exists():
        return {"ok": False, "error": "native-pty daemon not running"}
    compress = bool(params.get("compress", True))
    fmt = str(params.get("format") or params.get("fmt") or "wire")
    try:
        client = _pty_client(auto_start=False)
        if hasattr(client, "recovery_snapshot"):
            return client.recovery_snapshot(session, compress=compress, fmt=fmt)
        return _pty_daemon_rpc("pty_recovery_snapshot", {
            "session": session,
            "compress": compress,
            "format": fmt,
        })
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
        client = _pty_client(auto_start=False)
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
        client = _pty_client(auto_start=False)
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
        client = _pty_client(auto_start=False)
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
        client = _pty_client(auto_start=False)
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
    "pty_info": pty_info,
    "pty_create": pty_create,
    "pty_write": pty_write,
    "pty_resize": pty_resize,
    "pty_read": pty_read,
    "pty_promote": pty_promote,
    "pty_kill": pty_kill,
    "pty_kill_many": pty_kill_many,
    "pty_wake": pty_wake,
    "pty_reload": pty_reload,
    "pty_update_binding": pty_update_binding,
    "pty_close": pty_close,
    "pty_own_block": pty_own_block,
    "pty_undo_close": pty_undo_close,
    "pty_list_undoable": pty_list_undoable,
    "pty_activity": pty_activity,
    "pty_activity_ack": pty_activity_ack,
    "pty_events_since": pty_events_since,
    "pty_snapshot": pty_snapshot,
    "pty_recovery_snapshot": pty_recovery_snapshot,
    "pty_format_slice": pty_format_slice,
    "pty_blob_read": pty_blob_read,
    "pty_client_disconnect": pty_client_disconnect,
    "pty_client_reconnect": pty_client_reconnect,
    "list_extra_sessions": list_all_extra_sessions,
    "list_bound_terminals": list_bound_terminals,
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
