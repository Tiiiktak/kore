"""Deterministic, process-grounded terminal-to-chat session binding (pure stdlib).

Single source of truth for resolving which live AI conversation belongs to a given
tmux session/pane without blind mtime collisions or stale hook leakage.

Three-tier resolution hierarchy:
  Tier 1 — Authoritative live process ground truth:
    * Claude Code: O(1) `~/.claude/sessions/<pid>.json` across live pane descendants,
      or explicit `--resume <id>` / `-r <id>` in a live Claude process's cmdline.
    * Antigravity (`agy`): open conversation DB / brain transcript under `/proc/<pid>/fd`
      or pane-consistent Antigravity brain transcript path (preferring `transcript_full.jsonl`).
    * Codex: open `~/.codex/sessions/.../rollout-*.jsonl` under `/proc/<pid>/fd`.
    * Plain shell (`bash`/`zsh`/`vim`, no AI descendant): immediately binds as `provider="shell"`
      with empty transcript — never leaks a stale hook from an exited agent.
  Tier 2 — Live-consistent hook metadata:
    * Accepted ONLY when `state != "ended"`, `pane_id` matches the live pane (when both exist),
      inferred hook provider matches the live process provider, and the transcript exists on disk.
  Tier 3 — Screen-verified fallback (zero blind collisions):
    * Claude only, strictly within `~/.claude/projects/<slug(live_cwd)>`, excluding `agent-*`
      and transcripts claimed by other live sessions.
    * 1 unclaimed candidate within 7 days -> binds as `source="single_cwd_candidate"`.
    * Multiple unclaimed candidates -> requires a unique match against non-chrome distinctive
      lines from the live pane screen (`source="screen_verified_cwd"`), otherwise stays `unbound`.
"""
from __future__ import annotations

import json
import os
import re
import shlex
import subprocess
import time
from collections import deque
from dataclasses import dataclass, field
from typing import Any, Sequence

from .transcript import (
    _claude_project_slugs,
    _is_safe_session_id,
    allowed_transcript_roots,
    resolve_provider_transcript,
    validate_transcript_path,
)
from kore.providers.base import (
    TerminalProcessSnapshot,
    is_agy_subagent_transcript as _base_is_agy_subagent_transcript,
    is_subagent_transcript_path as _base_is_subagent_transcript_path,
    read_pid_start_ticks,
)
from kore.providers.drivers import (
    AcpDriver,
    AgyDriver,
    ClaudeDriver,
    CodexDriver,
    get_default_registry,
    normalize_provider_extra_roots,
    query_agy_conversation_summary,
    read_claude_pid_session_record,
)

_PANE_ID_RE = re.compile(r"^%[0-9]{1,8}$")
_SHELL_CMD_RE = re.compile(r"^-?(bash|zsh|sh|fish|dash|csh|tcsh|ksh|ash)$", re.IGNORECASE)
_ANSI_RE = re.compile(r"\x1b\[[0-9;:?]*[A-Za-z]|\x1b\][^\x07]*\x07|\x1b[()][AB012]")
_AGY_PRESENCE_LOCK_RE = re.compile(
    r"antigravity-cli/presence/([A-Za-z0-9._-]+)\.lock$",
    re.IGNORECASE,
)
_AGY_BRAIN_RE = re.compile(
    r"(?:antigravity-cli/)?brain/([A-Za-z0-9._-]+)/",
    re.IGNORECASE,
)
_AGY_CONV_DB_RE = re.compile(
    r"antigravity-cli/conversations/([A-Za-z0-9._-]+)\.(?:db|sqlite|pb)(?:-(?:wal|shm))?$",
    re.IGNORECASE,
)
_CODEX_ROLLOUT_ID_RE = re.compile(
    r"rollout-\d{4}-\d{2}-\d{2}T\d{2}-\d{2}-\d{2}-([A-Za-z0-9._-]+)\.jsonl$",
    re.IGNORECASE,
)
_RULE_LINE_RE = re.compile(r"^[\s─━╭╰│╯╮┌┐└┘\-_=]{6,}$")
_SPINNER_LINE_RE = re.compile(
    r"^\s*[·✢✳✶✻✽*⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏]\s+[A-Z][^…]{1,48}…\s*(?:\(.*\))?\s*$"
)
_PAST_DURATION_RE = re.compile(r"^[A-Z][a-z-]+ed for \d+\s*[hms]\b|·\s*done\b")
_LEADING_GLYPH_RE = re.compile(r"^[\s│|●❯>⎿•\-*·✢✳✶✻✽]+")
_WS_RE = re.compile(r"\s+")

_CLAUDE_DISCOVER_MAX_AGE_S = 7 * 86400.0
_MAX_PROC_DESCENDANTS = 512
_SCREEN_TAIL_READ_BYTES = 128 * 1024
_SCREEN_MAX_CANDIDATES = 12

_PROVIDER_ALIASES: dict[str, str] = {
    "claude": "claude",
    "claude-code": "claude",
    "claude_code": "claude",
    "@anthropic-ai/claude-code": "claude",
    "agy": "agy",
    "antigravity": "agy",
    "antigravity-cli": "agy",
    "codex": "codex",
    "openai-codex": "codex",
    "@openai/codex": "codex",
    "ducx": "codex",
    "ducxmax": "codex",
    "ducx-max": "codex",
    "acp": "acp",
    "opencode": "acp",
    "kiro": "acp",
    "kiro-cli": "acp",
    "pi": "acp",
    "muse": "acp",
    "aider": "acp",
}

_CLAUDE_NOISE_TYPES = frozenset({
    "queue-operation",
    "attachment",
    "api-request",
    "api-request-shape",
    "api-request-blob",
    "last-prompt",
    "cost-state",
    "atis-latch",
    "progress",
    "file-history-snapshot",
    "mode",
    "permission-mode",
    "tools-used",
})

_SCREEN_CHROME_SUBSTRINGS = (
    "bypass permissions",
    "auto mode on",
    "accept edits on",
    "plan mode on",
    "manual mode on",
    "shift+tab",
    "esc to interrupt",
    "esc to cancel",
    "new task?",
    "/clear to save",
    "? for shortcuts",
    "← for agents",
    "api usage billing",
    "claude code v",
    "welcome back",
    "for getting started",
    "enter to select",
    "↑/↓ to navigate",
    "ctrl+o to expand",
    "⏵⏵",
)

_WRAPPER_BINS = frozenset({
    "env",
    "timeout",
    "stdbuf",
    "nohup",
    "nice",
    "ionice",
    "caffeinate",
    "exec",
    "time",
})

_RUNTIME_BINS = frozenset({
    "node",
    "nodejs",
    "npx",
    "bun",
    "deno",
    "python",
    "python3",
})


@dataclass(frozen=True)
class PaneProcessSnapshot:
    """Point-in-time snapshot of a live tmux pane and its descendant process tree."""

    session: str
    pane_id: str
    pane_pid: int
    command: str
    live_cwd: str
    title: str
    descendant_pids: tuple[int, ...] = ()
    descendant_commands: dict[int, list[str]] = field(default_factory=dict)


@dataclass(frozen=True)
class SessionBinding:
    """Deterministic binding between a terminal pane and an AI agent transcript."""

    provider: str
    provider_session_id: str
    transcript_path: str
    cwd: str
    pane_id: str
    source: str
    verified: bool
    session_title: str = ""


# ------------------------------------------------------------------ process inspection


def _parse_proc_ppid(pid_dir: str) -> int | None:
    """Read PPID for a single `/proc/<pid>` directory (fast `stat` with `status` fallback)."""
    stat_path = os.path.join(pid_dir, "stat")
    try:
        with open(stat_path, "r", encoding="utf-8", errors="replace") as fh:
            raw = fh.read(512)
        rparen = raw.rfind(")")
        if rparen != -1:
            fields = raw[rparen + 1:].split()
            if len(fields) >= 2 and fields[1].lstrip("-").isdigit():
                return int(fields[1])
    except OSError:
        pass

    status_path = os.path.join(pid_dir, "status")
    try:
        with open(status_path, "r", encoding="utf-8", errors="replace") as fh:
            for line in fh:
                if line.startswith("PPid:"):
                    val = line.split(":", 1)[1].strip()
                    if val.lstrip("-").isdigit():
                        return int(val)
                    break
    except OSError:
        pass
    return None


