"""Built-in provider drivers (Claude, Codex/DUCX, Antigravity, generic ACP, Shell) and registry.

Single source of truth for:
- Provider capability declarations (`supports_native_pty=True` across all AI drivers)
- Unified process / argv / command / profile detection (zero divergent regex tables)
- Per-provider deterministic binding hooks (PID session files, open lock/transcript FDs,
  CLI flags, CWD correlation, and `first_prompt` + native title extraction)

Pure Python standard library.
"""
from __future__ import annotations

import json
import os
import re
import shlex
import sqlite3
import threading
import time
from typing import Any, Sequence
from urllib.parse import quote, unquote

from kore.chat.transcript import (
    _claude_project_slugs,
    _find_codex_session,
    _is_safe_session_id,
    allowed_transcript_roots,
    resolve_provider_transcript,
    validate_transcript_path,
)
from kore.contracts.schema import (
    PROTOCOL_VERSION,
    CapabilitiesManifest,
    ProviderCapabilities,
    SlashCommandSpec,
)
from .base import (
    RUNTIME_BINS,
    RESUME_PERMISSION_MODE_PRESERVE,
    ProviderBindHit,
    ProviderDriver,
    TerminalProcessSnapshot,
    TranscriptCandidate,
    candidate_home_dirs,
    clean_extra_args,
    clean_prompt_preview,
    is_agy_subagent_transcript,
    is_subagent_transcript_path,
    iter_proc_fd_targets,
    read_pid_start_ticks,
    read_proc_environ,
    resolve_resume_binary,
    unwrap_argv,
    validate_flag_value,
    validate_resume_binary,
    validate_resume_session_id,
)

# ------------------------------------------------------------------ shared regexes