def scan_proc_children(proc_root: str = "/proc") -> dict[int, list[int]] | None:
    """Build a `{ppid: [child_pids...]}` map from `/proc` in one flat pass.

    Returns `None` if `proc_root` is unavailable (non-Linux platforms).
    """
    if not proc_root or not os.path.isdir(proc_root):
        return None
    children: dict[int, list[int]] = {}
    try:
        with os.scandir(proc_root) as it:
            for entry in it:
                name = entry.name
                if not name.isdigit():
                    continue
                pid = int(name)
                ppid = _parse_proc_ppid(entry.path)
                if ppid is not None:
                    children.setdefault(ppid, []).append(pid)
    except OSError:
        return None
    for kids in children.values():
        kids.sort()
    return children


def _read_proc_boot_time(proc_root: str = "/proc") -> float:
    """Read Linux system boot time (epoch seconds) from `<proc_root>/stat`."""
    if not proc_root:
        return 0.0
    try:
        with open(os.path.join(proc_root, "stat"), "r", encoding="utf-8", errors="replace") as fh:
            for line in fh:
                if line.startswith("btime "):
                    parts = line.split()
                    if len(parts) >= 2 and parts[1].isdigit():
                        return float(int(parts[1]))
                    break
    except OSError:
        pass
    return 0.0


def _read_proc_start_time(
    pid: int,
    *,
    proc_root: str = "/proc",
    btime: float | None = None,
) -> float:
    """Return process start timestamp (epoch seconds) from `<proc_root>/<pid>/stat`, or 0.0."""
    if not isinstance(pid, int) or pid <= 0 or not proc_root:
        return 0.0
    boot = _read_proc_boot_time(proc_root) if btime is None else btime
    if boot <= 0.0:
        return 0.0
    try:
        clk_tck = float(os.sysconf("SC_CLK_TCK"))
    except (AttributeError, ValueError, OSError):
        clk_tck = 100.0
    if clk_tck <= 0.0:
        clk_tck = 100.0
    try:
        with open(os.path.join(proc_root, str(pid), "stat"), "r", encoding="utf-8", errors="replace") as fh:
            raw = fh.read(1024)
        rparen = raw.rfind(")")
        if rparen == -1:
            return 0.0
        fields = raw[rparen + 1:].split()
        # Field 22 in /proc/<pid>/stat is index 19 after ')'.
        if len(fields) >= 20 and fields[19].isdigit():
            return boot + (float(int(fields[19])) / clk_tck)
    except OSError:
        pass
    return 0.0


def _extract_hook_timestamp(hook_meta: dict[str, Any]) -> float:
    """Extract epoch timestamp (seconds) from hook metadata, or 0.0 if absent."""
    if not isinstance(hook_meta, dict) or not hook_meta:
        return 0.0
    for key in ("ts", "updated_at", "since"):
        val = hook_meta.get(key)
        if isinstance(val, (int, float)) and val > 0:
            fv = float(val)
            return fv / 1000.0 if fv > 1e12 else fv
        if isinstance(val, str) and val.strip():
            try:
                fv = float(val.strip())
                if fv > 0:
                    return fv / 1000.0 if fv > 1e12 else fv
            except ValueError:
                continue
    return 0.0


def _live_agent_start_time(
    snapshot: PaneProcessSnapshot,
    live_agent: str,
    pid_sessions: dict[int, dict[str, Any]],
    *,
    proc_root: str = "/proc",
) -> float:
    """Earliest start epoch of live descendant process(es) matching *live_agent*.

    Using the earliest matching PID ensures child helpers/subagents spawned later
    never invalidate hooks written by the still-running parent agent, while restarting
    the agent in the same pane advances the start time past any stale prior hook.
    """
    if not live_agent or live_agent == "shell" or not proc_root:
        return 0.0
    btime = _read_proc_boot_time(proc_root)
    if btime <= 0.0:
        return 0.0
    starts: list[float] = []
    for pid in _ordered_snapshot_pids(snapshot):
        argv = snapshot.descendant_commands.get(pid)
        matched = (bool(argv) and _classify_argv(argv) == live_agent) or (
            live_agent == "claude" and pid in pid_sessions
        )
        if not matched:
            continue
        ts = _read_proc_start_time(pid, proc_root=proc_root, btime=btime)
        if ts > 0.0:
            starts.append(ts)
    return min(starts) if starts else 0.0


def read_proc_cmdline(pid: int, *, proc_root: str = "/proc") -> list[str]:
    """Read argv tokens from `<proc_root>/<pid>/cmdline`."""
    if pid <= 0 or not proc_root:
        return []
    path = os.path.join(proc_root, str(pid), "cmdline")
    try:
        with open(path, "rb") as fh:
            raw = fh.read(16384)
    except OSError:
        return []
    if not raw:
        return []
    parts = [p.decode("utf-8", errors="replace") for p in raw.split(b"\x00")]
    while parts and not parts[-1]:
        parts.pop()
    return [p for p in parts if p]


def _collect_descendants_via_ps(root_pid: int) -> tuple[tuple[int, ...], dict[int, list[str]]]:
    """Portable fallback using a single `ps -eo pid=,ppid=,args=` invocation."""
    try:
        r = subprocess.run(
            ["ps", "-eo", "pid=,ppid=,args="],
            capture_output=True,
            text=True,
            timeout=3.0,
        )
    except Exception:  # noqa: BLE001
        return (root_pid,), {}
    if r.returncode != 0 or not r.stdout:
        return (root_pid,), {}

    children: dict[int, list[int]] = {}
    raw_args: dict[int, str] = {}
    for line in r.stdout.splitlines():
        parts = line.strip().split(None, 2)
        if len(parts) < 2 or not parts[0].isdigit() or not parts[1].isdigit():
            continue
        pid = int(parts[0])
        ppid = int(parts[1])
        args_str = parts[2] if len(parts) > 2 else ""
        children.setdefault(ppid, []).append(pid)
        raw_args[pid] = args_str

    ordered: list[int] = []
    seen: set[int] = set()
    q: deque[int] = deque([root_pid])
    while q and len(ordered) < _MAX_PROC_DESCENDANTS:
        cur = q.popleft()
        if cur in seen:
            continue
        seen.add(cur)
        ordered.append(cur)
        for kid in sorted(children.get(cur, ())):
            if kid not in seen:
                q.append(kid)

    cmds: dict[int, list[str]] = {}
    for pid in ordered:
        args_str = raw_args.get(pid, "")
        if not args_str:
            continue
        try:
            argv = shlex.split(args_str)
        except ValueError:
            argv = args_str.split()
        if argv:
            cmds[pid] = argv
    return tuple(ordered), cmds


def collect_descendant_processes(
    root_pid: int,
    *,
    proc_root: str = "/proc",
    children_map: dict[int, list[int]] | None = None,
) -> tuple[tuple[int, ...], dict[int, list[str]]]:
    """Return `(descendant_pids, descendant_commands)` rooted at `root_pid` (inclusive, BFS order).

    Reads `/proc/<pid>/cmdline` ONLY for `root_pid` and its descendants.
    """
    if not isinstance(root_pid, int) or root_pid <= 0:
        return (), {}

    cmap = children_map if children_map is not None else scan_proc_children(proc_root)
    if cmap is None:
        return _collect_descendants_via_ps(root_pid)

    ordered: list[int] = []
    seen: set[int] = set()
    q: deque[int] = deque([root_pid])
    while q and len(ordered) < _MAX_PROC_DESCENDANTS:
        cur = q.popleft()
        if cur in seen:
            continue
        seen.add(cur)
        ordered.append(cur)
        for kid in cmap.get(cur, ()):
            if kid not in seen:
                q.append(kid)

    cmds: dict[int, list[str]] = {}
    for pid in ordered:
        argv = read_proc_cmdline(pid, proc_root=proc_root)
        if argv:
            cmds[pid] = argv
    return tuple(ordered), cmds


def build_pane_snapshot(
    session: str,
    pane_id: str,
    pane_pid: int,
    command: str,
    live_cwd: str,
    title: str,
    *,
    proc_root: str = "/proc",
    children_map: dict[int, list[int]] | None = None,
) -> PaneProcessSnapshot:
    """Build a `PaneProcessSnapshot` from already-fetched tmux pane fields."""
    desc_pids, desc_cmds = collect_descendant_processes(
        pane_pid,
        proc_root=proc_root,
        children_map=children_map,
    )
    return PaneProcessSnapshot(
        session=session,
        pane_id=pane_id,
        pane_pid=pane_pid,
        command=command,
        live_cwd=live_cwd,
        title=title,
        descendant_pids=desc_pids,
        descendant_commands=desc_cmds,
    )


def _tmux_target(session: str, pane: str = "") -> str:
    if pane and _PANE_ID_RE.match(pane.strip()):
        return pane.strip()
    return f"={session}:"


def inspect_tmux_pane(
    session: str,
    pane: str = "",
    *,
    proc_root: str = "/proc",
) -> PaneProcessSnapshot | None:
    """Inspect a live local tmux pane in one `tmux display-message` call plus descendant walk."""
    if not session and not pane:
        return None
    tgt = _tmux_target(session, pane)
    fmt = "#{pane_id}\t#{pane_pid}\t#{pane_current_command}\t#{pane_current_path}\t#{pane_title}"
    try:
        r = subprocess.run(
            ["tmux", "display-message", "-p", "-t", tgt, fmt],
            capture_output=True,
            text=True,
            timeout=3.0,
        )
    except Exception:  # noqa: BLE001
        return None
    if r.returncode != 0 or not r.stdout:
        return None
    parts = r.stdout.rstrip("\r\n").split("\t")
    if len(parts) < 4:
        return None
    pane_id = parts[0].strip()
    pane_pid = int(parts[1].strip()) if parts[1].strip().isdigit() else 0
    command = parts[2].strip()
    live_cwd = parts[3].strip()
    title = "\t".join(parts[4:]) if len(parts) > 4 else ""
    return build_pane_snapshot(
        session=session,
        pane_id=pane_id,
        pane_pid=pane_pid,
        command=command,
        live_cwd=live_cwd,
        title=title,
        proc_root=proc_root,
    )


def capture_pane_screen(session: str, pane: str = "", *, lines: int = 60) -> str:
    """Capture recent plain screen text from a live local tmux pane."""
    if not session and not pane:
        return ""
    tgt = _tmux_target(session, pane)
    try:
        r = subprocess.run(
            ["tmux", "capture-pane", "-p", "-t", tgt, "-S", f"-{max(10, int(lines))}"],
            capture_output=True,
            text=True,
            timeout=4.0,
        )
    except Exception:  # noqa: BLE001
        return ""
    if r.returncode != 0:
        return ""
    return _ANSI_RE.sub("", r.stdout or "")


# ------------------------------------------------------------------ provider detection


def _normalize_provider(name: str) -> str:
    reg = get_default_registry()
    resolved = reg.resolve_id(name)
    if resolved:
        return _PROVIDER_ALIASES.get(resolved, resolved)
    key = (name or "").strip().lower()
    return _PROVIDER_ALIASES.get(key, key)


def _classify_argv(argv: Sequence[str]) -> str:
    """Classify a single process argv as `'claude'`, `'agy'`, `'codex'`, `'acp'`, or `''`."""
    if not argv:
        return ""
    return get_default_registry().detect_from_argv(argv)


def is_subagent_transcript_path(path: str) -> bool:
    """Return True if *path* points to a Claude subagent transcript."""
    if not path or not isinstance(path, str):
        return False
    norm = path.replace("\\", "/")
    parts = [p for p in norm.split("/") if p]
    if any(p.lower() == "subagents" for p in parts[:-1]):
        return True
    base = parts[-1].lower() if parts else ""
    return base.startswith("agent-") and base.endswith(".jsonl")


def is_noninteractive_claude_argv(argv: Sequence[str]) -> bool:
    """Return True if *argv* launches a headless/subagent Claude subprocess."""
    if not argv:
        return False
    tokens = [str(t or "").strip() for t in argv]
    i = 0
    n = len(tokens)
    while i < n:
        tok = tokens[i]
        if tok == "--":
            break
        if tok in ("-p", "--print", "--agent-id") or tok.startswith("--agent-id="):
            return True
        if tok == "--output-format" and i + 1 < n:
            if tokens[i + 1].lower() == "stream-json":
                return True
        elif tok.startswith("--output-format="):
            if tok.split("=", 1)[1].strip().lower() == "stream-json":
                return True
        i += 1
    return False


def _tmux_field_matches_pane(rec_tmux: str, snap_pane_id: str) -> bool:
    """Return True if a Claude PID session's `tmux` field matches *snap_pane_id*."""
    if not rec_tmux or not snap_pane_id:
        return False
    rt = rec_tmux.strip()
    sp = snap_pane_id.strip()
    if not rt or not sp:
        return False
    return rt == sp or rt.endswith(f".{sp}")


def extract_claude_resume_id(argv: Sequence[str]) -> str:
    """Extract an explicit `--resume <id>`, `-r <id>`, or `--session-id <id>` from a Claude argv."""
    drv = get_default_registry().get("claude")
    if isinstance(drv, ClaudeDriver):
        return drv.extract_cmdline_session_id(argv)
    return ClaudeDriver().extract_cmdline_session_id(argv)


def extract_codex_resume_id(argv: Sequence[str]) -> str:
    """Extract an explicit `resume <id>`, `--session <id>`, or `-c thread_id=<id>` from a Codex/DUCX argv."""
    drv = get_default_registry().get("codex")
    if isinstance(drv, CodexDriver):
        return drv.extract_cmdline_session_id(argv)
    return CodexDriver().extract_cmdline_session_id(argv)


def extract_agy_resume_id(argv: Sequence[str]) -> str:
    """Extract an explicit `--resume <id>` / `--conversation <id>` from an AGY argv."""
    drv = get_default_registry().get("agy")
    if isinstance(drv, AgyDriver):
        return drv.extract_cmdline_session_id(argv)
    return AgyDriver().extract_cmdline_session_id(argv)


def _infer_hook_provider(hook_meta: dict[str, Any]) -> str:
    if not isinstance(hook_meta, dict) or not hook_meta:
        return ""
    tpath = str(hook_meta.get("transcript_path") or "").replace("\\", "/").lower()
    if "antigravity-cli/brain/" in tpath or "/.system_generated/logs/transcript" in tpath:
        return "agy"
    if "/.claude/projects/" in tpath:
        return "claude"
    if "/.codex/sessions/" in tpath or "/.ducx/sessions/" in tpath:
        return "codex"
    explicit = _normalize_provider(str(hook_meta.get("provider") or hook_meta.get("agent") or ""))
    if explicit in ("claude", "agy", "codex", "acp"):
        return explicit
    if hook_meta.get("hook_event_name") or hook_meta.get("claude_session_id"):
        return "claude"
    return ""


# ------------------------------------------------------------------ Tier 1 helpers


def read_claude_pid_session(
    pid: int,
    claude_home: str = "",
    *,
    proc_root: str = "/proc",
) -> dict[str, Any] | None:
    """O(1) direct read of `~/.claude/sessions/<pid>.json` with `procStart` PID-reuse validation."""
    return read_claude_pid_session_record(pid, claude_home=claude_home, proc_root=proc_root)


def _claude_extra_roots(
    extra_roots: list[str] | None = None,
    claude_home: str = "",
) -> list[str]:
    roots = list(extra_roots or [])
    if claude_home:
        roots.append(os.path.join(os.path.expanduser(claude_home), "projects"))
    return roots