_AGY_PRESENCE_LOCK_RE = re.compile(
    r"^(.+?antigravity-cli)/presence/([A-Za-z0-9._-]+)\.lock$",
    re.IGNORECASE,
)
_AGY_GENERIC_PRESENCE_LOCK_RE = re.compile(
    r"^(.+?)/presence/([A-Za-z0-9._-]+)\.lock$",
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
_AGY_HOME_FROM_FD_RE = re.compile(
    r"^(.+?antigravity-cli)/(?:presence|conversations|brain)/",
    re.IGNORECASE,
)
_CODEX_LOCK_RE = re.compile(
    r"^(.+?)/thread-writer-locks/([A-Za-z0-9._-]+)\.lock$",
    re.IGNORECASE,
)
_CODEX_ROLLOUT_ID_RE = re.compile(
    r"rollout-\d{4}-\d{2}-\d{2}T\d{2}-\d{2}-\d{2}-([A-Za-z0-9._-]+)\.jsonl$",
    re.IGNORECASE,
)
_CODEX_SESSIONS_FD_RE = re.compile(
    r"^(.+?/sessions)/.+?\.jsonl$",
    re.IGNORECASE,
)
_ACP_FD_RE = re.compile(
    r"/(\.local/share/opencode|\.opencode|\.kiro|\.pi|\.muse|\.aider)/.+?\.(?:jsonl|db|sqlite)$",
    re.IGNORECASE,
)

_PROMPT_HEAD_SCAN_BYTES = 64 * 1024
_PROMPT_TAIL_SCAN_BYTES = 16 * 1024
_AGY_PROMPT_HEAD_BYTES = 32 * 1024
_SQLITE_RO_TIMEOUT_S = 0.5
_NETWORK_FSTYPES: frozenset[str] = frozenset({
    "nfs",
    "nfs4",
    "gpfs",
    "ceph",
    "lustre",
    "cifs",
    "smb3",
    "fuse.sshfs",
})
_MOUNT_ESCAPE_RE = re.compile(r"\\([0-7]{3})")
_MOUNTS_CACHE_LOCK = threading.Lock()
_MOUNTS_CACHE: dict[str, tuple[float, tuple[tuple[str, str], ...]]] = {}
_MOUNTS_CACHE_TTL_S = 60.0


def _safe_float(val: Any, default: float = 0.0) -> float:
    if val is None or val == "":
        return default
    try:
        return float(val)
    except (TypeError, ValueError):
        return default

# ------------------------------------------------------------------ shared provider helpers


def _dedupe_paths(paths: Sequence[str]) -> list[str]:
    seen: set[str] = set()
    out: list[str] = []
    for p in paths:
        if not p or not isinstance(p, str) or "\x00" in p:
            continue
        rp = os.path.realpath(os.path.expanduser(p))
        if rp not in seen:
            seen.add(rp)
            out.append(rp)
    return out


def clear_mounts_cache() -> None:
    """Clear the cached `/proc/mounts` table (primarily for unit tests)."""
    with _MOUNTS_CACHE_LOCK:
        _MOUNTS_CACHE.clear()


def _cwd_equals(a: str, b: str) -> bool:
    if not a or not b:
        return False
    na = a.rstrip("/") or "/"
    nb = b.rstrip("/") or "/"
    if na == nb:
        return True
    try:
        return (os.path.realpath(na).rstrip("/") or "/") == (os.path.realpath(nb).rstrip("/") or "/")
    except OSError:
        return False


def _agy_home_under_extra_roots(agy_home: str, extra_roots: Sequence[str] | None) -> bool:
    """Return True if *agy_home* resides under any caller-provided extra root (or its parent if `/brain`)."""
    if not agy_home or not extra_roots:
        return False
    real_home = os.path.realpath(os.path.expanduser(agy_home)).rstrip("/") or "/"
    for root in extra_roots:
        if not root or not isinstance(root, str) or "\x00" in root:
            continue
        real_r = os.path.realpath(os.path.expanduser(root)).rstrip("/") or "/"
        allowed = os.path.dirname(real_r).rstrip("/") or "/" if os.path.basename(real_r) == "brain" else real_r
        if real_home == allowed or real_home.startswith(allowed + "/"):
            return True
    return False


def _load_mounts_cached(mounts_path: str = "/proc/mounts") -> tuple[tuple[str, str], ...]:
    now = time.monotonic()
    with _MOUNTS_CACHE_LOCK:
        cached = _MOUNTS_CACHE.get(mounts_path)
        if cached is not None and (now - cached[0]) < _MOUNTS_CACHE_TTL_S:
            return cached[1]
    by_mp: dict[str, str] = {}
    try:
        with open(mounts_path, "r", encoding="utf-8", errors="replace") as fh:
            for line in fh:
                parts = line.split()
                if len(parts) < 3:
                    continue
                mp = _MOUNT_ESCAPE_RE.sub(lambda m: chr(int(m.group(1), 8)), parts[1])
                fstype = parts[2].strip().lower()
                if mp:
                    norm_mp = mp.rstrip("/") or "/"
                    # Keep LAST entry per mountpoint so later mounts (e.g. nfs/gpfs) shadow autofs.
                    by_mp[norm_mp] = fstype
    except OSError:
        by_mp = {}
    # Longest mountpoint prefix wins.
    entries = sorted(by_mp.items(), key=lambda item: len(item[0]), reverse=True)
    result = tuple(entries)
    with _MOUNTS_CACHE_LOCK:
        _MOUNTS_CACHE[mounts_path] = (now, result)
    return result


def is_network_filesystem(path: str, *, mounts_path: str = "/proc/mounts") -> bool:
    """Return True if *path* resides on a network/clustered FS (NFS/GPFS/Lustre/Ceph/CIFS/SSHFS)."""
    if not path or not isinstance(path, str):
        return False
    real = os.path.realpath(os.path.expanduser(path)).rstrip("/") or "/"
    for mp, fstype in _load_mounts_cached(mounts_path):
        if mp == "/" or real == mp or real.startswith(mp + "/"):
            return fstype in _NETWORK_FSTYPES
    return False


def build_sqlite_ro_uri(db_path: str, *, mounts_path: str = "/proc/mounts") -> str:
    """Build a URL-quoted read-only SQLite URI, adding `immutable=1` on network/GPFS mounts.

    On NFS/GPFS, opening WAL-mode SQLite without `immutable=1` causes SQLite to open `-wal`/`-shm`
    with `O_RDWR` and POSIX NLM locks, risking multi-minute kernel D-state stalls.
    """
    real_db = os.path.realpath(os.path.expanduser(db_path))
    quoted = quote(real_db, safe="/:")
    if is_network_filesystem(real_db, mounts_path=mounts_path):
        return f"file:{quoted}?mode=ro&immutable=1"
    return f"file:{quoted}?mode=ro"


def _open_sqlite_ro(
    db_path: str,
    *,
    mounts_path: str = "/proc/mounts",
) -> sqlite3.Connection | None:
    if not db_path or not os.path.isfile(db_path):
        return None
    try:
        uri = build_sqlite_ro_uri(db_path, mounts_path=mounts_path)
        conn = sqlite3.connect(uri, uri=True, timeout=_SQLITE_RO_TIMEOUT_S)
        conn.row_factory = sqlite3.Row
        return conn
    except sqlite3.Error:
        return None


def _table_columns(conn: sqlite3.Connection, table: str) -> set[str]:
    try:
        rows = conn.execute(f"PRAGMA table_info({table})").fetchall()
        return {str(r[1]) for r in rows if len(r) > 1}
    except sqlite3.Error:
        return set()


def _partition_local_first(
    paths: Sequence[str],
    *,
    mounts_path: str = "/proc/mounts",
) -> tuple[list[str], list[str]]:
    local_dirs: list[str] = []
    net_dirs: list[str] = []
    for p in _dedupe_paths(paths):
        if is_network_filesystem(p, mounts_path=mounts_path):
            net_dirs.append(p)
        else:
            local_dirs.append(p)
    return local_dirs, net_dirs


def _proc_homes(
    pids: Sequence[int],
    *,
    proc_root: str = "/proc",
    mounts_path: str = "/proc/mounts",
) -> list[str]:
    extra_homes: list[str] = []
    for pid in pids:
        env = read_proc_environ(pid, proc_root=proc_root)
        val_home = env.get("HOME", "").strip()
        if val_home and os.path.isabs(val_home):
            extra_homes.append(val_home)
        hot = env.get("DSHOK_HOT_ROOT", "").strip()
        if hot and os.path.isabs(hot):
            extra_homes.append(os.path.join(hot, "home"))
        for key in ("DSHOK_HOME", "DSHOK_GPFS_HOME"):
            val = env.get(key, "").strip()
            if val and os.path.isabs(val):
                extra_homes.append(val)
    local_homes, net_homes = _partition_local_first(
        candidate_home_dirs(extra_homes),
        mounts_path=mounts_path,
    )
    return [*local_homes, *net_homes]


def collect_explicit_provider_roots(
    provider: str,
    extra_roots: Sequence[str] | None = None,
    *,
    pids: Sequence[int] = (),
    proc_root: str = "/proc",
    claude_home: str = "",
    fd_targets: Sequence[str] = (),
) -> list[str]:
    """Collect ONLY explicit transcript roots (caller extra_roots, env/proc homes, open FDs).

    Unlike `normalize_provider_extra_roots`, this excludes implicit `DSHOK_GPFS_HOME` fallbacks
    so SQLite home selection can still distinguish explicit GPFS overrides from fallback homes.
    """
    norm = (provider or "").strip().lower()
    if norm in ("ducx", "ducxmax", "ducx-max", "openai-codex", "@openai/codex"):
        norm = "codex"
    elif norm in ("antigravity", "antigravity-cli"):
        norm = "agy"
    elif norm in ("claude-code", "claude_code", "@anthropic-ai/claude-code"):
        norm = "claude"
    elif norm in ("opencode", "kiro", "kiro-cli", "pi", "crush", "muse", "aider"):
        norm = "acp"

    roots: list[str] = list(extra_roots or [])

    if norm in ("", "claude"):
        if claude_home:
            roots.append(os.path.join(os.path.expanduser(claude_home), "projects"))
        env_cc = (os.environ.get("CLAUDE_CONFIG_DIR") or "").strip()
        if env_cc and os.path.isabs(env_cc):
            roots.append(os.path.join(env_cc, "projects"))
        for pid in pids:
            env = read_proc_environ(pid, proc_root=proc_root)
            pcc = env.get("CLAUDE_CONFIG_DIR", "").strip()
            if pcc and os.path.isabs(pcc):
                roots.append(os.path.join(pcc, "projects"))

    if norm in ("", "codex"):
        for k in ("CODEX_HOME", "DUCX_HOME"):
            val = (os.environ.get(k) or "").strip()
            if val and os.path.isabs(val):
                roots.append(os.path.join(val, "sessions"))
        for pid in pids:
            env = read_proc_environ(pid, proc_root=proc_root)
            for k in ("CODEX_HOME", "DUCX_HOME"):
                val = env.get(k, "").strip()
                if val and os.path.isabs(val):
                    roots.append(os.path.join(val, "sessions"))
        for target in fd_targets:
            t_norm = target.replace("\\", "/")
            m_lock = _CODEX_LOCK_RE.match(t_norm)
            if m_lock:
                roots.append(os.path.join(m_lock.group(1), "sessions"))
                continue
            m_sess = _CODEX_SESSIONS_FD_RE.match(t_norm)
            if m_sess:
                roots.append(m_sess.group(1))

    if norm in ("", "agy"):
        for target in fd_targets:
            t_norm = target.replace("\\", "/")
            m_home = _AGY_HOME_FROM_FD_RE.match(t_norm)
            if m_home:
                roots.append(os.path.join(m_home.group(1), "brain"))

    return _dedupe_paths(roots)


def normalize_provider_extra_roots(
    provider: str,
    extra_roots: Sequence[str] | None = None,
    *,
    pids: Sequence[int] = (),
    proc_root: str = "/proc",
    claude_home: str = "",
    fd_targets: Sequence[str] = (),
) -> list[str]:
    """Build normalized extra transcript roots bridging hot-tier, GPFS, and env homes."""
    norm = (provider or "").strip().lower()
    if norm in ("ducx", "ducxmax", "ducx-max", "openai-codex", "@openai/codex"):
        norm = "codex"
    elif norm in ("antigravity", "antigravity-cli"):
        norm = "agy"
    elif norm in ("claude-code", "claude_code", "@anthropic-ai/claude-code"):
        norm = "claude"
    elif norm in ("opencode", "kiro", "kiro-cli", "pi", "crush", "muse", "aider"):
        norm = "acp"

    roots: list[str] = collect_explicit_provider_roots(
        norm,
        extra_roots,
        pids=pids,
        proc_root=proc_root,
        claude_home=claude_home,
        fd_targets=fd_targets,
    )
    homes = _proc_homes(pids, proc_root=proc_root)

    if norm in ("", "claude"):
        for h in homes:
            roots.append(os.path.join(h, ".claude", "projects"))

    if norm in ("", "codex"):
        for h in homes:
            roots.append(os.path.join(h, ".codex", "sessions"))
            roots.append(os.path.join(h, ".ducx", "sessions"))

    if norm in ("", "agy"):
        for h in homes:
            roots.append(os.path.join(h, ".gemini", "antigravity-cli", "brain"))

    if norm in ("", "acp"):
        for h in homes:
            roots.append(os.path.join(h, ".local", "share", "opencode"))
            roots.append(os.path.join(h, ".opencode"))
            roots.append(os.path.join(h, ".kiro"))
            roots.append(os.path.join(h, ".pi"))
            roots.append(os.path.join(h, ".muse"))
            roots.append(os.path.join(h, ".aider"))

    return _dedupe_paths(roots)


# ------------------------------------------------------------------ Claude helpers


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
    if not rec_tmux or not snap_pane_id:
        return False
    rt = rec_tmux.strip()
    sp = snap_pane_id.strip()
    if not rt or not sp:
        return False
    return rt == sp or rt.endswith(f".{sp}")


def read_claude_pid_session_record(
    pid: int,
    claude_home: str = "",
    *,
    proc_root: str = "/proc",
) -> dict[str, Any] | None:
    """O(1) direct read of `~/.claude/sessions/<pid>.json` with `procStart` PID-reuse verification."""
    if not isinstance(pid, int) or pid <= 0:
        return None
    bases: list[str] = []
    if claude_home:
        bases.append(os.path.expanduser(claude_home))
    else:
        env_dir = (os.environ.get("CLAUDE_CONFIG_DIR") or "").strip()
        if env_dir:
            bases.append(os.path.expanduser(env_dir))
        if proc_root:
            env = read_proc_environ(pid, proc_root=proc_root)
            pcc = env.get("CLAUDE_CONFIG_DIR", "").strip()
            if pcc and os.path.isabs(pcc):
                bases.append(pcc)
        for h in _proc_homes((pid,), proc_root=proc_root):
            bases.append(os.path.join(h, ".claude"))

    seen_bases: set[str] = set()
    has_proc = bool(proc_root and os.path.isdir(proc_root))
    for base in bases:
        rb = os.path.realpath(base)
        if rb in seen_bases:
            continue
        seen_bases.add(rb)
        path = os.path.join(base, "sessions", f"{pid}.json")
        try:
            with open(path, "r", encoding="utf-8") as fh:
                data = json.load(fh)
        except (OSError, ValueError):
            continue
        if not isinstance(data, dict):
            continue
        sid = str(data.get("sessionId") or data.get("session_id") or "").strip()
        if not _is_safe_session_id(sid):
            continue

        # Validate procStart against /proc/<pid>/stat field 22 to eliminate PID-reuse bugs!
        raw_proc_start = data.get("procStart")
        if raw_proc_start is not None and str(raw_proc_start).strip():
            try:
                expected_ticks = int(str(raw_proc_start).strip())
            except ValueError:
                expected_ticks = 0
            if expected_ticks > 0 and has_proc:
                stat_path = os.path.join(proc_root, str(pid), "stat")
                if not os.path.isfile(stat_path):
                    # PID does not exist in proc_root -> stale session file from a dead process!
                    continue
                actual_ticks = read_pid_start_ticks(pid, proc_root=proc_root)
                if actual_ticks > 0 and actual_ticks != expected_ticks:
                    # PID was reused by a different process -> continue checking remaining bases!
                    continue

        raw_pid = data.get("pid")
        eff_pid = int(raw_pid) if isinstance(raw_pid, int) and raw_pid > 0 else pid
        return {
            **data,
            "sessionId": sid,
            "cwd": str(data.get("cwd") or "").strip(),
            "pid": eff_pid,
        }
    return None


def _find_claude_transcript_path(
    session_id: str,
    cwd: str,
    extra_roots: Sequence[str] | None = None,
    *,
    claude_home: str = "",
) -> str:
    if not _is_safe_session_id(session_id) or not cwd or not isinstance(cwd, str):
        return ""
    eff_extra = normalize_provider_extra_roots("claude", extra_roots, claude_home=claude_home)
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


def _extract_claude_user_text(rec: dict[str, Any]) -> str:
    msg = rec.get("message")
    if isinstance(msg, dict):
        content = msg.get("content")
    else:
        content = rec.get("content")
    parts: list[str] = []
    if isinstance(content, str):
        parts.append(content)
    elif isinstance(content, list):
        has_text = False
        for blk in content:
            if not isinstance(blk, dict):
                continue
            btype = str(blk.get("type") or "")
            if btype == "tool_result":
                continue
            if btype in ("text", "input_text") and isinstance(blk.get("text"), str):
                parts.append(blk["text"])
                has_text = True
        if not has_text:
            return ""
    return clean_prompt_preview("\n".join(parts))


# ------------------------------------------------------------------ Codex/DUCX helpers


def _extract_codex_session_id_from_file(tpath: str) -> str:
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


def _select_home_dirs_for_sqlite(
    raw_dirs: Sequence[str],
    db_filename: str,
    *,
    explicit_home: str = "",
    explicit_dirs: Sequence[str] = (),
    transcript_path: str = "",
    for_sqlite: bool = False,
    mounts_path: str = "/proc/mounts",
) -> list[str]:
    """Order candidate home dirs strictly local-SSD-first while never dropping explicit overrides."""
    local_dirs, net_dirs = _partition_local_first(raw_dirs, mounts_path=mounts_path)
    if not for_sqlite:
        return [*local_dirs, *net_dirs]

    explicit_list = list(explicit_dirs or ())
    if explicit_home:
        explicit_list.append(explicit_home)
    explicit_set = set(_dedupe_paths(explicit_list))
    explicit_net = [d for d in net_dirs if d in explicit_set]

    # If the target transcript explicitly lives on a network/GPFS mount, keep its exact home first.
    if transcript_path and is_network_filesystem(transcript_path, mounts_path=mounts_path):
        if explicit_home:
            real_exp = os.path.realpath(os.path.expanduser(explicit_home))
            rest = [d for d in (*local_dirs, *net_dirs) if d != real_exp]
            return [real_exp, *rest]
        return [*local_dirs, *net_dirs]

    # If the target transcript is on a local filesystem, keep local dirs + explicit overrides only.
    if transcript_path:
        return [*local_dirs, *explicit_net]

    # If a local SSD SQLite DB already exists, skip implicit GPFS fallback DBs,
    # but NEVER drop explicit CODEX_HOME / DUCX_HOME / extra_roots directories!
    if any(os.path.isfile(os.path.join(d, db_filename)) for d in local_dirs):
        return [*local_dirs, *explicit_net]

    return [*local_dirs, *net_dirs]


def _codex_home_dirs(
    *,
    pids: Sequence[int] = (),
    proc_root: str = "/proc",
    extra_roots: Sequence[str] | None = None,
    transcript_path: str = "",
    for_sqlite: bool = False,
    mounts_path: str = "/proc/mounts",
) -> list[str]:
    raw: list[str] = []
    explicit_dirs: list[str] = []
    explicit_home = ""
    if transcript_path:
        norm = transcript_path.replace("\\", "/")
        idx = norm.rfind("/sessions/")
        if idx > 0:
            explicit_home = norm[:idx]
            raw.append(explicit_home)
            explicit_dirs.append(explicit_home)
    for k in ("CODEX_HOME", "DUCX_HOME"):
        val = (os.environ.get(k) or "").strip()
        if val and os.path.isabs(val):
            raw.append(val)
            explicit_dirs.append(val)
    for pid in pids:
        env = read_proc_environ(pid, proc_root=proc_root)
        for k in ("CODEX_HOME", "DUCX_HOME"):
            val = env.get(k, "").strip()
            if val and os.path.isabs(val):
                raw.append(val)
                explicit_dirs.append(val)
    for r in extra_roots or ():
        if not r:
            continue
        rp = os.path.realpath(os.path.expanduser(r))
        target = os.path.dirname(rp) if os.path.basename(rp) == "sessions" else rp
        raw.append(target)
        explicit_dirs.append(target)
    for h in _proc_homes(pids, proc_root=proc_root, mounts_path=mounts_path):
        raw.append(os.path.join(h, ".codex"))
        raw.append(os.path.join(h, ".ducx"))
    return _select_home_dirs_for_sqlite(
        raw,
        "state_5.sqlite",
        explicit_home=explicit_home,
        explicit_dirs=explicit_dirs,
        transcript_path=transcript_path,
        for_sqlite=for_sqlite,
        mounts_path=mounts_path,
    )


def _query_codex_thread_by_id(codex_home: str, thread_id: str) -> dict[str, Any] | None:
    if not codex_home or not _is_safe_session_id(thread_id):
        return None
    db_path = os.path.join(codex_home, "state_5.sqlite")
    conn = _open_sqlite_ro(db_path)
    if conn is None:
        return None
    try:
        cols = _table_columns(conn, "threads")
        if "id" not in cols:
            return None
        wanted = [
            c
            for c in (
                "id",
                "rollout_path",
                "cwd",
                "title",
                "name",
                "first_user_message",
                "attached_thread_parent_id",
                "created_at",
                "updated_at",
                "archived",
            )
            if c in cols
        ]
        sql = f"SELECT {', '.join(wanted)} FROM threads WHERE id = ? LIMIT 1"
        row = conn.execute(sql, (thread_id,)).fetchone()
        if row is None:
            return None
        return {k: row[k] for k in wanted}
    except sqlite3.Error:
        return None
    finally:
        conn.close()


def _query_codex_session_index_title(codex_home: str, thread_id: str) -> str:
    if not codex_home or not thread_id:
        return ""
    idx_path = os.path.join(codex_home, "session_index.jsonl")
    if not os.path.isfile(idx_path):
        return ""
    try:
        st = os.stat(idx_path)
        start = max(0, st.st_size - 256 * 1024)
        with open(idx_path, "rb") as fh:
            if start > 0:
                fh.seek(start)
            raw = fh.read(256 * 1024)
        lines = raw.split(b"\n")
        if start > 0 and lines:
            lines = lines[1:]
        for lb in reversed(lines):
            if not lb.strip():
                continue
            try:
                rec = json.loads(lb.decode("utf-8", errors="replace"))
            except ValueError:
                continue
            if not isinstance(rec, dict):
                continue
            rid = str(rec.get("id") or rec.get("thread_id") or "").strip()
            if rid == thread_id:
                tn = str(rec.get("thread_name") or rec.get("title") or "").strip()
                if tn:
                    return clean_prompt_preview(tn, max_chars=120)
    except OSError:
        pass
    return ""


# ------------------------------------------------------------------ AGY helpers


def _agy_home_dirs(
    *,
    pids: Sequence[int] = (),
    proc_root: str = "/proc",
    extra_roots: Sequence[str] | None = None,
    transcript_path: str = "",
    for_sqlite: bool = False,
    mounts_path: str = "/proc/mounts",
) -> list[str]:
    raw: list[str] = []
    explicit_dirs: list[str] = []
    explicit_home = ""
    if transcript_path:
        norm = transcript_path.replace("\\", "/")
        idx = norm.rfind("/brain/")
        if idx > 0:
            explicit_home = norm[:idx]
            raw.append(explicit_home)
            explicit_dirs.append(explicit_home)
    for r in extra_roots or ():
        if not r:
            continue
        rp = os.path.realpath(os.path.expanduser(r))
        target = os.path.dirname(rp) if os.path.basename(rp) == "brain" else rp
        raw.append(target)
        explicit_dirs.append(target)
    for h in _proc_homes(pids, proc_root=proc_root, mounts_path=mounts_path):
        raw.append(os.path.join(h, ".gemini", "antigravity-cli"))
    return _select_home_dirs_for_sqlite(
        raw,
        "conversation_summaries.db",
        explicit_home=explicit_home,
        explicit_dirs=explicit_dirs,
        transcript_path=transcript_path,
        for_sqlite=for_sqlite,
        mounts_path=mounts_path,
    )


def query_agy_conversation_summary(agy_home: str, conv_id: str) -> dict[str, Any] | None:
    """O(1) read-only lookup in `<agy_home>/conversation_summaries.db`."""
    if not agy_home or not _is_safe_session_id(conv_id):
        return None
    db_path = os.path.join(agy_home, "conversation_summaries.db")
    conn = _open_sqlite_ro(db_path)
    if conn is None:
        return None
    try:
        cols = _table_columns(conn, "conversation_summaries")
        if "conversation_id" not in cols:
            return None
        wanted = [
            c
            for c in (
                "conversation_id",
                "title",
                "preview",
                "parent_conversation_id",
                "nesting_depth",
                "workspace_uris",
                "killed",
                "created_at",
                "updated_at",
                "last_modified",
            )
            if c in cols
        ]
        sql = f"SELECT {', '.join(wanted)} FROM conversation_summaries WHERE conversation_id = ? LIMIT 1"
        row = conn.execute(sql, (conv_id,)).fetchone()
        if row is None:
            return None
        return {k: row[k] for k in wanted}
    except sqlite3.Error:
        return None
    finally:
        conn.close()


def _is_agy_summary_subagent(summary: dict[str, Any] | None) -> bool:
    if not isinstance(summary, dict):
        return False
    parent = str(summary.get("parent_conversation_id") or "").strip()
    if parent:
        return True
    try:
        depth = int(summary.get("nesting_depth") or 0)
        if depth > 0:
            return True
    except (TypeError, ValueError):
        pass
    return False


def _agy_workspace_matches_cwd(workspace_uris: Any, cwd: str) -> bool:
    if not cwd or not workspace_uris:
        return False
    norm_cwd = cwd.rstrip("/") or "/"
    real_cwd = os.path.realpath(cwd).rstrip("/") or "/"
    targets = {norm_cwd, real_cwd}
    raw_items: list[str] = []
    if isinstance(workspace_uris, str):
        s = workspace_uris.strip()
        if s.startswith("["):
            try:
                parsed = json.loads(s)
                if isinstance(parsed, list):
                    raw_items.extend(str(x) for x in parsed if x)
                else:
                    raw_items.append(s)
            except ValueError:
                raw_items.append(s)
        else:
            raw_items.append(s)
    elif isinstance(workspace_uris, (list, tuple)):
        raw_items.extend(str(x) for x in workspace_uris if x)
    for uri in raw_items:
        u = unquote(uri.strip())
        if u.startswith("file://"):
            u = u[7:]
        u_norm = u.rstrip("/") or "/"
        if u_norm in targets:
            return True
        if os.path.realpath(u_norm).rstrip("/") in targets:
            return True
    return False


def _is_agy_remote_control_serve(argv: Sequence[str]) -> bool:
    toks = [str(t or "").strip().lower() for t in argv]
    return "remote-control" in toks and "serve" in toks


# ------------------------------------------------------------------ Concrete Drivers


class ClaudeDriver(ProviderDriver):
    driver_id = "claude"
    default_binary = "claude"
    detect_pattern = re.compile(r"^claude(?:[-_]code)?$", re.IGNORECASE)

    def capabilities(self) -> ProviderCapabilities:
        return ProviderCapabilities(
            id="claude",
            label="Claude",
            aliases=("claude-code", "claude_code", "@anthropic-ai/claude-code"),
            supports_structured=True,
            supports_tmux=True,
            supports_native_pty=True,
            supports_handoff=True,
            supports_fork=True,
            supports_cancel=True,
            supports_permissions=True,
            supports_subagents=True,
            supports_plan_mode=True,
            supports_acp=False,
            supports_active_steering=False,
            supports_feedback=True,
            supports_compact=True,
            supports_model_switch=True,
            supports_effort=True,
            supports_attachments=True,
            supports_questions=True,
            default_runtime="tmux",
            default_view="chat",
            slash_commands=(
                SlashCommandSpec("/compact", "压缩当前对话上下文", True),
                SlashCommandSpec("/clear", "清空对话上下文", True),
                SlashCommandSpec("/status", "查看会话与模型状态", True),
                SlashCommandSpec("/model", "查看或切换当前模型", False),
                SlashCommandSpec("/cost", "查看 Token 与费用消耗", True),
                SlashCommandSpec("/plan", "进入规划模式", False),
                SlashCommandSpec("/help", "查看可用斜杠命令", True),
            ),
            permission_modes=("default", "acceptEdits", "plan", "bypassPermissions"),
            supported_runtime_modes=("approval-required", "auto-accept-edits", "auto", "full-access"),
            reasoning_efforts=("low", "medium", "high", "max"),
            service_tiers=("default", "fast"),
            default_models=("claude-sonnet-4-5", "claude-opus-4-1", "claude-haiku-4-5"),
        )

    resume_fork_flag = "--fork-session"

    def build_resume_argv(
        self,
        *,
        session_id: str = "",
        binary: str = "",
        extra_args: Sequence[str] | None = None,
        model: str = "",
        permission_mode: str = "",
        original_argv: Sequence[str] | None = None,
    ) -> list[str]:
        """Claude resume argv preserving skip-permissions vs mapped permission-mode semantics.

        ``permission_mode="preserve"`` emits no permission flag (resume-only callers that
        inherited their permission posture from the original invocation).
        """
        sid = validate_resume_session_id(session_id)
        exe = resolve_resume_binary(binary, original_argv, self.default_binary)
        cmd = [exe]
        pm = validate_flag_value(permission_mode, "permission_mode")
        pm_low = pm.lower().replace("_", "-")
        if pm_low != RESUME_PERMISSION_MODE_PRESERVE:
            if not pm or pm_low in ("full-access", "bypasspermissions", "bypass", "yolo", "full-auto"):
                cmd.append("--dangerously-skip-permissions")
            else:
                pm_map = {
                    "approval-required": "default",
                    "suggest": "default",
                    "default": "default",
                    "auto-accept-edits": "acceptEdits",
                    "auto-edit": "acceptEdits",
                    "acceptedits": "acceptEdits",
                    "auto": "acceptEdits",
                    "plan": "plan",
                }
                cmd.extend(["--permission-mode", pm_map.get(pm_low, pm)])
        m = validate_flag_value(model, "model")
        if m:
            cmd.extend(["--model", m])
        if sid:
            cmd.extend(["--resume", sid])
        cmd.extend(clean_extra_args(extra_args))
        return cmd

    def matches_argv(self, argv: Sequence[str]) -> bool:
        idx, _cmd, base, low = unwrap_argv(argv)
        if idx < 0:
            return False
        if base in ("claude", "claude-code", "@anthropic-ai/claude-code"):
            return True
        if "/claude/versions/" in low or "/@anthropic-ai/claude-code/" in low:
            return True
        is_shell_interp = base in ("sh", "bash", "dash", "zsh", "ash", "ksh")
        if base in RUNTIME_BINS or is_shell_interp:
            for arg in argv[idx + 1:]:
                tok = str(arg or "").strip()
                if not tok or tok == "--":
                    break
                if tok.startswith("-"):
                    if is_shell_interp and "c" in tok.lstrip("-"):
                        return False
                    continue
                ab = os.path.basename(tok).lower()
                al = tok.replace("\\", "/").lower()
                if (
                    ab in ("claude", "claude-code", "@anthropic-ai/claude-code")
                    or "@anthropic-ai/claude-code" in al
                    or "/claude-code/" in al
                    or al.endswith("/claude")
                ):
                    return True
                break
        return False

    def detect_from_process(
        self,
        argv: Sequence[str],
        *,
        pid: int = 0,
        proc_root: str = "/proc",
        claude_home: str = "",
    ) -> bool:
        if self.matches_argv(argv):
            return True
        if pid > 0:
            return read_claude_pid_session_record(
                pid,
                claude_home=claude_home,
                proc_root=proc_root,
            ) is not None
        return False

    def extra_transcript_roots_from_proc(
        self,
        pids: Sequence[int],
        *,
        proc_root: str = "/proc",
        fd_targets: Sequence[str] = (),
        claude_home: str = "",
    ) -> list[str]:
        return normalize_provider_extra_roots(
            "claude",
            pids=pids,
            proc_root=proc_root,
            fd_targets=fd_targets,
            claude_home=claude_home,
        )

    def extract_cmdline_session_id(self, argv: Sequence[str]) -> str:
        if not self.matches_argv(argv) or is_noninteractive_claude_argv(argv):
            return ""
        tokens = [str(t or "") for t in argv]
        for i, tok in enumerate(tokens):
            if tok in ("--resume", "-r", "--session-id") and i + 1 < len(tokens):
                cand = tokens[i + 1].strip()
                if not cand.startswith("-") and _is_safe_session_id(cand):
                    return cand
            elif tok.startswith("--resume="):
                cand = tok.split("=", 1)[1].strip()
                if _is_safe_session_id(cand):
                    return cand
            elif tok.startswith("--session-id="):
                cand = tok.split("=", 1)[1].strip()
                if _is_safe_session_id(cand):
                    return cand
        return ""

    def match_open_fd_session(
        self,
        pids: Sequence[int],
        *,
        proc_root: str = "/proc",
        extra_roots: Sequence[str] | None = None,
        live_cwd: str = "",
        snapshot: TerminalProcessSnapshot | None = None,
        claude_home: str = "",
    ) -> ProviderBindHit | None:
        ordered_pids = list(pids)
        if not ordered_pids:
            return None
        pid_sessions: dict[int, dict[str, Any]] = {}
        for pid in ordered_pids:
            rec = read_claude_pid_session_record(pid, claude_home=claude_home, proc_root=proc_root)
            if rec is not None:
                pid_sessions[pid] = rec
        if not pid_sessions:
            return None

        eff_extra = normalize_provider_extra_roots(
            "claude",
            extra_roots,
            pids=ordered_pids,
            proc_root=proc_root,
            claude_home=claude_home,
        )
        snap_pane_id = snapshot.pane_id.strip() if snapshot and snapshot.pane_id else ""
        desc_cmds = snapshot.descendant_commands if snapshot else {}
        scored: list[tuple[tuple[int, int, int, int, int], int, dict[str, Any], str]] = []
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
            argv = desc_cmds.get(pid, ())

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
                cand = _find_claude_transcript_path(
                    psid,
                    try_cwd,
                    extra_roots=eff_extra,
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
            scored.append((rank, pid, rec, tpath))

        if not scored:
            return None
        scored.sort(key=lambda item: item[0], reverse=True)
        _, best_pid, best_rec, best_tpath = scored[0]
        psid = str(best_rec.get("sessionId") or "").strip()
        pcwd = str(best_rec.get("cwd") or "").strip()
        native_title = str(best_rec.get("name") or "").strip()
        ticks = (
            snapshot.descendant_start_ticks.get(best_pid, 0)
            if snapshot
            else 0
        ) or read_pid_start_ticks(best_pid, proc_root=proc_root)
        return ProviderBindHit(
            provider="claude",
            session_id=psid,
            transcript_path=best_tpath,
            confidence="fd",
            source="proc_session_file",
            verified=True,
            agent_pid=best_pid,
            agent_start_ticks=ticks,
            cwd=pcwd or live_cwd,
            native_title=native_title,
        )

    def bind_from_cmdline(
        self,
        agent_pids: Sequence[int],
        snapshot: TerminalProcessSnapshot,
        *,
        proc_root: str = "/proc",
        extra_roots: Sequence[str] | None = None,
        claude_home: str = "",
    ) -> ProviderBindHit | None:
        eff_extra = normalize_provider_extra_roots(
            "claude",
            extra_roots,
            pids=agent_pids,
            proc_root=proc_root,
            claude_home=claude_home,
        )
        for pid in agent_pids:
            argv = snapshot.descendant_commands.get(pid)
            if not argv or is_noninteractive_claude_argv(argv):
                continue
            sid = self.extract_cmdline_session_id(argv)
            if not sid:
                continue
            tpath = _find_claude_transcript_path(
                sid,
                snapshot.live_cwd,
                extra_roots=eff_extra,
                claude_home=claude_home,
            )
            if tpath and not is_subagent_transcript_path(tpath):
                ticks = (
                    snapshot.descendant_start_ticks.get(pid, 0)
                    or read_pid_start_ticks(pid, proc_root=proc_root)
                )
                return ProviderBindHit(
                    provider="claude",
                    session_id=sid,
                    transcript_path=tpath,
                    confidence="cmdline",
                    source="proc_cmdline",
                    verified=True,
                    agent_pid=pid,
                    agent_start_ticks=ticks,
                    cwd=snapshot.live_cwd,
                )
        return None

    def correlate_transcript(
        self,
        cwd: str,
        *,
        claimed_keys: set[str] | None = None,
        extra_roots: Sequence[str] | None = None,
        max_age_s: float = 7 * 86400.0,
        agent_start_epoch: float = 0.0,
        claude_home: str = "",
    ) -> list[TranscriptCandidate]:
        if not cwd or not isinstance(cwd, str):
            return []
        slugs = _claude_project_slugs(cwd)
        if not slugs:
            return []
        claimed = claimed_keys or set()
        eff_extra = normalize_provider_extra_roots("claude", extra_roots, claude_home=claude_home)
        roots = allowed_transcript_roots(provider="claude", extra_roots=eff_extra)
        now = time.time()
        seen_dirs: set[str] = set()
        seen_files: set[str] = set()
        out: list[TranscriptCandidate] = []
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
                            sid = name[:-6]
                            if (
                                validated in claimed
                                or f"claude:{sid}" in claimed
                                or validated in seen_files
                            ):
                                continue
                            mtime = float(st.st_mtime)
                            if max_age_s > 0 and (now - mtime) > max_age_s:
                                continue
                            seen_files.add(validated)
                            out.append(
                                TranscriptCandidate(
                                    provider="claude",
                                    session_id=sid,
                                    transcript_path=validated,
                                    mtime=mtime,
                                    created_at=float(getattr(st, "st_ctime", mtime)),
                                    cwd=cwd,
                                )
                            )
                except OSError:
                    continue
        if agent_start_epoch > 0.0:
            fresh = [c for c in out if c.mtime >= agent_start_epoch - 5.0]
            if fresh:
                out = fresh
        out.sort(key=lambda c: c.mtime, reverse=True)
        return out

    def extract_prompt_and_title(
        self,
        transcript_path: str,
        session_id: str = "",
        *,
        extra_roots: Sequence[str] | None = None,
    ) -> tuple[str, str]:
        _ = (session_id, extra_roots)
        if not transcript_path or not os.path.isfile(transcript_path):
            return "", ""
        first_prompt = ""
        queue_fallback = ""
        native_title = ""
        file_size = 0
        try:
            st = os.stat(transcript_path)
            file_size = int(st.st_size)
            with open(transcript_path, "rb") as fh:
                head = fh.read(_PROMPT_HEAD_SCAN_BYTES)
        except OSError:
            return "", ""

        for lb in head.split(b"\n"):
            if not lb.strip():
                continue
            try:
                rec = json.loads(lb.decode("utf-8", errors="replace"))
            except ValueError:
                continue
            if not isinstance(rec, dict):
                continue
            rtype = str(rec.get("type") or "")
            if rtype in ("custom-title", "ai-title"):
                tval = str(rec.get("customTitle") or rec.get("title") or "").strip()
                if tval:
                    native_title = clean_prompt_preview(tval, max_chars=120)
            elif rtype == "user":
                if rec.get("isMeta") is True or rec.get("isSidechain") is True:
                    continue
                if not first_prompt:
                    cand = _extract_claude_user_text(rec)
                    if cand:
                        first_prompt = cand
            elif rtype == "queue-operation" and not queue_fallback:
                if str(rec.get("operation") or "") == "enqueue":
                    cand = clean_prompt_preview(str(rec.get("content") or ""))
                    if cand:
                        queue_fallback = cand

        # Always scan the last 16 KiB tail in long sessions so the latest custom-title/ai-title wins.
        if file_size > _PROMPT_HEAD_SCAN_BYTES:
            tail_start = max(_PROMPT_HEAD_SCAN_BYTES, file_size - _PROMPT_TAIL_SCAN_BYTES)
            try:
                with open(transcript_path, "rb") as fh:
                    fh.seek(tail_start)
                    tail = fh.read(_PROMPT_TAIL_SCAN_BYTES)
                tail_lines = tail.split(b"\n")
                if tail_start > 0 and tail_lines:
                    tail_lines = tail_lines[1:]
                for lb in reversed(tail_lines):
                    if not lb.strip():
                        continue
                    try:
                        rec = json.loads(lb.decode("utf-8", errors="replace"))
                    except ValueError:
                        continue
                    if not isinstance(rec, dict):
                        continue
                    rtype = str(rec.get("type") or "")
                    if rtype in ("custom-title", "ai-title"):
                        tval = str(rec.get("customTitle") or rec.get("title") or "").strip()
                        if tval:
                            native_title = clean_prompt_preview(tval, max_chars=120)
                            break
            except OSError:
                pass

        return (first_prompt or queue_fallback), native_title


class CodexDriver(ProviderDriver):
    driver_id = "codex"
    default_binary = "codex"
    detect_pattern = re.compile(
        r"^(?:codex|openai-codex|ducx(?:-?max.*)?)$",
        re.IGNORECASE,
    )

    def capabilities(self) -> ProviderCapabilities:
        return ProviderCapabilities(
            id="codex",
            label="Codex",
            aliases=("openai-codex", "@openai/codex", "ducx", "ducxmax", "ducx-max"),
            supports_structured=True,
            supports_tmux=True,
            supports_native_pty=True,
            supports_handoff=True,
            supports_fork=True,
            supports_cancel=True,
            supports_permissions=True,
            supports_subagents=True,
            supports_plan_mode=True,
            supports_acp=False,
            supports_active_steering=True,
            supports_feedback=True,
            supports_compact=True,
            supports_model_switch=True,
            supports_effort=True,
            supports_attachments=True,
            supports_questions=True,
            default_runtime="tmux",
            default_view="chat",
            slash_commands=(
                SlashCommandSpec("/model", "切换模型或思考深度", False),
                SlashCommandSpec("/compact", "压缩当前对话上下文", True),
                SlashCommandSpec("/status", "查看会话、模型与配额状态", True),
                SlashCommandSpec("/diff", "查看当前工作区 Git 改动", True),
                SlashCommandSpec("/approvals", "查看或调整审批策略", False),
                SlashCommandSpec("/new", "开启新对话轮次", True),
                SlashCommandSpec("/help", "查看可用斜杠命令", True),
            ),
            permission_modes=("suggest", "auto-edit", "full-auto"),
            supported_runtime_modes=("approval-required", "auto-accept-edits", "auto", "full-access"),
            reasoning_efforts=("minimal", "low", "medium", "high", "xhigh"),
            service_tiers=("default", "fast"),
            default_models=("gpt-5.3-codex", "gpt-5.2-codex", "o3"),
        )

    def build_resume_argv(
        self,
        *,
        session_id: str = "",
        binary: str = "",
        extra_args: Sequence[str] | None = None,
        model: str = "",
        permission_mode: str = "",
        original_argv: Sequence[str] | None = None,
    ) -> list[str]:
        pm = validate_flag_value(permission_mode, "permission_mode")
        pm_low = pm.lower().replace("_", "-")
        sid = validate_resume_session_id(session_id)
        exe = resolve_resume_binary(binary, original_argv, self.default_binary)
        extras = clean_extra_args(extra_args)
        cmd = [exe]
        if sid:
            cmd.extend(["resume", sid])
        if pm and pm_low != RESUME_PERMISSION_MODE_PRESERVE:
            has_bypass = "--dangerously-bypass-approvals-and-sandbox" in extras
            has_approval = has_bypass or any(
                t in ("-a", "--ask-for-approval") or t.startswith("--ask-for-approval=")
                for t in extras
            )
            has_sandbox = has_bypass or any(
                t in ("-s", "--sandbox") or t.startswith("--sandbox=")
                for t in extras
            )
            if pm_low in ("full-access", "bypasspermissions", "bypass", "yolo", "danger-full-access"):
                if not has_bypass and not has_approval and not has_sandbox:
                    cmd.append("--dangerously-bypass-approvals-and-sandbox")
            elif pm_low in ("full-auto", "auto", "auto-accept-edits", "auto-edit", "acceptedits"):
                if not has_approval:
                    cmd.extend(["--ask-for-approval", "on-request"])
                if not has_sandbox:
                    cmd.extend(["--sandbox", "workspace-write"])
            elif pm_low in ("plan", "read-only", "readonly"):
                if not has_approval:
                    cmd.extend(["--ask-for-approval", "on-request"])
                if not has_sandbox:
                    cmd.extend(["--sandbox", "read-only"])
            elif pm_low in ("approval-required", "suggest", "default", "on-request"):
                if not has_approval:
                    cmd.extend(["--ask-for-approval", "on-request"])
            elif pm_low == "never":
                if not has_approval:
                    cmd.extend(["--ask-for-approval", "never"])
        m = validate_flag_value(model, "model")
        if m and not any(t in ("-m", "--model") or t.startswith("--model=") for t in extras):
            cmd.extend(["--model", m])
        cmd.extend(extras)
        return cmd

    def matches_argv(self, argv: Sequence[str]) -> bool:
        idx, _cmd, base, low = unwrap_argv(argv)
        if idx < 0:
            return False
        if base in ("codex", "@openai/codex", "ducx", "ducxmax", "ducx-max") or base.startswith("ducxmax"):
            return True
        if "/@openai/codex/" in low or "/codex-du/" in low:
            return True
        is_shell_interp = base in ("sh", "bash", "dash", "zsh", "ash", "ksh")
        if base in RUNTIME_BINS or is_shell_interp:
            for arg in argv[idx + 1:]:
                tok = str(arg or "").strip()
                if not tok or tok == "--":
                    break
                if tok.startswith("-"):
                    if is_shell_interp and "c" in tok.lstrip("-"):
                        return False
                    continue
                ab = os.path.basename(tok).lower()
                al = tok.replace("\\", "/").lower()
                if (
                    ab in ("codex", "@openai/codex", "ducx", "ducxmax", "ducx-max")
                    or ab.startswith("ducxmax")
                    or "@openai/codex" in al
                    or "/codex-du/" in al
                    or al.endswith("/codex")
                    or al.endswith("/ducx")
                    or al.endswith("/ducxmax")
                ):
                    return True
                break
        return False

    def extra_transcript_roots_from_proc(
        self,
        pids: Sequence[int],
        *,
        proc_root: str = "/proc",
        fd_targets: Sequence[str] = (),
        claude_home: str = "",
    ) -> list[str]:
        _ = claude_home
        return normalize_provider_extra_roots(
            "codex",
            pids=pids,
            proc_root=proc_root,
            fd_targets=fd_targets,
        )

    def extract_cmdline_session_id(self, argv: Sequence[str]) -> str:
        if not self.matches_argv(argv):
            return ""
        tokens = [str(t or "").strip() for t in argv]
        n = len(tokens)
        for i, tok in enumerate(tokens):
            if tok == "resume" and i + 1 < n:
                # `codex resume <id>` or `codex resume --model x <id>`
                j = i + 1
                while j < n:
                    cand = tokens[j]
                    if cand in ("--last", "-l", "--all") or cand.startswith("--last="):
                        break
                    if cand.startswith("-"):
                        j += 2 if (cand in ("-m", "--model", "-c", "--config") and j + 1 < n) else 1
                        continue
                    if _is_safe_session_id(cand) and cand not in ("--last", "last"):
                        return cand
                    break
            elif tok in ("--session", "--thread-id") and i + 1 < n:
                cand = tokens[i + 1]
                if not cand.startswith("-") and _is_safe_session_id(cand):
                    return cand
            elif tok.startswith("--session="):
                cand = tok.split("=", 1)[1].strip()
                if _is_safe_session_id(cand):
                    return cand
            elif tok.startswith("--thread-id="):
                cand = tok.split("=", 1)[1].strip()
                if _is_safe_session_id(cand):
                    return cand
            elif tok in ("-c", "--config") and i + 1 < n:
                kv = tokens[i + 1]
                if kv.startswith("thread_id="):
                    cand = kv.split("=", 1)[1].strip().strip("\"'")
                    if _is_safe_session_id(cand):
                        return cand
        return ""

    def match_open_fd_session(
        self,
        pids: Sequence[int],
        *,
        proc_root: str = "/proc",
        extra_roots: Sequence[str] | None = None,
        live_cwd: str = "",
        snapshot: TerminalProcessSnapshot | None = None,
        claude_home: str = "",
    ) -> ProviderBindHit | None:
        _ = claude_home
        fd_pairs = iter_proc_fd_targets(pids, proc_root=proc_root)
        fd_targets = [t for _, t in fd_pairs]
        eff_extra = normalize_provider_extra_roots(
            "codex",
            extra_roots,
            pids=pids,
            proc_root=proc_root,
            fd_targets=fd_targets,
        )
        roots = allowed_transcript_roots(provider="codex", extra_roots=eff_extra)

        # Priority 1: open `thread-writer-locks/<uuid>.lock` FD (held even when rollout JSONL is closed!)
        # Rank ALL non-subagent lock hits by (cwd_match, not archived, bool(tpath), mtime).
        lock_hits: list[tuple[tuple[int, int, int, float], ProviderBindHit]] = []
        seen_locks: set[tuple[str, str]] = set()
        for pid, target in fd_pairs:
            t_norm = target.replace("\\", "/")
            m_lock = _CODEX_LOCK_RE.match(t_norm)
            if not m_lock:
                continue
            codex_home = m_lock.group(1)
            tid = m_lock.group(2)
            if not _is_safe_session_id(tid):
                continue
            lkey = (os.path.realpath(codex_home), tid)
            if lkey in seen_locks:
                continue
            seen_locks.add(lkey)
            row = _query_codex_thread_by_id(codex_home, tid)
            if row is not None and str(row.get("attached_thread_parent_id") or "").strip():
                continue  # subagent thread
            sess_root = os.path.join(codex_home, "sessions")
            local_extra = _dedupe_paths([*eff_extra, sess_root])
            local_roots = allowed_transcript_roots(provider="codex", extra_roots=local_extra)
            tpath = ""
            if row is not None and str(row.get("rollout_path") or "").strip():
                rp = str(row["rollout_path"]).strip()
                try:
                    cand = validate_transcript_path(rp, provider="codex", extra_roots=local_extra)
                    if os.path.isfile(cand):
                        tpath = cand
                except ValueError:
                    tpath = ""
            if not tpath:
                found = _find_codex_session(local_roots, tid)
                if found:
                    try:
                        tpath = validate_transcript_path(found, provider="codex", extra_roots=local_extra)
                    except ValueError:
                        tpath = ""
            native_title = ""
            first_prompt = ""
            row_cwd = live_cwd
            cwd_match = 0
            not_archived = 1
            mtime = 0.0
            if row is not None:
                raw_rcwd = str(row.get("cwd") or "").strip()
                row_cwd = raw_rcwd or live_cwd
                if _cwd_equals(raw_rcwd, live_cwd):
                    cwd_match = 1
                if row.get("archived"):
                    not_archived = 0
                native_title = clean_prompt_preview(
                    str(row.get("title") or row.get("name") or ""),
                    max_chars=120,
                )
                first_prompt = clean_prompt_preview(str(row.get("first_user_message") or ""))
                try:
                    upd = float(row.get("updated_at") or row.get("created_at") or 0.0)
                    mtime = upd / 1000.0 if upd > 1e12 else upd
                except (TypeError, ValueError):
                    mtime = 0.0
            if tpath:
                try:
                    mtime = max(mtime, float(os.stat(tpath).st_mtime))
                except OSError:
                    pass
            if not native_title:
                native_title = _query_codex_session_index_title(codex_home, tid)
            ticks = (
                snapshot.descendant_start_ticks.get(pid, 0)
                if snapshot
                else 0
            ) or read_pid_start_ticks(pid, proc_root=proc_root)
            hit = ProviderBindHit(
                provider="codex",
                session_id=tid,
                transcript_path=tpath,
                confidence="fd",
                source="proc_fd",
                verified=True,
                agent_pid=pid,
                agent_start_ticks=ticks,
                cwd=row_cwd,
                native_title=native_title,
                first_prompt=first_prompt,
            )
            lock_hits.append(((cwd_match, not_archived, 1 if tpath else 0, mtime), hit))

        if lock_hits:
            lock_hits.sort(key=lambda item: item[0], reverse=True)
            return lock_hits[0][1]

        # Priority 2: open `sessions/.../rollout-*.jsonl` FD
        candidates: list[tuple[float, int, str]] = []
        seen: set[str] = set()
        for pid, target in fd_pairs:
            if not target.lower().endswith(".jsonl"):
                continue
            try:
                validated = validate_transcript_path(target, provider="codex", extra_roots=eff_extra)
            except ValueError:
                continue
            if validated in seen or not os.path.isfile(validated):
                continue
            seen.add(validated)
            try:
                mtime = float(os.stat(validated).st_mtime)
            except OSError:
                mtime = 0.0
            candidates.append((mtime, pid, validated))

        if not candidates:
            return None
        candidates.sort(key=lambda x: x[0], reverse=True)
        _, best_pid, best_path = candidates[0]
        sid = _extract_codex_session_id_from_file(best_path)
        first_prompt, native_title = self.extract_prompt_and_title(
            best_path,
            session_id=sid,
            extra_roots=eff_extra,
        )
        ticks = (
            snapshot.descendant_start_ticks.get(best_pid, 0)
            if snapshot
            else 0
        ) or read_pid_start_ticks(best_pid, proc_root=proc_root)
        return ProviderBindHit(
            provider="codex",
            session_id=sid,
            transcript_path=best_path,
            confidence="fd",
            source="proc_fd",
            verified=True,
            agent_pid=best_pid,
            agent_start_ticks=ticks,
            cwd=live_cwd,
            native_title=native_title,
            first_prompt=first_prompt,
        )

    def bind_from_cmdline(
        self,
        agent_pids: Sequence[int],
        snapshot: TerminalProcessSnapshot,
        *,
        proc_root: str = "/proc",
        extra_roots: Sequence[str] | None = None,
        claude_home: str = "",
    ) -> ProviderBindHit | None:
        _ = claude_home
        eff_extra = normalize_provider_extra_roots(
            "codex", extra_roots, pids=agent_pids, proc_root=proc_root
        )
        roots = allowed_transcript_roots(provider="codex", extra_roots=eff_extra)
        homes = _codex_home_dirs(
            pids=agent_pids, proc_root=proc_root, extra_roots=extra_roots, for_sqlite=True
        )
        for pid in agent_pids:
            argv = snapshot.descendant_commands.get(pid)
            if not argv:
                continue
            sid = self.extract_cmdline_session_id(argv)
            if not sid:
                continue
            tpath = ""
            native_title = ""
            first_prompt = ""
            for chome in homes:
                row = _query_codex_thread_by_id(chome, sid)
                if row is None:
                    continue
                if str(row.get("attached_thread_parent_id") or "").strip():
                    continue
                rp = str(row.get("rollout_path") or "").strip()
                if rp:
                    try:
                        cand = validate_transcript_path(
                            rp,
                            provider="codex",
                            extra_roots=[*eff_extra, os.path.join(chome, "sessions")],
                        )
                        if os.path.isfile(cand):
                            tpath = cand
                    except ValueError:
                        pass
                native_title = clean_prompt_preview(
                    str(row.get("title") or row.get("name") or ""),
                    max_chars=120,
                )
                first_prompt = clean_prompt_preview(str(row.get("first_user_message") or ""))
                if tpath:
                    break
            if not tpath:
                found = _find_codex_session(roots, sid)
                if found:
                    try:
                        tpath = validate_transcript_path(found, provider="codex", extra_roots=eff_extra)
                    except ValueError:
                        tpath = ""
            if tpath:
                ticks = (
                    snapshot.descendant_start_ticks.get(pid, 0)
                    or read_pid_start_ticks(pid, proc_root=proc_root)
                )
                return ProviderBindHit(
                    provider="codex",
                    session_id=sid,
                    transcript_path=tpath,
                    confidence="cmdline",
                    source="proc_cmdline",
                    verified=True,
                    agent_pid=pid,
                    agent_start_ticks=ticks,
                    cwd=snapshot.live_cwd,
                    native_title=native_title,
                    first_prompt=first_prompt,
                )
        return None

    def correlate_transcript(
        self,
        cwd: str,
        *,
        claimed_keys: set[str] | None = None,
        extra_roots: Sequence[str] | None = None,
        max_age_s: float = 7 * 86400.0,
        agent_start_epoch: float = 0.0,
        claude_home: str = "",
    ) -> list[TranscriptCandidate]:
        _ = claude_home
        if not cwd or not isinstance(cwd, str):
            return []
        claimed = claimed_keys or set()
        eff_extra = normalize_provider_extra_roots("codex", extra_roots)
        homes = _codex_home_dirs(extra_roots=extra_roots, for_sqlite=True)
        now = time.time()
        norm_cwd = cwd.rstrip("/") or "/"
        real_cwd = os.path.realpath(cwd).rstrip("/") or "/"
        cwd_set = {norm_cwd, real_cwd}
        seen_ids: set[str] = set()
        out: list[TranscriptCandidate] = []

        for chome in homes:
            db_path = os.path.join(chome, "state_5.sqlite")
            conn = _open_sqlite_ro(db_path)
            if conn is None:
                continue
            try:
                cols = _table_columns(conn, "threads")
                if not {"id", "cwd"}.issubset(cols):
                    continue
                wanted = [
                    c
                    for c in (
                        "id",
                        "rollout_path",
                        "cwd",
                        "title",
                        "name",
                        "first_user_message",
                        "attached_thread_parent_id",
                        "created_at",
                        "updated_at",
                        "archived",
                    )
                    if c in cols
                ]
                where = ["cwd IN (" + ",".join("?" for _ in cwd_set) + ")"]
                if "archived" in cols:
                    where.append("(archived IS NULL OR archived = 0)")
                if "attached_thread_parent_id" in cols:
                    where.append("(attached_thread_parent_id IS NULL OR attached_thread_parent_id = '')")
                order_col = "updated_at" if "updated_at" in cols else "created_at" if "created_at" in cols else "rowid"
                sql = (
                    f"SELECT {', '.join(wanted)} FROM threads "
                    f"WHERE {' AND '.join(where)} ORDER BY {order_col} DESC LIMIT 16"
                )
                rows = conn.execute(sql, tuple(cwd_set)).fetchall()
                local_extra = _dedupe_paths([*eff_extra, os.path.join(chome, "sessions")])
                for row in rows:
                    tid = str(row["id"] or "").strip()
                    if not _is_safe_session_id(tid) or tid in seen_ids:
                        continue
                    if f"codex:{tid}" in claimed:
                        continue
                    rp = str(row["rollout_path"] or "").strip() if "rollout_path" in wanted else ""
                    tpath = ""
                    if rp:
                        try:
                            cand = validate_transcript_path(rp, provider="codex", extra_roots=local_extra)
                            if os.path.isfile(cand):
                                tpath = cand
                        except ValueError:
                            tpath = ""
                    if not tpath:
                        continue
                    if tpath in claimed:
                        continue
                    upd = _safe_float(row["updated_at"]) if "updated_at" in wanted else 0.0
                    crt = _safe_float(row["created_at"], upd) if "created_at" in wanted else upd
                    if upd > 1e12:
                        upd /= 1000.0
                    if crt > 1e12:
                        crt /= 1000.0
                    if upd <= 0.0 and tpath:
                        try:
                            upd = float(os.stat(tpath).st_mtime)
                        except OSError:
                            upd = 0.0
                    if max_age_s > 0 and upd > 0.0 and (now - upd) > max_age_s:
                        continue
                    seen_ids.add(tid)
                    native_title = clean_prompt_preview(
                        str(
                            (row["title"] if "title" in wanted else "")
                            or (row["name"] if "name" in wanted else "")
                            or ""
                        ),
                        max_chars=120,
                    )
                    first_prompt = clean_prompt_preview(
                        str(row["first_user_message"] if "first_user_message" in wanted else "") or ""
                    )
                    out.append(
                        TranscriptCandidate(
                            provider="codex",
                            session_id=tid,
                            transcript_path=tpath,
                            mtime=upd,
                            created_at=crt,
                            cwd=str(row["cwd"] or cwd),
                            native_title=native_title,
                            first_prompt=first_prompt,
                        )
                    )
            except sqlite3.Error:
                continue
            finally:
                conn.close()

        if agent_start_epoch > 0.0:
            fresh = [
                c
                for c in out
                if (c.created_at >= agent_start_epoch - 5.0 if c.created_at > 0.0 else c.mtime >= agent_start_epoch - 5.0)
            ]
            if fresh:
                out = fresh
        out.sort(key=lambda c: c.mtime, reverse=True)
        return out

    def extract_prompt_and_title(
        self,
        transcript_path: str,
        session_id: str = "",
        *,
        extra_roots: Sequence[str] | None = None,
    ) -> tuple[str, str]:
        first_prompt = ""
        native_title = ""
        sid = session_id.strip()
        if not sid and transcript_path and os.path.isfile(transcript_path):
            sid = _extract_codex_session_id_from_file(transcript_path)

        # Fast O(1): state_5.sqlite + session_index.jsonl
        if sid:
            for chome in _codex_home_dirs(
                extra_roots=extra_roots,
                transcript_path=transcript_path,
                for_sqlite=True,
            ):
                row = _query_codex_thread_by_id(chome, sid)
                if row is not None:
                    if not first_prompt:
                        first_prompt = clean_prompt_preview(str(row.get("first_user_message") or ""))
                    if not native_title:
                        native_title = clean_prompt_preview(
                            str(row.get("title") or row.get("name") or ""),
                            max_chars=120,
                        )
                if not native_title:
                    native_title = _query_codex_session_index_title(chome, sid)
                if first_prompt and native_title:
                    break

        # Fallback head-scan of rollout JSONL: strictly prefer event_msg.user_message
        if not first_prompt and transcript_path and os.path.isfile(transcript_path):
            resp_fallback = ""
            try:
                with open(transcript_path, "rb") as fh:
                    head = fh.read(_PROMPT_HEAD_SCAN_BYTES)
                for lb in head.split(b"\n"):
                    if not lb.strip():
                        continue
                    try:
                        rec = json.loads(lb.decode("utf-8", errors="replace"))
                    except ValueError:
                        continue
                    if not isinstance(rec, dict):
                        continue
                    rtype = str(rec.get("type") or "")
                    payload = rec.get("payload")
                    if rtype == "event_msg" and isinstance(payload, dict):
                        if str(payload.get("type") or "") == "user_message":
                            cand = clean_prompt_preview(str(payload.get("message") or ""))
                            if cand:
                                first_prompt = cand
                                break
                    elif rtype == "response_item" and isinstance(payload, dict) and not resp_fallback:
                        if str(payload.get("role") or "") == "user":
                            content = payload.get("content")
                            texts: list[str] = []
                            if isinstance(content, str):
                                texts.append(content)
                            elif isinstance(content, list):
                                for blk in content:
                                    if isinstance(blk, dict) and isinstance(blk.get("text"), str):
                                        texts.append(blk["text"])
                            joined = "\n".join(texts)
                            if "AGENTS.md" not in joined and "<environment_context>" not in joined:
                                cand = clean_prompt_preview(joined)
                                if cand:
                                    resp_fallback = cand
            except OSError:
                pass
            if not first_prompt and resp_fallback:
                first_prompt = resp_fallback

        return first_prompt, native_title


class AgyDriver(ProviderDriver):
    driver_id = "agy"
    default_binary = "agy"
    detect_pattern = re.compile(r"^(?:agy|antigravity(?:-cli)?)$", re.IGNORECASE)

    def capabilities(self) -> ProviderCapabilities:
        return ProviderCapabilities(
            id="agy",
            label="Antigravity",
            aliases=("antigravity", "antigravity-cli"),
            supports_structured=True,
            supports_tmux=True,
            supports_native_pty=True,
            supports_handoff=True,
            supports_fork=True,
            supports_cancel=True,
            supports_permissions=True,
            supports_subagents=True,
            supports_plan_mode=True,
            supports_acp=True,
            supports_active_steering=False,
            supports_feedback=True,
            supports_compact=True,
            supports_model_switch=True,
            supports_effort=False,
            supports_attachments=True,
            supports_questions=True,
            default_runtime="tmux",
            default_view="chat",
            slash_commands=(
                SlashCommandSpec("/plan", "先制定详细步骤方案再执行", False),
                SlashCommandSpec("/compact", "压缩当前对话上下文", True),
                SlashCommandSpec("/goal", "开启持久目标模式直到完全达成", False),
                SlashCommandSpec("/grill-me", "通过交互式追问对齐设计决策", False),
                SlashCommandSpec("/boost", "深度思考、多视角与严格校验", False),
                SlashCommandSpec("/swarm", "拉起多 Agent 协作群组", False),
                SlashCommandSpec("/learn", "沉淀本次经验到持久化记忆", True),
                SlashCommandSpec("/schedule", "设置定时任务或单次提醒", False),
            ),
            permission_modes=("default", "acceptEdits", "plan", "yolo"),
            supported_runtime_modes=("approval-required", "auto-accept-edits", "auto", "full-access"),
        )

    def build_resume_argv(
        self,
        *,
        session_id: str = "",
        binary: str = "",
        extra_args: Sequence[str] | None = None,
        model: str = "",
        permission_mode: str = "",
        original_argv: Sequence[str] | None = None,
    ) -> list[str]:
        m = validate_flag_value(model, "model")
        pm = validate_flag_value(permission_mode, "permission_mode")
        pm_low = pm.lower().replace("_", "-")
        sid = validate_resume_session_id(session_id)
        exe = resolve_resume_binary(binary, original_argv, self.default_binary)
        extras = clean_extra_args(extra_args)
        cmd = [exe]
        if pm and pm_low != RESUME_PERMISSION_MODE_PRESERVE:
            has_mode = any(
                t in ("--mode", "--dangerously-skip-permissions") or t.startswith("--mode=")
                for t in extras
            )
            if not has_mode:
                if pm_low in ("full-access", "bypasspermissions", "bypass", "yolo", "full-auto"):
                    cmd.append("--dangerously-skip-permissions")
                elif pm_low in ("auto-accept-edits", "auto-edit", "acceptedits", "accept-edits"):
                    cmd.extend(["--mode", "accept-edits"])
                elif pm_low == "auto":
                    cmd.extend(["--mode", "auto"])
                elif pm_low == "plan":
                    cmd.extend(["--mode", "plan"])
        if m and not any(t == "--model" or t.startswith("--model=") for t in extras):
            cmd.extend(["--model", m])
        if sid:
            cmd.extend(["--resume", sid])
        cmd.extend(extras)
        return cmd

    def matches_argv(self, argv: Sequence[str]) -> bool:
        idx, _cmd, base, low = unwrap_argv(argv)
        if idx < 0:
            return False
        if base in ("agy", "antigravity", "antigravity-cli"):
            return True
        if "/antigravity-cli/" in low or "/antigravity/" in low:
            return True
        is_shell_interp = base in ("sh", "bash", "dash", "zsh", "ash", "ksh")
        if base in RUNTIME_BINS or is_shell_interp:
            for arg in argv[idx + 1:]:
                tok = str(arg or "").strip()
                if not tok or tok == "--":
                    break
                if tok.startswith("-"):
                    if is_shell_interp and "c" in tok.lstrip("-"):
                        return False
                    continue
                ab = os.path.basename(tok).lower()
                al = tok.replace("\\", "/").lower()
                if (
                    ab in ("agy", "antigravity", "antigravity-cli")
                    or "antigravity-cli" in al
                    or "/antigravity/" in al
                    or al.endswith("/agy")
                ):
                    return True
                break
        return False

    def extra_transcript_roots_from_proc(
        self,
        pids: Sequence[int],
        *,
        proc_root: str = "/proc",
        fd_targets: Sequence[str] = (),
        claude_home: str = "",
    ) -> list[str]:
        _ = claude_home
        return normalize_provider_extra_roots(
            "agy",
            pids=pids,
            proc_root=proc_root,
            fd_targets=fd_targets,
        )

    def extract_cmdline_session_id(self, argv: Sequence[str]) -> str:
        if not self.matches_argv(argv) or _is_agy_remote_control_serve(argv):
            return ""
        tokens = [str(t or "").strip() for t in argv]
        n = len(tokens)
        for i, tok in enumerate(tokens):
            if tok in ("--resume", "-r", "--conversation") and i + 1 < n:
                cand = tokens[i + 1]
                if not cand.startswith("-") and _is_safe_session_id(cand):
                    return cand
            elif tok.startswith("--resume="):
                cand = tok.split("=", 1)[1].strip()
                if _is_safe_session_id(cand):
                    return cand
            elif tok.startswith("--conversation="):
                cand = tok.split("=", 1)[1].strip()
                if _is_safe_session_id(cand):
                    return cand
        return ""

    def match_open_fd_session(
        self,
        pids: Sequence[int],
        *,
        proc_root: str = "/proc",
        extra_roots: Sequence[str] | None = None,
        live_cwd: str = "",
        snapshot: TerminalProcessSnapshot | None = None,
        claude_home: str = "",
    ) -> ProviderBindHit | None:
        _ = claude_home
        desc_cmds = snapshot.descendant_commands if snapshot else {}
        interactive_pids = [
            p for p in pids if not _is_agy_remote_control_serve(desc_cmds.get(p, ()))
        ]
        scan_pids = interactive_pids or list(pids)
        fd_pairs = iter_proc_fd_targets(scan_pids, proc_root=proc_root)
        fd_targets = [t for _, t in fd_pairs]
        eff_extra = normalize_provider_extra_roots(
            "agy",
            extra_roots,
            pids=scan_pids,
            proc_root=proc_root,
            fd_targets=fd_targets,
        )

        # Priority 1: AUTHORITATIVE `<agy_home>/presence/<MAIN_CONV_ID>.lock` open FD!
        # Held open throughout interactive `agy` lifetime even when idle or running subagents.
        presence_hits: list[tuple[tuple[int, int, float], ProviderBindHit]] = []
        seen_presence: set[tuple[str, str]] = set()
        for pid, target in fd_pairs:
            t_norm = target.replace("\\", "/")
            m = _AGY_PRESENCE_LOCK_RE.match(t_norm)
            if m is None and extra_roots:
                m_gen = _AGY_GENERIC_PRESENCE_LOCK_RE.match(t_norm)
                if m_gen is not None and _agy_home_under_extra_roots(m_gen.group(1), extra_roots):
                    m = m_gen
            if m is None:
                continue
            agy_home = m.group(1)
            conv_id = m.group(2)
            if not _is_safe_session_id(conv_id):
                continue
            key = (os.path.realpath(agy_home), conv_id)
            if key in seen_presence:
                continue
            seen_presence.add(key)

            summary = query_agy_conversation_summary(agy_home, conv_id)
            if _is_agy_summary_subagent(summary):
                continue

            brain_root = os.path.join(agy_home, "brain")
            local_extra = _dedupe_paths([brain_root, *eff_extra])
            tp = ""
            log_dir = os.path.join(brain_root, conv_id, ".system_generated", "logs")
            for fname in ("transcript_full.jsonl", "transcript.jsonl"):
                cand = os.path.join(log_dir, fname)
                if os.path.isfile(cand):
                    try:
                        tp = validate_transcript_path(cand, provider="agy", extra_roots=local_extra)
                        break
                    except ValueError:
                        continue
            if not tp:
                tp = resolve_provider_transcript("agy", session_id=conv_id, extra_roots=local_extra) or ""
            if tp and is_agy_subagent_transcript(tp):
                continue

            native_title = ""
            preview = ""
            cwd_match = 0
            if summary is not None:
                native_title = clean_prompt_preview(str(summary.get("title") or ""), max_chars=120)
                preview = clean_prompt_preview(str(summary.get("preview") or ""))
                if _agy_workspace_matches_cwd(summary.get("workspace_uris"), live_cwd):
                    cwd_match = 1
            first_prompt = ""
            if tp:
                fp, nt = self.extract_prompt_and_title(tp, session_id=conv_id, extra_roots=local_extra)
                first_prompt = fp or preview
                native_title = native_title or nt
            else:
                first_prompt = preview

            mtime = 0.0
            if tp:
                try:
                    mtime = float(os.stat(tp).st_mtime)
                except OSError:
                    mtime = 0.0

            ticks = (
                snapshot.descendant_start_ticks.get(pid, 0)
                if snapshot
                else 0
            ) or read_pid_start_ticks(pid, proc_root=proc_root)
            hit = ProviderBindHit(
                provider="agy",
                session_id=conv_id,
                transcript_path=tp,
                confidence="fd",
                source="proc_fd",
                verified=True,
                agent_pid=pid,
                agent_start_ticks=ticks,
                cwd=live_cwd,
                native_title=native_title,
                first_prompt=first_prompt,
            )
            presence_hits.append(((cwd_match, 1 if tp else 0, mtime), hit))

        if presence_hits:
            presence_hits.sort(key=lambda item: item[0], reverse=True)
            return presence_hits[0][1]

        # Priority 2: fallback to open `conversations/<conv_id>.db` or `brain/<conv_id>/...` FDs
        open_cids: list[tuple[int, str, str]] = []
        seen_cids: set[str] = set()
        direct_paths: dict[str, str] = {}
        for pid, target in fd_pairs:
            t_norm = target.replace("\\", "/")
            cid = ""
            agy_home = ""
            m_b = _AGY_BRAIN_RE.search(t_norm)
            if m_b and _is_safe_session_id(m_b.group(1)):
                cid = m_b.group(1)
                idx_b = t_norm.rfind("/brain/")
                if idx_b > 0:
                    agy_home = t_norm[:idx_b]
            else:
                m_c = _AGY_CONV_DB_RE.search(t_norm)
                if m_c and _is_safe_session_id(m_c.group(1)):
                    cid = m_c.group(1)
                    idx_c = t_norm.rfind("/conversations/")
                    if idx_c > 0:
                        agy_home = t_norm[:idx_c]
            if not cid and extra_roots:
                real_p = os.path.realpath(os.path.expanduser(target))
                for r in extra_roots:
                    if not r:
                        continue
                    real_r = os.path.realpath(os.path.expanduser(r))
                    try:
                        rel = os.path.relpath(real_p, real_r)
                    except ValueError:
                        continue
                    if rel.startswith(".."):
                        continue
                    parts = rel.replace("\\", "/").split("/")
                    if len(parts) >= 2 and _is_safe_session_id(parts[0]):
                        cid = parts[0]
                        if os.path.basename(real_r) == "brain":
                            agy_home = os.path.dirname(real_r)
                        break
            if not cid:
                continue
            if cid not in seen_cids:
                seen_cids.add(cid)
                open_cids.append((pid, cid, agy_home))
            if t_norm.lower().endswith(".jsonl"):
                prev = direct_paths.get(cid, "")
                if not prev or os.path.basename(t_norm) == "transcript_full.jsonl":
                    direct_paths[cid] = target

        fd_candidates: list[tuple[tuple[int, int, int, float], ProviderBindHit]] = []
        for pid, cid, agy_home in open_cids:
            summary = query_agy_conversation_summary(agy_home, cid) if agy_home else None
            if _is_agy_summary_subagent(summary):
                continue
            local_extra = _dedupe_paths([*eff_extra, os.path.join(agy_home, "brain")] if agy_home else eff_extra)
            tp = resolve_provider_transcript("agy", session_id=cid, extra_roots=local_extra) or ""
            if not tp and cid in direct_paths:
                tp = (
                    resolve_provider_transcript(
                        "agy",
                        transcript_path=direct_paths[cid],
                        extra_roots=local_extra,
                    )
                    or ""
                )
            if not tp or not os.path.isfile(tp) or is_agy_subagent_transcript(tp):
                continue
            try:
                st = os.stat(tp)
                size = st.st_size
                mtime = float(st.st_mtime)
            except OSError:
                continue
            cwd_match = 0
            if summary is not None and _agy_workspace_matches_cwd(summary.get("workspace_uris"), live_cwd):
                cwd_match = 1
            elif live_cwd:
                try:
                    with open(tp, "r", encoding="utf-8", errors="replace") as fh:
                        if live_cwd in fh.read(8192):
                            cwd_match = 1
                except OSError:
                    pass
            fp, nt = self.extract_prompt_and_title(tp, session_id=cid, extra_roots=local_extra)
            if summary is not None:
                nt = clean_prompt_preview(str(summary.get("title") or ""), max_chars=120) or nt
                fp = fp or clean_prompt_preview(str(summary.get("preview") or ""))
            ticks = (
                snapshot.descendant_start_ticks.get(pid, 0)
                if snapshot
                else 0
            ) or read_pid_start_ticks(pid, proc_root=proc_root)
            hit = ProviderBindHit(
                provider="agy",
                session_id=cid,
                transcript_path=tp,
                confidence="fd",
                source="proc_fd",
                verified=True,
                agent_pid=pid,
                agent_start_ticks=ticks,
                cwd=live_cwd,
                native_title=nt,
                first_prompt=fp,
            )
            fd_candidates.append(((1, cwd_match, 1 if size > 0 else 0, mtime), hit))

        if fd_candidates:
            fd_candidates.sort(key=lambda item: item[0], reverse=True)
            return fd_candidates[0][1]
        return None

    def bind_from_cmdline(
        self,
        agent_pids: Sequence[int],
        snapshot: TerminalProcessSnapshot,
        *,
        proc_root: str = "/proc",
        extra_roots: Sequence[str] | None = None,
        claude_home: str = "",
    ) -> ProviderBindHit | None:
        _ = claude_home
        eff_extra = normalize_provider_extra_roots(
            "agy", extra_roots, pids=agent_pids, proc_root=proc_root
        )
        for pid in agent_pids:
            argv = snapshot.descendant_commands.get(pid)
            if not argv:
                continue
            cid = self.extract_cmdline_session_id(argv)
            if not cid:
                continue
            tp = resolve_provider_transcript("agy", session_id=cid, extra_roots=eff_extra) or ""
            if not tp or is_agy_subagent_transcript(tp):
                continue
            fp, nt = self.extract_prompt_and_title(tp, session_id=cid, extra_roots=eff_extra)
            ticks = (
                snapshot.descendant_start_ticks.get(pid, 0)
                or read_pid_start_ticks(pid, proc_root=proc_root)
            )
            return ProviderBindHit(
                provider="agy",
                session_id=cid,
                transcript_path=tp,
                confidence="cmdline",
                source="proc_cmdline",
                verified=True,
                agent_pid=pid,
                agent_start_ticks=ticks,
                cwd=snapshot.live_cwd,
                native_title=nt,
                first_prompt=fp,
            )
        return None

    def correlate_transcript(
        self,
        cwd: str,
        *,
        claimed_keys: set[str] | None = None,
        extra_roots: Sequence[str] | None = None,
        max_age_s: float = 7 * 86400.0,
        agent_start_epoch: float = 0.0,
        claude_home: str = "",
    ) -> list[TranscriptCandidate]:
        _ = claude_home
        if not cwd or not isinstance(cwd, str):
            return []
        claimed = claimed_keys or set()
        eff_extra = normalize_provider_extra_roots("agy", extra_roots)
        homes = _agy_home_dirs(extra_roots=extra_roots, for_sqlite=True)
        now = time.time()
        seen_cids: set[str] = set()
        out: list[TranscriptCandidate] = []

        for ahome in homes:
            db_path = os.path.join(ahome, "conversation_summaries.db")
            conn = _open_sqlite_ro(db_path)
            if conn is None:
                continue
            try:
                cols = _table_columns(conn, "conversation_summaries")
                if "conversation_id" not in cols or "workspace_uris" not in cols:
                    continue
                wanted = [
                    c
                    for c in (
                        "conversation_id",
                        "title",
                        "preview",
                        "parent_conversation_id",
                        "nesting_depth",
                        "workspace_uris",
                        "killed",
                        "created_at",
                        "updated_at",
                        "last_modified",
                    )
                    if c in cols
                ]
                where: list[str] = []
                if "parent_conversation_id" in cols:
                    where.append("(parent_conversation_id IS NULL OR parent_conversation_id = '')")
                if "nesting_depth" in cols:
                    where.append("(nesting_depth IS NULL OR nesting_depth = 0)")
                if "killed" in cols:
                    where.append("(killed IS NULL OR killed = 0)")
                order_col = (
                    "updated_at"
                    if "updated_at" in cols
                    else "last_modified"
                    if "last_modified" in cols
                    else "rowid"
                )
                where_params: list[Any] = []
                if "workspace_uris" in cols and cwd:
                    norm_raw = cwd.rstrip("/") or "/"
                    norm_real = os.path.realpath(os.path.expanduser(norm_raw)).rstrip("/") or "/"
                    like_clauses: list[str] = []
                    for cp in _dedupe_paths([norm_raw, norm_real]):
                        like_clauses.append("workspace_uris LIKE ?")
                        where_params.append(f"%{quote(cp, safe='/')}%")
                        if cp != quote(cp, safe="/"):
                            like_clauses.append("workspace_uris LIKE ?")
                            where_params.append(f"%{cp}%")
                    if like_clauses:
                        where.append("(" + " OR ".join(like_clauses) + ")")
                where_clause = f"WHERE {' AND '.join(where)}" if where else ""
                sql = (
                    f"SELECT {', '.join(wanted)} FROM conversation_summaries "
                    f"{where_clause} ORDER BY {order_col} DESC LIMIT 64"
                )
                rows = conn.execute(sql, tuple(where_params)).fetchall()
                local_extra = _dedupe_paths([*eff_extra, os.path.join(ahome, "brain")])
                for row in rows:
                    cid = str(row["conversation_id"] or "").strip()
                    if not _is_safe_session_id(cid) or cid in seen_cids:
                        continue
                    if f"agy:{cid}" in claimed:
                        continue
                    if not _agy_workspace_matches_cwd(row["workspace_uris"], cwd):
                        continue
                    tp = resolve_provider_transcript("agy", session_id=cid, extra_roots=local_extra) or ""
                    if not tp or not os.path.isfile(tp):
                        continue
                    if tp in claimed or is_agy_subagent_transcript(tp):
                        continue
                    mtime = 0.0
                    if tp:
                        try:
                            mtime = float(os.stat(tp).st_mtime)
                        except OSError:
                            mtime = 0.0
                    for tcol in ("updated_at", "last_modified", "created_at"):
                        if mtime <= 0.0 and tcol in wanted and row[tcol]:
                            val = _safe_float(row[tcol])
                            if val > 0.0:
                                mtime = val / 1000.0 if val > 1e12 else val
                    crt = 0.0
                    if "created_at" in wanted and row["created_at"]:
                        val = _safe_float(row["created_at"])
                        if val > 0.0:
                            crt = val / 1000.0 if val > 1e12 else val
                    if crt <= 0.0:
                        crt = mtime
                    if max_age_s > 0 and mtime > 0.0 and (now - mtime) > max_age_s:
                        continue
                    seen_cids.add(cid)
                    nt = clean_prompt_preview(str(row["title"] if "title" in wanted else "") or "", max_chars=120)
                    pv = clean_prompt_preview(str(row["preview"] if "preview" in wanted else "") or "")
                    out.append(
                        TranscriptCandidate(
                            provider="agy",
                            session_id=cid,
                            transcript_path=tp,
                            mtime=mtime,
                            created_at=crt,
                            cwd=cwd,
                            native_title=nt,
                            first_prompt=pv,
                        )
                    )
            except sqlite3.Error:
                continue
            finally:
                conn.close()

        if agent_start_epoch > 0.0:
            fresh = [
                c
                for c in out
                if (c.created_at >= agent_start_epoch - 5.0 if c.created_at > 0.0 else c.mtime >= agent_start_epoch - 5.0)
            ]
            if fresh:
                out = fresh
        out.sort(key=lambda c: c.mtime, reverse=True)
        return out

    def extract_prompt_and_title(
        self,
        transcript_path: str,
        session_id: str = "",
        *,
        extra_roots: Sequence[str] | None = None,
    ) -> tuple[str, str]:
        native_title = ""
        summary_preview = ""
        cid = session_id.strip()
        if not cid and transcript_path:
            m = _AGY_BRAIN_RE.search(transcript_path.replace("\\", "/"))
            if m:
                cid = m.group(1)

        if cid:
            for ahome in _agy_home_dirs(
                extra_roots=extra_roots,
                transcript_path=transcript_path,
                for_sqlite=True,
            ):
                summary = query_agy_conversation_summary(ahome, cid)
                if summary is not None:
                    native_title = clean_prompt_preview(str(summary.get("title") or ""), max_chars=120)
                    summary_preview = clean_prompt_preview(str(summary.get("preview") or ""))
                    if native_title or summary_preview:
                        break

        first_prompt = ""
        # Prefer compact sibling `transcript.jsonl` for fast 32 KiB head scan.
        scan_path = ""
        if transcript_path:
            if os.path.basename(transcript_path) == "transcript_full.jsonl":
                compact = os.path.join(os.path.dirname(transcript_path), "transcript.jsonl")
                if os.path.isfile(compact):
                    scan_path = compact
            if not scan_path and os.path.isfile(transcript_path):
                scan_path = transcript_path

        if scan_path:
            fallback_user = ""
            try:
                with open(scan_path, "rb") as fh:
                    head = fh.read(_AGY_PROMPT_HEAD_BYTES)
                for lb in head.split(b"\n"):
                    if not lb.strip():
                        continue
                    try:
                        rec = json.loads(lb.decode("utf-8", errors="replace"))
                    except ValueError:
                        continue
                    if not isinstance(rec, dict):
                        continue
                    rtype = str(rec.get("type") or "").upper()
                    if rtype != "USER_INPUT":
                        continue
                    raw_content = rec.get("content")
                    if not isinstance(raw_content, str):
                        raw_content = str(rec.get("text") or rec.get("user_input") or "")
                    cand = clean_prompt_preview(raw_content)
                    if not cand:
                        continue
                    source = str(rec.get("source") or "").upper()
                    if source == "USER_EXPLICIT" or not source:
                        first_prompt = cand
                        break
                    if not fallback_user:
                        fallback_user = cand
            except OSError:
                pass
            if not first_prompt:
                first_prompt = fallback_user

        return (first_prompt or summary_preview), native_title


class AcpDriver(ProviderDriver):
    """Generic Agent Client Protocol (ACP) driver for arbitrary ACP-compatible CLIs."""

    driver_id = "acp"
    default_binary = ""
    detect_pattern = re.compile(
        r"^(?:opencode|kiro(?:-cli)?|pi|crush|muse|aider|acp)$",
        re.IGNORECASE,
    )

    def capabilities(self) -> ProviderCapabilities:
        return ProviderCapabilities(
            id="acp",
            label="ACP Agent",
            aliases=("opencode", "kiro", "kiro-cli", "pi", "crush", "muse", "aider"),
            supports_structured=True,
            supports_tmux=True,
            supports_native_pty=True,
            supports_handoff=True,
            supports_fork=False,
            supports_cancel=True,
            supports_permissions=True,
            supports_subagents=True,
            supports_plan_mode=True,
            supports_acp=True,
            supports_active_steering=False,
            supports_feedback=True,
            supports_compact=True,
            supports_model_switch=True,
            supports_effort=False,
            supports_attachments=True,
            supports_questions=True,
            default_runtime="structured",
            default_view="chat",
            slash_commands=(
                SlashCommandSpec("/status", "查看会话状态", True),
                SlashCommandSpec("/compact", "压缩当前对话上下文", True),
                SlashCommandSpec("/help", "查看可用斜杠命令", True),
            ),
            permission_modes=("default", "auto", "full-access"),
            supported_runtime_modes=("approval-required", "auto-accept-edits", "auto", "full-access"),
        )

    handoff_includes_session_id = False

    def build_resume_argv(
        self,
        *,
        session_id: str = "",
        binary: str = "",
        extra_args: Sequence[str] | None = None,
        model: str = "",
        permission_mode: str = "",
        original_argv: Sequence[str] | None = None,
    ) -> list[str]:
        validate_flag_value(model, "model")
        validate_flag_value(permission_mode, "permission_mode")
        sid = validate_resume_session_id(session_id)
        extras = clean_extra_args(extra_args)
        exe = validate_resume_binary(binary)
        if not exe and original_argv:
            try:
                exe = resolve_resume_binary("", original_argv, "")
            except ValueError:
                exe = ""
        remaining = list(extras)
        if not exe and remaining and not remaining[0].startswith("-"):
            exe = validate_resume_binary(remaining[0])
            remaining = remaining[1:]
        if not exe:
            exe = "acp"
        base = os.path.basename(exe).lstrip("-").lower()
        resume_flag = "--session" if base in ("opencode", "pi", "crush") else "--resume"
        cmd = [exe]
        if sid:
            has_resume = any(
                t in ("--resume", "--session", "-s")
                or t.startswith("--resume=")
                or t.startswith("--session=")
                for t in remaining
            )
            if not has_resume:
                cmd.extend([resume_flag, sid])
        cmd.extend(remaining)
        return cmd

    def matches_argv(self, argv: Sequence[str]) -> bool:
        idx, _cmd, base, low = unwrap_argv(argv)
        if idx < 0:
            return False
        acp_names = ("opencode", "kiro", "kiro-cli", "pi", "crush", "muse", "aider", "acp")
        if base in acp_names:
            return True
        if any(f"/{n}/" in low for n in ("opencode", "kiro", "muse", "aider")):
            return True
        is_shell_interp = base in ("sh", "bash", "dash", "zsh", "ash", "ksh")
        if base in RUNTIME_BINS or is_shell_interp:
            for arg in argv[idx + 1:]:
                tok = str(arg or "").strip()
                if not tok or tok == "--":
                    break
                if tok.startswith("-"):
                    if is_shell_interp and "c" in tok.lstrip("-"):
                        return False
                    continue
                ab = os.path.basename(tok).lower()
                if ab in acp_names:
                    return True
                break
        return False

    def extract_cmdline_session_id(self, argv: Sequence[str]) -> str:
        if not self.matches_argv(argv):
            return ""
        tokens = [str(t or "").strip() for t in argv]
        n = len(tokens)
        for i, tok in enumerate(tokens):
            if tok in ("--session", "--resume", "-s") and i + 1 < n:
                cand = tokens[i + 1]
                if not cand.startswith("-") and _is_safe_session_id(cand):
                    return cand
            elif tok.startswith("--session=") or tok.startswith("--resume="):
                cand = tok.split("=", 1)[1].strip()
                if _is_safe_session_id(cand):
                    return cand
        return ""

    def match_open_fd_session(
        self,
        pids: Sequence[int],
        *,
        proc_root: str = "/proc",
        extra_roots: Sequence[str] | None = None,
        live_cwd: str = "",
        snapshot: TerminalProcessSnapshot | None = None,
        claude_home: str = "",
    ) -> ProviderBindHit | None:
        _ = (extra_roots, claude_home)
        for pid, target in iter_proc_fd_targets(pids, proc_root=proc_root):
            t_norm = target.replace("\\", "/")
            if not _ACP_FD_RE.search(t_norm):
                continue
            if not os.path.isfile(target):
                continue
            stem = os.path.splitext(os.path.basename(target))[0]
            sid = stem if _is_safe_session_id(stem) else ""
            if not sid:
                continue
            tp = os.path.realpath(target) if target.lower().endswith(".jsonl") else ""
            fp, nt = self.extract_prompt_and_title(tp, session_id=sid) if tp else ("", "")
            ticks = (
                snapshot.descendant_start_ticks.get(pid, 0)
                if snapshot
                else 0
            ) or read_pid_start_ticks(pid, proc_root=proc_root)
            return ProviderBindHit(
                provider="acp",
                session_id=sid,
                transcript_path=tp,
                confidence="fd",
                source="proc_fd",
                verified=True,
                agent_pid=pid,
                agent_start_ticks=ticks,
                cwd=live_cwd,
                native_title=nt,
                first_prompt=fp,
            )
        return None

    def bind_from_cmdline(
        self,
        agent_pids: Sequence[int],
        snapshot: TerminalProcessSnapshot,
        *,
        proc_root: str = "/proc",
        extra_roots: Sequence[str] | None = None,
        claude_home: str = "",
    ) -> ProviderBindHit | None:
        _ = (extra_roots, claude_home)
        for pid in agent_pids:
            argv = snapshot.descendant_commands.get(pid)
            if not argv:
                continue
            sid = self.extract_cmdline_session_id(argv)
            if sid:
                ticks = (
                    snapshot.descendant_start_ticks.get(pid, 0)
                    or read_pid_start_ticks(pid, proc_root=proc_root)
                )
                return ProviderBindHit(
                    provider="acp",
                    session_id=sid,
                    transcript_path="",
                    confidence="cmdline",
                    source="proc_cmdline",
                    verified=True,
                    agent_pid=pid,
                    agent_start_ticks=ticks,
                    cwd=snapshot.live_cwd,
                )
        return None

    def extract_prompt_and_title(
        self,
        transcript_path: str,
        session_id: str = "",
        *,
        extra_roots: Sequence[str] | None = None,
    ) -> tuple[str, str]:
        _ = (session_id, extra_roots)
        if not transcript_path or not os.path.isfile(transcript_path):
            return "", ""
        first_prompt = ""
        native_title = ""
        try:
            with open(transcript_path, "rb") as fh:
                head = fh.read(_PROMPT_HEAD_SCAN_BYTES)
            for lb in head.split(b"\n"):
                if not lb.strip():
                    continue
                try:
                    rec = json.loads(lb.decode("utf-8", errors="replace"))
                except ValueError:
                    continue
                if not isinstance(rec, dict):
                    continue
                if not native_title and isinstance(rec.get("title"), str) and rec.get("title").strip():
                    native_title = clean_prompt_preview(rec["title"], max_chars=120)
                role = str(rec.get("role") or "").lower()
                rtype = str(rec.get("type") or "").lower()
                if role == "user" or rtype in ("user", "user_message", "user_input", "prompt"):
                    raw = rec.get("text") or rec.get("content") or rec.get("prompt") or ""
                    if isinstance(raw, list):
                        raw = " ".join(
                            str(b.get("text") or "")
                            for b in raw
                            if isinstance(b, dict) and isinstance(b.get("text"), str)
                        )
                    elif isinstance(raw, dict):
                        raw = str(raw.get("text") or raw.get("content") or "")
                    cand = clean_prompt_preview(str(raw))
                    if cand:
                        first_prompt = cand
                        break
        except OSError:
            pass
        return first_prompt, native_title


class ShellDriver(ProviderDriver):
    driver_id = "shell"
    default_binary = "bash"
    detect_pattern = None

    def capabilities(self) -> ProviderCapabilities:
        return ProviderCapabilities(
            id="shell",
            label="Shell",
            aliases=("bash", "zsh", "sh", "fish", "dash", "terminal"),
            supports_structured=False,
            supports_tmux=True,
            supports_native_pty=True,
            supports_handoff=False,
            supports_fork=False,
            supports_cancel=True,
            supports_permissions=False,
            supports_subagents=False,
            supports_plan_mode=False,
            supports_acp=False,
            supports_active_steering=False,
            supports_feedback=False,
            supports_compact=False,
            supports_model_switch=False,
            supports_effort=False,
            supports_attachments=False,
            supports_questions=False,
            default_runtime="native-pty",
            default_view="terminal",
            slash_commands=(),
            permission_modes=(),
            supported_runtime_modes=(),
            reasoning_efforts=(),
            service_tiers=(),
            default_models=(),
        )

    def build_resume_argv(
        self,
        *,
        session_id: str = "",
        binary: str = "",
        extra_args: Sequence[str] | None = None,
        model: str = "",
        permission_mode: str = "",
        original_argv: Sequence[str] | None = None,
    ) -> list[str]:
        _ = (session_id, original_argv)
        validate_flag_value(model, "model")
        validate_flag_value(permission_mode, "permission_mode")
        shell_bin = validate_resume_binary(binary) or os.environ.get("SHELL") or "/bin/bash"
        cmd = [shell_bin, "-l"]
        cmd.extend(clean_extra_args(extra_args))
        return cmd


# ------------------------------------------------------------------ Registry


class ProviderRegistry:
    """Capability-driven registry mapping provider IDs/aliases and user profiles to drivers."""

    AI_DRIVER_ORDER: tuple[str, ...] = ("agy", "claude", "codex", "acp")

    def __init__(self) -> None:
        self._drivers: dict[str, ProviderDriver] = {}
        self._aliases: dict[str, str] = {}
        self._profile_bins: dict[str, str] = {}

    def register(self, driver: ProviderDriver) -> None:
        did = driver.driver_id.strip().lower()
        if not did:
            raise ValueError("driver_id must be non-empty")
        self._drivers[did] = driver
        self._aliases[did] = did
        for alias in driver.aliases():
            self._aliases[alias.strip().lower()] = did

    def register_profiles(self, profiles: Sequence[dict[str, Any]] | None) -> None:
        """Register custom `agent_profiles` from config so binary & ID detection stays unified."""
        for prof in (profiles or ()):
            if not isinstance(prof, dict):
                continue
            driver_key = self.resolve_id(str(prof.get("driver") or "acp"))
            if driver_key not in self._drivers:
                driver_key = "acp"
            pid = str(prof.get("id") or "").strip().lower()
            if pid:
                self._aliases[pid] = driver_key
                self._profile_bins[pid] = driver_key
            binary = str(prof.get("binary") or "").strip()
            if binary:
                bbase = os.path.basename(binary).lstrip("-").lower()
                if bbase:
                    self._profile_bins[bbase] = driver_key

    def resolve_id(self, name: str) -> str:
        key = (name or "").strip().lower()
        if not key:
            return ""
        if key in self._aliases:
            return self._aliases[key]
        if key.startswith("ducxmax"):
            return "codex"
        return key

    def get(self, name: str) -> ProviderDriver | None:
        did = self.resolve_id(name)
        return self._drivers.get(did)

    def ai_drivers(self) -> list[ProviderDriver]:
        out: list[ProviderDriver] = []
        for did in self.AI_DRIVER_ORDER:
            drv = self._drivers.get(did)
            if drv is not None:
                out.append(drv)
        for did, drv in self._drivers.items():
            if did not in self.AI_DRIVER_ORDER and did != "shell":
                out.append(drv)
        return out

    def detect_from_argv(
        self,
        argv: Sequence[str],
        *,
        pid: int = 0,
        proc_root: str = "/proc",
        claude_home: str = "",
        profiles: Sequence[dict[str, Any]] | None = None,
    ) -> str:
        """Classify a process argv (and optional PID) to canonical driver_id or `''`."""
        if argv:
            for drv in self.ai_drivers():
                if drv.matches_argv(argv):
                    return drv.driver_id
            # Check registered + ad-hoc custom agent_profiles binaries.
            idx, _cmd, base, _low = unwrap_argv(argv)
            if idx >= 0 and base:
                if base in self._profile_bins:
                    return self._profile_bins[base]
                if profiles:
                    for prof in profiles:
                        if not isinstance(prof, dict):
                            continue
                        pb = os.path.basename(str(prof.get("binary") or "").strip()).lstrip("-").lower()
                        pid_p = str(prof.get("id") or "").strip().lower()
                        if base and (base == pb or base == pid_p):
                            return self.resolve_id(str(prof.get("driver") or "acp")) or "acp"
        if pid > 0:
            claude_drv = self._drivers.get("claude")
            if claude_drv and claude_drv.detect_from_process(
                argv,
                pid=pid,
                proc_root=proc_root,
                claude_home=claude_home,
            ):
                return "claude"
        return ""

    def detect_from_command(
        self,
        command: str,
        *,
        profiles: Sequence[dict[str, Any]] | None = None,
    ) -> str:
        if not command or not isinstance(command, str):
            return "shell"
        for drv in self.ai_drivers():
            if drv.matches_command(command):
                return drv.driver_id
        try:
            tokens = shlex.split(command)
        except ValueError:
            tokens = command.split()
        idx, _cmd, base, _low = unwrap_argv(tokens)
        if idx < 0 or not base:
            return "shell"
        if base in self._profile_bins:
            return self._profile_bins[base]
        if profiles:
            for prof in profiles:
                if not isinstance(prof, dict):
                    continue
                pb = os.path.basename(str(prof.get("binary") or "").strip()).lstrip("-").lower()
                pid_p = str(prof.get("id") or "").strip().lower()
                if base in (pb, pid_p):
                    return self.resolve_id(str(prof.get("driver") or "acp")) or "acp"
        return "shell"

    def capabilities_for(self, name: str) -> ProviderCapabilities:
        drv = self.get(name)
        if drv is not None:
            return drv.capabilities()
        return ProviderCapabilities(
            id=(name or "unknown").strip().lower() or "unknown",
            label=name or "Agent",
            supports_structured=False,
            supports_tmux=True,
            supports_cancel=True,
            default_runtime="tmux",
            default_view="chat",
        )

    def manifest(self, profiles: list[dict[str, Any]] | None = None) -> CapabilitiesManifest:
        providers: dict[str, ProviderCapabilities] = {
            did: drv.capabilities() for did, drv in self._drivers.items()
        }
        enriched_profiles: list[dict[str, Any]] = []
        for prof in (profiles or []):
            if not isinstance(prof, dict):
                continue
            driver_key = str(prof.get("driver") or "claude").strip().lower()
            base_cap = self.capabilities_for(driver_key)
            pid = str(prof.get("id") or "").strip().lower()
            entry = {
                **prof,
                "resolved_driver": base_cap.id,
                "capabilities": base_cap.to_dict(),
            }
            enriched_profiles.append(entry)
            if pid and pid not in providers:
                providers[pid] = ProviderCapabilities(
                    id=pid,
                    label=str(prof.get("name") or base_cap.label),
                    aliases=(base_cap.id,),
                    supports_structured=base_cap.supports_structured,
                    supports_tmux=base_cap.supports_tmux,
                    supports_native_pty=base_cap.supports_native_pty,
                    supports_handoff=base_cap.supports_handoff,
                    supports_fork=base_cap.supports_fork,
                    supports_cancel=base_cap.supports_cancel,
                    supports_permissions=base_cap.supports_permissions,
                    supports_subagents=base_cap.supports_subagents,
                    supports_plan_mode=base_cap.supports_plan_mode,
                    supports_acp=base_cap.supports_acp,
                    supports_active_steering=base_cap.supports_active_steering,
                    supports_feedback=base_cap.supports_feedback,
                    supports_compact=base_cap.supports_compact,
                    supports_model_switch=base_cap.supports_model_switch,
                    supports_effort=base_cap.supports_effort,
                    supports_attachments=base_cap.supports_attachments,
                    supports_questions=base_cap.supports_questions,
                    default_runtime=str(prof.get("default_runtime") or base_cap.default_runtime),
                    default_view=str(prof.get("default_view") or base_cap.default_view),
                    slash_commands=base_cap.slash_commands,
                    permission_modes=base_cap.permission_modes,
                    supported_runtime_modes=base_cap.supported_runtime_modes,
                    reasoning_efforts=base_cap.reasoning_efforts,
                    service_tiers=base_cap.service_tiers,
                    default_models=tuple(prof["default_models"])
                    if isinstance(prof.get("default_models"), list)
                    else base_cap.default_models,
                )
        return CapabilitiesManifest(
            protocol_version=PROTOCOL_VERSION,
            providers=providers,
            profiles=tuple(enriched_profiles),
        )


_DEFAULT_REGISTRY: ProviderRegistry | None = None


def create_default_registry() -> ProviderRegistry:
    reg = ProviderRegistry()
    reg.register(ClaudeDriver())
    reg.register(CodexDriver())
    reg.register(AgyDriver())
    reg.register(AcpDriver())
    reg.register(ShellDriver())
    return reg


def get_default_registry() -> ProviderRegistry:
    global _DEFAULT_REGISTRY
    if _DEFAULT_REGISTRY is None:
        _DEFAULT_REGISTRY = create_default_registry()
    return _DEFAULT_REGISTRY