def find_claude_transcript_for_session_id(
    session_id: str,
    cwd: str,
    extra_roots: list[str] | None = None,
    *,
    claude_home: str = "",
) -> str:
    """O(1) direct lookup of `~/.claude/projects/<slug(cwd)>/<session_id>.jsonl`."""
    if not _is_safe_session_id(session_id) or not cwd or not isinstance(cwd, str):
        return ""
    eff_extra = _claude_extra_roots(extra_roots, claude_home)
    slugs = _claude_project_slugs(cwd)
    if not slugs:
        return ""
    roots = allowed_transcript_roots(provider="claude", extra_roots=eff_extra)
    for root in roots:
        for slug in slugs:
            cand = os.path.join(root, slug, f"{session_id}.jsonl")
            if is_subagent_transcript_path(cand):
                continue
            if os.path.isfile(cand):
                try:
                    validated = validate_transcript_path(
                        cand,
                        provider="claude",
                        extra_roots=eff_extra,
                    )
                except ValueError:
                    continue
                if not is_subagent_transcript_path(validated):
                    return validated
    return ""


def extract_agy_conversation_id(path: str, extra_roots: list[str] | None = None) -> str:
    """Extract Antigravity `<conv_id>` from a presence lock, brain transcript, or conversation DB path."""
    if not path or not isinstance(path, str):
        return ""
    norm = path.replace("\\", "/")
    m = _AGY_PRESENCE_LOCK_RE.search(norm)
    if m and _is_safe_session_id(m.group(1)):
        return m.group(1)
    m = _AGY_BRAIN_RE.search(norm)
    if m and _is_safe_session_id(m.group(1)):
        return m.group(1)
    m = _AGY_CONV_DB_RE.search(norm)
    if m and _is_safe_session_id(m.group(1)):
        return m.group(1)
    if extra_roots:
        real_p = os.path.realpath(os.path.expanduser(path))
        for root in extra_roots:
            if not root:
                continue
            real_r = os.path.realpath(os.path.expanduser(root))
            try:
                rel = os.path.relpath(real_p, real_r)
            except ValueError:
                continue
            if rel.startswith(".."):
                continue
            parts = rel.replace("\\", "/").split("/")
            if len(parts) >= 2 and _is_safe_session_id(parts[0]):
                return parts[0]
            if len(parts) == 2 and parts[0] == "presence" and parts[1].endswith(".lock"):
                stem = parts[1][:-5]
                if _is_safe_session_id(stem):
                    return stem
    return ""


def _iter_proc_fd_targets(pids: Sequence[int], proc_root: str = "/proc") -> list[str]:
    targets: list[str] = []
    if not proc_root or not os.path.isdir(proc_root):
        return targets
    for pid in pids:
        if not isinstance(pid, int) or pid <= 0:
            continue
        fd_dir = os.path.join(proc_root, str(pid), "fd")
        try:
            with os.scandir(fd_dir) as it:
                for entry in it:
                    try:
                        targets.append(os.readlink(entry.path))
                    except OSError:
                        continue
        except OSError:
            continue
    return targets


def _is_agy_subagent_transcript(tpath: str) -> bool:
    """Return True if *tpath* is an Antigravity subagent transcript (never bind as main)."""
    if not tpath or not isinstance(tpath, str):
        return False
    try:
        with open(tpath, "r", encoding="utf-8", errors="replace") as fh:
            head = fh.read(8192)
    except OSError:
        return False
    if not head:
        return False
    head_low = head.lower()
    if (
        "you are running as a subagent" in head_low
        or '"is_subagent": true' in head_low
        or '"is_subagent":true' in head_low
        or "parent_conversation_id" in head_low
    ):
        return True
    # Live Antigravity subagent transcripts start at step 0 with a SYSTEM_MESSAGE
    # carrying `[Message] ... sender=<parent_conv_id>` rather than a USER_INPUT.
    first_line = head.split("\n", 1)[0].strip()
    if first_line:
        try:
            rec = json.loads(first_line)
        except ValueError:
            rec = None
        if isinstance(rec, dict) and str(rec.get("type") or "").upper() == "SYSTEM_MESSAGE":
            content = str(rec.get("content") or "")
            if "[Message]" in content and "sender=" in content:
                return True
    return False


def _score_agy_candidate(conv_id: str, tpath: str, live_cwd: str = "") -> tuple[int, int, int, float]:
    """Rank open Antigravity candidates: prefer root (non-subagent), matching workspace, non-empty, newest."""
    try:
        st = os.stat(tpath)
        size = st.st_size
        mtime = float(st.st_mtime)
    except OSError:
        return (0, 0, 0, 0.0)

    is_subagent = _is_agy_subagent_transcript(tpath)
    head = ""
    if live_cwd:
        try:
            with open(tpath, "r", encoding="utf-8", errors="replace") as fh:
                head = fh.read(8192)
        except OSError:
            head = ""
    cwd_match = bool(live_cwd and live_cwd in head)
    return (0 if is_subagent else 1, 1 if cwd_match else 0, 1 if size > 0 else 0, mtime)


def detect_live_agy_conversation(
    pids: Sequence[int],
    hook_transcript_path: str = "",
    extra_roots: list[str] | None = None,
    *,
    proc_root: str = "/proc",
    live_cwd: str = "",
) -> tuple[str, str]:
    """Resolve the active Antigravity `(conversation_id, transcript_path)` for live `agy` PIDs.

    Priority:
      1. Authoritative `/proc/<pid>/fd` `<agy_home>/presence/<MAIN_CONV_ID>.lock` open FD
         (held open throughout interactive `agy` lifetime even while idle or running subagents).
      2. Open `.gemini/antigravity-cli/conversations/<conv_id>.db` or `brain/<conv_id>/...` FDs
         (strictly excluding subagents via `conversation_summaries.db` and transcript markers).
      3. Validated non-subagent `hook_transcript_path` (preferring `transcript_full.jsonl`).
    Normalizes GPFS vs `$DSHOK_HOT_ROOT` `$HOME` paths automatically via `extra_roots`.
    """
    fd_targets = _iter_proc_fd_targets(pids, proc_root=proc_root)
    eff_extra = normalize_provider_extra_roots(
        "agy",
        extra_roots,
        pids=pids,
        proc_root=proc_root,
        fd_targets=fd_targets,
    )

    hook_cid = ""
    hook_resolved = ""
    if hook_transcript_path and isinstance(hook_transcript_path, str):
        ht_low = hook_transcript_path.replace("\\", "/").lower()
        cand_cid = extract_agy_conversation_id(hook_transcript_path, extra_roots=eff_extra)
        if ("antigravity-cli/brain/" in ht_low or (extra_roots and cand_cid)) and cand_cid:
            resolved = resolve_provider_transcript(
                "agy",
                transcript_path=hook_transcript_path,
                extra_roots=eff_extra,
            )
            if resolved and os.path.isfile(resolved) and not _is_agy_subagent_transcript(resolved):
                hook_resolved = resolved
                hook_cid = extract_agy_conversation_id(resolved, extra_roots=eff_extra) or cand_cid

    agy_drv = get_default_registry().get("agy")
    drv = agy_drv if isinstance(agy_drv, AgyDriver) else AgyDriver()
    fd_hit = drv.match_open_fd_session(
        pids,
        proc_root=proc_root,
        extra_roots=extra_roots,
        live_cwd=live_cwd,
    )
    if fd_hit is not None:
        if fd_hit.transcript_path and os.path.isfile(fd_hit.transcript_path):
            # If hook agrees with open FD (or presence lock), prefer resolved transcript.
            if hook_cid and hook_resolved and hook_cid == fd_hit.session_id:
                return hook_cid, hook_resolved
            return fd_hit.session_id, fd_hit.transcript_path
        if hook_cid and hook_resolved and hook_cid == fd_hit.session_id:
            return hook_cid, hook_resolved
        if fd_hit.session_id:
            return fd_hit.session_id, ""

    if hook_cid and hook_resolved:
        return hook_cid, hook_resolved

    return "", ""


def _extract_codex_session_id(tpath: str) -> str:
    try:
        with open(tpath, "r", encoding="utf-8", errors="replace") as fh:
            first_line = fh.readline(8192).strip()
        if first_line:
            rec = json.loads(first_line)
            if isinstance(rec, dict) and rec.get("type") == "session_meta":
                payload = rec.get("payload")
                if isinstance(payload, dict):
                    sid = str(payload.get("id") or "").strip()
                    if _is_safe_session_id(sid):
                        return sid
    except (OSError, ValueError):
        pass
    base = os.path.basename(tpath)
    m = _CODEX_ROLLOUT_ID_RE.match(base)
    if m and _is_safe_session_id(m.group(1)):
        return m.group(1)
    stem = base[:-6] if base.lower().endswith(".jsonl") else base
    return stem if _is_safe_session_id(stem) else ""


def _read_proc_env_roots(
    pids: Sequence[int],
    *,
    proc_root: str = "/proc",
) -> tuple[list[str], str]:
    """Read `CODEX_HOME`/`DUCX_HOME` and `CLAUDE_CONFIG_DIR` from live `/proc/<pid>/environ`."""
    codex_roots: list[str] = []
    seen: set[str] = set()
    claude_dir = ""
    if not proc_root or not os.path.isdir(proc_root):
        return codex_roots, claude_dir
    for pid in pids:
        if not isinstance(pid, int) or pid <= 0:
            continue
        env_path = os.path.join(proc_root, str(pid), "environ")
        try:
            with open(env_path, "rb") as fh:
                raw = fh.read(65536)
        except OSError:
            continue
        for entry in raw.split(b"\x00"):
            if b"=" not in entry:
                continue
            k_b, v_b = entry.split(b"=", 1)
            if k_b in (b"CODEX_HOME", b"DUCX_HOME"):
                val = v_b.decode("utf-8", errors="ignore").strip()
                if val and os.path.isabs(val) and "\x00" not in val:
                    sess_dir = os.path.join(val, "sessions")
                    if sess_dir not in seen and os.path.isdir(sess_dir):
                        seen.add(sess_dir)
                        codex_roots.append(sess_dir)
            elif k_b == b"CLAUDE_CONFIG_DIR" and not claude_dir:
                val = v_b.decode("utf-8", errors="ignore").strip()
                if val and os.path.isabs(val) and "\x00" not in val and os.path.isdir(val):
                    claude_dir = val
    return codex_roots, claude_dir


def detect_live_codex_transcript(
    pids: Sequence[int],
    extra_roots: list[str] | None = None,
    *,
    proc_root: str = "/proc",
) -> tuple[str, str]:
    """Inspect `/proc/<pid>/fd` for Codex/DUCX `thread-writer-locks/<uuid>.lock` & `rollout-*.jsonl`."""
    codex_drv = get_default_registry().get("codex")
    drv = codex_drv if isinstance(codex_drv, CodexDriver) else CodexDriver()
    hit = drv.match_open_fd_session(
        pids,
        proc_root=proc_root,
        extra_roots=extra_roots,
    )
    if hit is not None and (hit.transcript_path or hit.session_id):
        return hit.session_id, hit.transcript_path
    return "", ""


# ------------------------------------------------------------------ Tier 3 helpers


def collect_claimed_transcripts(
    agent_state_dir: str,
    *,
    exclude_session: str = "",
    live_sessions: set[str] | None = None,
) -> set[str]:
    """Collect realpaths of transcripts already claimed by other live sessions in `agent-state/`."""
    claimed: set[str] = set()
    if not agent_state_dir or not os.path.isdir(agent_state_dir):
        return claimed
    try:
        entries = list(os.scandir(agent_state_dir))
    except OSError:
        return claimed

    for entry in entries:
        if not entry.name.endswith(".json"):
            continue
        try:
            if not entry.is_file(follow_symlinks=True):
                continue
        except OSError:
            continue
        stem = entry.name[:-5]
        base_sess = stem.split("__p", 1)[0]
        if exclude_session and (stem == exclude_session or base_sess == exclude_session):
            continue
        if live_sessions is not None and base_sess not in live_sessions:
            continue
        try:
            with open(entry.path, "r", encoding="utf-8") as fh:
                rec = json.load(fh)
        except (OSError, ValueError):
            continue
        if not isinstance(rec, dict):
            continue
        if str(rec.get("state") or "").lower() == "ended":
            continue
        tp = rec.get("transcript_path")
        if isinstance(tp, str) and tp.strip():
            claimed.add(os.path.realpath(os.path.expanduser(tp.strip())))
        panes = rec.get("panes")
        if isinstance(panes, dict):
            for sub in panes.values():
                if isinstance(sub, dict) and str(sub.get("state") or "").lower() != "ended":
                    stp = sub.get("transcript_path")
                    if isinstance(stp, str) and stp.strip():
                        claimed.add(os.path.realpath(os.path.expanduser(stp.strip())))
    return claimed


def _list_unclaimed_claude_candidates(
    cwd: str,
    *,
    session_name: str = "",
    agent_state_dir: str = "",
    claimed_paths: set[str] | None = None,
    extra_roots: list[str] | None = None,
    claude_home: str = "",
    live_sessions: set[str] | None = None,
    max_age_s: float = _CLAUDE_DISCOVER_MAX_AGE_S,
) -> list[tuple[float, str, str]]:
    """List recent unclaimed Claude `.jsonl` files under `~/.claude/projects/<slug(cwd)>`."""
    if not cwd or not isinstance(cwd, str):
        return []
    slugs = _claude_project_slugs(cwd)
    if not slugs:
        return []

    claimed: set[str] = set()
    if claimed_paths:
        for p in claimed_paths:
            if isinstance(p, str) and p.strip():
                claimed.add(os.path.realpath(os.path.expanduser(p.strip())))
    if agent_state_dir:
        claimed.update(
            collect_claimed_transcripts(
                agent_state_dir,
                exclude_session=session_name,
                live_sessions=live_sessions,
            )
        )

    eff_extra = _claude_extra_roots(extra_roots, claude_home)
    roots = allowed_transcript_roots(provider="claude", extra_roots=eff_extra)
    now = time.time()
    seen_dirs: set[str] = set()
    seen_files: set[str] = set()
    candidates: list[tuple[float, str, str]] = []

    for root in roots:
        for slug in slugs:
            proj_dir = os.path.join(root, slug)
            if proj_dir in seen_dirs or not os.path.isdir(proj_dir):
                continue
            seen_dirs.add(proj_dir)
            try:
                with os.scandir(proj_dir) as it:
                    for entry in it:
                        name = entry.name
                        if not name.endswith(".jsonl") or name.startswith("agent-"):
                            continue
                        if is_subagent_transcript_path(entry.path):
                            continue
                        try:
                            if not entry.is_file(follow_symlinks=True):
                                continue
                            st = entry.stat(follow_symlinks=True)
                        except OSError:
                            continue
                        try:
                            validated = validate_transcript_path(
                                entry.path,
                                provider="claude",
                                extra_roots=eff_extra,
                            )
                        except ValueError:
                            continue
                        if is_subagent_transcript_path(validated):
                            continue
                        if validated in claimed or validated in seen_files:
                            continue
                        mtime = float(st.st_mtime)
                        if max_age_s > 0 and (now - mtime) > max_age_s:
                            continue
                        seen_files.add(validated)
                        candidates.append((mtime, validated, name[:-6]))
            except OSError:
                continue

    candidates.sort(key=lambda x: x[0], reverse=True)
    return candidates


def extract_screen_fingerprints(screen_text: str) -> list[str]:
    """Extract distinctive non-chrome conversation lines from captured tmux screen text."""
    if not screen_text or not isinstance(screen_text, str):
        return []
    plain = _ANSI_RE.sub("", screen_text)
    out: list[str] = []
    seen: set[str] = set()
    for raw_line in plain.splitlines():
        if not raw_line.strip():
            continue
        if _RULE_LINE_RE.match(raw_line) or _SPINNER_LINE_RE.match(raw_line):
            continue
        cleaned = _LEADING_GLYPH_RE.sub("", raw_line).strip()
        cleaned = _WS_RE.sub(" ", cleaned)
        if not cleaned:
            continue
        low = cleaned.lower()
        if any(m in low for m in _SCREEN_CHROME_SUBSTRINGS):
            continue
        if _PAST_DURATION_RE.search(cleaned):
            continue
        has_cjk = any(ord(ch) > 0x2E7F for ch in cleaned)
        min_len = 8 if has_cjk else 16
        if len(cleaned) < min_len:
            continue
        if cleaned not in seen:
            seen.add(cleaned)
            out.append(cleaned)
    return out[-20:]


def _extract_claude_record_text(rec: dict[str, Any]) -> str:
    rt = str(rec.get("type") or "")
    if not rt or rt in _CLAUDE_NOISE_TYPES:
        return ""
    if rec.get("isSidechain") is True:
        return ""
    if rt == "user" and rec.get("isMeta") is True:
        return ""
    msg = rec.get("message")
    if not isinstance(msg, dict):
        return ""
    content = msg.get("content")
    parts: list[str] = []
    if isinstance(content, str):
        parts.append(content)
    elif isinstance(content, list):
        for blk in content:
            if not isinstance(blk, dict):
                continue
            btype = blk.get("type")
            if btype == "text" and isinstance(blk.get("text"), str):
                parts.append(blk["text"])
            elif btype == "tool_use":
                inp = blk.get("input")
                if isinstance(inp, dict):
                    for k in ("command", "file_path", "pattern"):
                        v = inp.get(k)
                        if isinstance(v, str) and v:
                            parts.append(v)
    return "\n".join(parts)


def _read_claude_tail_corpus(path: str, max_bytes: int = _SCREEN_TAIL_READ_BYTES) -> str:
    try:
        st = os.stat(path)
    except OSError:
        return ""
    if st.st_size <= 0:
        return ""
    start = max(0, st.st_size - max_bytes)
    try:
        with open(path, "rb") as fh:
            if start > 0:
                fh.seek(start)
            raw = fh.read(max_bytes)
    except OSError:
        return ""
    lines = raw.split(b"\n")
    if start > 0 and lines:
        lines = lines[1:]
    chunks: list[str] = []
    for lb in lines:
        if not lb.strip():
            continue
        try:
            rec = json.loads(lb.decode("utf-8", errors="replace"))
        except ValueError:
            continue
        if not isinstance(rec, dict):
            continue
        txt = _extract_claude_record_text(rec)
        if txt:
            chunks.append(_WS_RE.sub(" ", txt))
    return "\n".join(chunks)


def _match_candidate_by_screen(
    candidates: Sequence[tuple[float, str, str]],
    screen_text: str,
) -> tuple[str, str] | None:
    """Match distinctive screen lines against candidate transcript tails.

    Returns `(path, sid)` ONLY when a unique candidate matches; otherwise `None`.
    """
    fingerprints = extract_screen_fingerprints(screen_text)
    if not fingerprints:
        return None
    scored: list[tuple[int, float, str, str]] = []
    for mtime, path, sid in candidates[:_SCREEN_MAX_CANDIDATES]:
        corpus = _read_claude_tail_corpus(path)
        if not corpus:
            continue
        hits = sum(1 for fp in fingerprints if fp in corpus)
        if hits > 0:
            scored.append((hits, mtime, path, sid))
    if not scored:
        return None
    if len(scored) == 1:
        return scored[0][2], scored[0][3]
    scored.sort(key=lambda x: (x[0], x[1]), reverse=True)
    if scored[0][0] >= 2 and scored[0][0] >= scored[1][0] + 2:
        return scored[0][2], scored[0][3]
    return None


# ------------------------------------------------------------------ 3-tier resolver


def _ordered_snapshot_pids(snapshot: PaneProcessSnapshot) -> list[int]:
    seen: set[int] = set()
    ordered: list[int] = []
    for pid in snapshot.descendant_pids:
        if pid not in seen:
            seen.add(pid)
            ordered.append(pid)
    for pid in snapshot.descendant_commands:
        if pid not in seen:
            seen.add(pid)
            ordered.append(pid)
    return ordered


def _detect_live_agent(
    snapshot: PaneProcessSnapshot,
    *,
    claude_home: str = "",
    proc_root: str = "/proc",
) -> tuple[str, dict[int, dict[str, Any]]]:
    """Classify the live AI agent running in *snapshot* from its process tree."""
    pid_sessions: dict[int, dict[str, Any]] = {}
    ordered_pids = _ordered_snapshot_pids(snapshot)

    detected = ""
    for pid in ordered_pids:
        argv = snapshot.descendant_commands.get(pid)
        if argv:
            cls = _classify_argv(argv)
            if cls:
                detected = cls
                break

    # 2. Check Claude's authoritative `~/.claude/sessions/<pid>.json` for live PIDs
    #    (also handles Claude native binaries whose argv0 is a version string).
    if not detected or detected == "claude":
        for pid in ordered_pids:
            rec = read_claude_pid_session(pid, claude_home=claude_home, proc_root=proc_root)
            if rec is not None:
                pid_sessions[pid] = rec
        if not detected and pid_sessions:
            detected = "claude"

    # 3. Fallback to `pane_current_command` when descendant cmdlines didn't name an agent.
    if not detected and snapshot.command:
        cmd_cls = _classify_argv([snapshot.command])
        if cmd_cls:
            detected = cmd_cls

    return (detected or "shell"), pid_sessions


def _select_best_claude_pid_session(
    ordered_pids: Sequence[int],
    pid_sessions: dict[int, dict[str, Any]],
    descendant_commands: dict[int, list[str]],
    *,
    snap_pane_id: str,
    live_cwd: str,
    extra_roots: list[str] | None,
    claude_home: str,
) -> tuple[dict[str, Any], str] | None:
    """Deterministically score and rank live Claude PID session files.

    Priority (highest wins):
      1. Exact tmux pane match (`rec.get("tmux")` ends with `.{snap_pane_id}`)
      2. Interactive session (`kind == "interactive"` and NOT `is_noninteractive_claude_argv`)
      3. Shallower process depth (earlier in BFS `ordered_pids` = parent-most main agent)
      4. Non-empty main (non-subagent) transcript file on disk
    """
    scored: list[tuple[tuple[int, int, int, int, int], dict[str, Any], str]] = []
    for depth_idx, pid in enumerate(ordered_pids):
        rec = pid_sessions.get(pid)
        if rec is None:
            continue
        psid = str(rec.get("sessionId") or "").strip()
        if not psid:
            continue
        pcwd = str(rec.get("cwd") or "").strip()
        rec_tmux = str(rec.get("tmux") or "").strip()
        rec_kind = str(rec.get("kind") or "").strip().lower()
        argv = descendant_commands.get(pid, ())

        tmux_match = 1 if _tmux_field_matches_pane(rec_tmux, snap_pane_id) else 0
        noninteractive = is_noninteractive_claude_argv(argv)
        if noninteractive:
            interactive_score = 0
        elif rec_kind == "interactive":
            interactive_score = 2
        elif not rec_kind:
            interactive_score = 1
        else:
            interactive_score = 0

        tpath = ""
        for try_cwd in (pcwd, live_cwd):
            if not try_cwd:
                continue
            cand = find_claude_transcript_for_session_id(
                psid,
                try_cwd,
                extra_roots=extra_roots,
                claude_home=claude_home,
            )
            if cand and not is_subagent_transcript_path(cand):
                tpath = cand
                break

        has_transcript = 1 if tpath else 0
        nonempty_transcript = 0
        if tpath:
            try:
                nonempty_transcript = 1 if os.stat(tpath).st_size > 0 else 0
            except OSError:
                nonempty_transcript = 0

        rank = (
            tmux_match,
            interactive_score,
            -depth_idx,
            nonempty_transcript,
            has_transcript,
        )
        scored.append((rank, rec, tpath))

    if not scored:
        return None
    scored.sort(key=lambda item: item[0], reverse=True)
    _, best_rec, best_tpath = scored[0]
    return best_rec, best_tpath


def resolve_pane_binding(
    session: str,
    *,
    pane: str = "",
    snapshot: PaneProcessSnapshot | None = None,
    hook_meta: dict[str, Any] | None = None,
    agent_state_dir: str = "",
    claimed_paths: set[str] | None = None,
    screen_text: str = "",
    extra_roots: list[str] | None = None,
    claude_home: str = "",
    live_sessions: set[str] | None = None,
    proc_root: str = "/proc",
    provider_hint: str = "",
    cwd_hint: str = "",
) -> SessionBinding:
    """Resolve the live AI conversation bound to a tmux session/pane.

    Enforces a strict 3-tier deterministic hierarchy:
      Tier 1: Live process tree ground truth (`~/.claude/sessions/<pid>.json`,
              `--resume`, `/proc/<pid>/fd`, or `proc_shell` when no AI is running).
      Tier 2: Live-consistent hook metadata (not ended, pane match, provider match).
      Tier 3: Strictly `live_cwd` Claude fallback (single candidate or screen-verified;
              never blind mtime collision across multiple sessions).
    """
    hook = hook_meta if isinstance(hook_meta, dict) else {}
    hook_state = str(hook.get("state") or "").strip().lower()
    hook_pane = str(hook.get("pane_id") or "").strip()
    hook_tpath = str(hook.get("transcript_path") or "").strip()
    hook_sid = str(hook.get("provider_session_id") or "").strip()
    hook_cwd = str(hook.get("cwd") or "").strip()
    hook_provider = _infer_hook_provider(hook)

    snap_pane_id = snapshot.pane_id.strip() if snapshot and snapshot.pane_id else ""
    eff_pane_id = snap_pane_id or pane.strip() or hook_pane
    live_cwd = snapshot.live_cwd.strip() if snapshot and snapshot.live_cwd else ""

    # Determine whether hook_meta is structurally consistent with this live pane.
    hook_pane_ok = (
        bool(hook)
        and hook_state != "ended"
        and (not snap_pane_id or not hook_pane or hook_pane == snap_pane_id)
    )

    live_agent = ""
    pid_sessions: dict[int, dict[str, Any]] = {}
    if snapshot is not None:
        live_agent, pid_sessions = _detect_live_agent(
            snapshot,
            claude_home=claude_home,
            proc_root=proc_root,
        )
        if live_agent == "shell":
            return SessionBinding(
                provider="shell",
                provider_session_id="",
                transcript_path="",
                cwd=live_cwd or cwd_hint,
                pane_id=snap_pane_id or pane.strip(),
                source="proc_shell",
                verified=True,
            )
        # Reject stale hooks left over from an exited prior agent process in the same pane.
        # Verify hook_pid + hook_pid_start_ticks when recorded, else fall back to timestamp check.
        if hook_pane_ok:
            raw_hpid = hook.get("hook_pid")
            raw_hticks = hook.get("hook_pid_start_ticks")
            if isinstance(raw_hpid, int) and raw_hpid > 0:
                all_snap_pids = set(_ordered_snapshot_pids(snapshot))
                if all_snap_pids and raw_hpid not in all_snap_pids:
                    hook_pane_ok = False
                elif isinstance(raw_hticks, int) and raw_hticks > 0:
                    actual_hticks = read_pid_start_ticks(raw_hpid, proc_root=proc_root)
                    if actual_hticks > 0 and actual_hticks != raw_hticks:
                        hook_pane_ok = False
            if hook_pane_ok:
                agent_start_ts = _live_agent_start_time(
                    snapshot,
                    live_agent,
                    pid_sessions,
                    proc_root=proc_root,
                )
                hook_ts = _extract_hook_timestamp(hook)
                if agent_start_ts > 0.0 and hook_ts > 0.0 and hook_ts < (agent_start_ts - 2.0):
                    hook_pane_ok = False

    # ------------------------------------------------------------ Tier 1: Live Process
    if snapshot is not None:
        ordered_pids = _ordered_snapshot_pids(snapshot)
        if live_agent == "claude":
            # 1a. Authoritative `~/.claude/sessions/<pid>.json` across live descendants,
            #     deterministically ranked so the main interactive agent beats subagents.
            selected = _select_best_claude_pid_session(
                ordered_pids,
                pid_sessions,
                snapshot.descendant_commands,
                snap_pane_id=snap_pane_id,
                live_cwd=live_cwd,
                extra_roots=extra_roots,
                claude_home=claude_home,
            )
            if selected is not None:
                best_rec, best_tpath = selected
                psid = str(best_rec.get("sessionId") or "").strip()
                pcwd = str(best_rec.get("cwd") or "").strip()
                session_title = str(best_rec.get("name") or "").strip()
                if best_tpath and not is_subagent_transcript_path(best_tpath):
                    return SessionBinding(
                        provider="claude",
                        provider_session_id=psid,
                        transcript_path=best_tpath,
                        cwd=pcwd or live_cwd,
                        pane_id=eff_pane_id,
                        source="proc_session_file",
                        verified=True,
                        session_title=session_title,
                    )
                # If the live PID session file gave us an exact sessionId whose transcript isn't
                # flushed yet, check only a non-subagent hook matching THAT exact sessionId.
                if (
                    hook_pane_ok
                    and hook_provider == "claude"
                    and hook_tpath
                    and not is_subagent_transcript_path(hook_tpath)
                ):
                    try:
                        eff_extra = _claude_extra_roots(extra_roots, claude_home)
                        vp = validate_transcript_path(
                            hook_tpath,
                            provider="claude",
                            extra_roots=eff_extra,
                        )
                        if (
                            os.path.isfile(vp)
                            and not is_subagent_transcript_path(vp)
                            and os.path.basename(vp) == f"{psid}.jsonl"
                        ):
                            return SessionBinding(
                                provider="claude",
                                provider_session_id=psid,
                                transcript_path=vp,
                                cwd=pcwd or live_cwd,
                                pane_id=eff_pane_id,
                                source="proc_session_file",
                                verified=True,
                                session_title=session_title,
                            )
                    except ValueError:
                        pass
                return SessionBinding(
                    provider="claude",
                    provider_session_id=psid,
                    transcript_path="",
                    cwd=pcwd or live_cwd,
                    pane_id=eff_pane_id,
                    source="proc_session_file",
                    verified=True,
                    session_title=session_title,
                )

            # 1b. Explicit `--resume <id>` / `-r <id>` in a live interactive Claude descendant.
            for pid in ordered_pids:
                argv = snapshot.descendant_commands.get(pid)
                if not argv or is_noninteractive_claude_argv(argv):
                    continue
                resume_id = extract_claude_resume_id(argv)
                if not resume_id:
                    continue
                tpath = find_claude_transcript_for_session_id(
                    resume_id,
                    live_cwd,
                    extra_roots=extra_roots,
                    claude_home=claude_home,
                )
                if tpath and not is_subagent_transcript_path(tpath):
                    return SessionBinding(
                        provider="claude",
                        provider_session_id=resume_id,
                        transcript_path=tpath,
                        cwd=live_cwd,
                        pane_id=eff_pane_id,
                        source="proc_cmdline",
                        verified=True,
                    )

        elif live_agent == "agy":
            # Only pass hook_tpath into AGY detector if hook is pane-consistent.
            agy_hook_tpath = hook_tpath if (hook_pane_ok and hook_provider == "agy") else ""
            conv_id, agy_path = detect_live_agy_conversation(
                ordered_pids,
                hook_transcript_path=agy_hook_tpath,
                extra_roots=extra_roots,
                proc_root=proc_root,
                live_cwd=live_cwd,
            )
            if agy_path or conv_id:
                from_hook = bool(
                    agy_hook_tpath
                    and extract_agy_conversation_id(agy_hook_tpath, extra_roots=extra_roots) == conv_id
                )
                return SessionBinding(
                    provider="agy",
                    provider_session_id=conv_id,
                    transcript_path=agy_path,
                    cwd=live_cwd or cwd_hint,
                    pane_id=eff_pane_id,
                    source="hook_pane" if from_hook else "proc_fd",
                    verified=True,
                )
            # Check explicit `--resume` / `--conversation` in live AGY cmdline.
            for pid in ordered_pids:
                argv = snapshot.descendant_commands.get(pid)
                if not argv:
                    continue
                rcid = extract_agy_resume_id(argv)
                if rcid:
                    eff_extra = normalize_provider_extra_roots(
                        "agy", extra_roots, pids=ordered_pids, proc_root=proc_root
                    )
                    tp = resolve_provider_transcript("agy", session_id=rcid, extra_roots=eff_extra) or ""
                    if tp and not _is_agy_subagent_transcript(tp):
                        return SessionBinding(
                            provider="agy",
                            provider_session_id=rcid,
                            transcript_path=tp,
                            cwd=live_cwd or cwd_hint,
                            pane_id=eff_pane_id,
                            source="proc_cmdline",
                            verified=True,
                        )

        elif live_agent == "codex":
            csid, cpath = detect_live_codex_transcript(
                ordered_pids,
                extra_roots=extra_roots,
                proc_root=proc_root,
            )
            if cpath or csid:
                return SessionBinding(
                    provider="codex",
                    provider_session_id=csid,
                    transcript_path=cpath,
                    cwd=live_cwd or cwd_hint,
                    pane_id=eff_pane_id,
                    source="proc_fd",
                    verified=True,
                )
            # Check explicit `codex resume <id>` / `ducx resume <id>` / `--session <id>` cmdline.
            codex_drv = get_default_registry().get("codex")
            if isinstance(codex_drv, CodexDriver):
                tsnap = TerminalProcessSnapshot(
                    session=snapshot.session,
                    runtime="tmux",
                    pane_id=snapshot.pane_id,
                    root_pid=snapshot.pane_pid,
                    live_cwd=snapshot.live_cwd,
                    title=snapshot.title,
                    command=snapshot.command,
                    descendant_pids=snapshot.descendant_pids,
                    descendant_commands=snapshot.descendant_commands,
                )
                chit = codex_drv.bind_from_cmdline(
                    ordered_pids,
                    tsnap,
                    proc_root=proc_root,
                    extra_roots=extra_roots,
                )
                if chit is not None and (chit.transcript_path or chit.session_id):
                    return SessionBinding(
                        provider="codex",
                        provider_session_id=chit.session_id,
                        transcript_path=chit.transcript_path,
                        cwd=chit.cwd or live_cwd or cwd_hint,
                        pane_id=eff_pane_id,
                        source="proc_cmdline",
                        verified=True,
                        session_title=chit.native_title,
                    )

        elif live_agent == "acp":
            acp_drv = get_default_registry().get("acp")
            if isinstance(acp_drv, AcpDriver):
                tsnap = TerminalProcessSnapshot(
                    session=snapshot.session,
                    runtime="tmux",
                    pane_id=snapshot.pane_id,
                    root_pid=snapshot.pane_pid,
                    live_cwd=snapshot.live_cwd,
                    title=snapshot.title,
                    command=snapshot.command,
                    descendant_pids=snapshot.descendant_pids,
                    descendant_commands=snapshot.descendant_commands,
                )
                ahit = acp_drv.bind_from_pid_or_fd(
                    ordered_pids,
                    tsnap,
                    proc_root=proc_root,
                    extra_roots=extra_roots,
                ) or acp_drv.bind_from_cmdline(
                    ordered_pids,
                    tsnap,
                    proc_root=proc_root,
                    extra_roots=extra_roots,
                )
                if ahit is not None:
                    return SessionBinding(
                        provider="acp",
                        provider_session_id=ahit.session_id,
                        transcript_path=ahit.transcript_path,
                        cwd=live_cwd or cwd_hint,
                        pane_id=eff_pane_id,
                        source=ahit.source,
                        verified=ahit.verified,
                        session_title=ahit.native_title,
                    )

    # Determine effective provider for Tier 2 & Tier 3.
    if snapshot is not None:
        eff_provider = live_agent
    else:
        norm_hint = _normalize_provider(provider_hint)
        if hook_provider == "agy" or norm_hint == "agy":
            eff_provider = "agy"
        elif norm_hint in ("claude", "agy", "codex", "acp"):
            eff_provider = norm_hint
        elif hook_provider:
            eff_provider = hook_provider
        else:
            eff_provider = "shell"

    # ------------------------------------------------------------ Tier 2: Consistent Hook
    if hook_pane_ok and eff_provider in ("claude", "agy", "codex", "acp"):
        provider_matches = (not hook_provider) or (hook_provider == eff_provider)
        if snapshot is not None:
            # Strict rule when live process is known: hook MUST match live provider.
            provider_matches = hook_provider == eff_provider
        if provider_matches:
            eff_extra = normalize_provider_extra_roots(
                eff_provider,
                _claude_extra_roots(extra_roots, claude_home) if eff_provider == "claude" else extra_roots,
                claude_home=claude_home,
            )
            resolved = ""
            if hook_tpath and not (
                eff_provider == "claude" and is_subagent_transcript_path(hook_tpath)
            ):
                resolved = (
                    resolve_provider_transcript(
                        eff_provider,
                        transcript_path=hook_tpath,
                        extra_roots=eff_extra,
                    )
                    or ""
                )
            if not resolved and hook_sid and not (
                eff_provider == "claude" and hook_tpath and is_subagent_transcript_path(hook_tpath)
            ):
                # For Claude, only check live_cwd when snapshot exists (never stale hook cwd).
                lookup_cwd = live_cwd if snapshot is not None else (cwd_hint or hook_cwd)
                resolved = (
                    resolve_provider_transcript(
                        eff_provider,
                        session_id=hook_sid,
                        cwd=lookup_cwd,
                        extra_roots=eff_extra,
                    )
                    or ""
                )
            if resolved and eff_provider == "claude" and is_subagent_transcript_path(resolved):
                resolved = ""
            if resolved and eff_provider == "agy" and _is_agy_subagent_transcript(resolved):
                resolved = ""
            if resolved and os.path.isfile(resolved):
                if eff_provider == "agy":
                    real_sid = extract_agy_conversation_id(resolved, extra_roots=extra_roots)
                elif eff_provider == "claude":
                    stem = os.path.basename(resolved)[:-6]
                    real_sid = stem if _is_safe_session_id(stem) else hook_sid
                else:
                    real_sid = hook_sid or _extract_codex_session_id(resolved)
                return SessionBinding(
                    provider=eff_provider,
                    provider_session_id=real_sid,
                    transcript_path=resolved,
                    cwd=live_cwd or cwd_hint or hook_cwd,
                    pane_id=eff_pane_id,
                    source="hook_pane",
                    verified=True,
                )

    # ------------------------------------------------------------ Tier 3: Screen-Verified Fallback
    search_cwd = live_cwd if snapshot is not None else (cwd_hint or hook_cwd)
    if eff_provider == "claude" and search_cwd:
        candidates = _list_unclaimed_claude_candidates(
            search_cwd,
            session_name=session,
            agent_state_dir=agent_state_dir,
            claimed_paths=claimed_paths,
            extra_roots=extra_roots,
            claude_home=claude_home,
            live_sessions=live_sessions,
        )
        if len(candidates) == 1:
            _, best_path, best_sid = candidates[0]
            return SessionBinding(
                provider="claude",
                provider_session_id=best_sid,
                transcript_path=best_path,
                cwd=search_cwd,
                pane_id=eff_pane_id,
                source="single_cwd_candidate",
                verified=False,
            )
        if len(candidates) > 1 and screen_text:
            matched = _match_candidate_by_screen(candidates, screen_text)
            if matched is not None:
                best_path, best_sid = matched
                return SessionBinding(
                    provider="claude",
                    provider_session_id=best_sid,
                    transcript_path=best_path,
                    cwd=search_cwd,
                    pane_id=eff_pane_id,
                    source="screen_verified_cwd",
                    verified=True,
                )

    return SessionBinding(
        provider=eff_provider,
        provider_session_id="",
        transcript_path="",
        cwd=search_cwd or live_cwd or cwd_hint,
        pane_id=eff_pane_id,
        source="unbound",
        verified=False,
    )
