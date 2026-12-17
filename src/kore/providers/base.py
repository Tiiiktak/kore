"""Base interface for capability-driven Kore provider drivers and binding hooks.

Orchestration and UI clients read capabilities from `ProviderCapabilities` and
binding signals from `ProviderDriver` hooks rather than branching on provider names.
New coding agents (including any ACP-compatible CLI) can be registered as a driver
or user profile without modifying UI components.

Pure Python standard library.
"""
from __future__ import annotations

import json
import os
import re
import shlex
from dataclasses import dataclass, field
from typing import Any, Sequence

from kore.contracts.schema import ProviderCapabilities

WRAPPER_BINS: frozenset[str] = frozenset({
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

RUNTIME_BINS: frozenset[str] = frozenset({
    "node",
    "nodejs",
    "npx",
    "bun",
    "deno",
    "python",
    "python3",
    # Wrapper bins (`unwrap_argv` strips these first; never adopt them as an executable).
    "env",
    "timeout",
    "stdbuf",
    "nohup",
    "nice",
    "ionice",
    "caffeinate",
    "exec",
    "time",
    # Shell interpreters (`sh -c ...` is not the agent executable itself).
    "sh",
    "bash",
    "dash",
    "zsh",
    "ash",
    "ksh",
    "fish",
    "csh",
    "tcsh",
})

SHELL_INTERP_BINS: frozenset[str] = frozenset({
    "sh",
    "bash",
    "dash",
    "zsh",
    "ash",
    "ksh",
    "fish",
    "csh",
    "tcsh",
})

_XML_STRIP_BLOCKS_RE = re.compile(
    r"<(?P<tag>"
    r"system-reminder|ADDITIONAL_METADATA|INSTRUCTIONS|local-command-caveat|"
    r"command-message|command-name|command-args|local-command-stdout|"
    r"teammate-message|ide_opened_file|ide_selection|environment_context|"
    r"permissions instructions|collaboration_mode|user_instructions"
    r")(?:\s[^>]*)?>.*?</(?P=tag)>",
    re.IGNORECASE | re.DOTALL,
)
_USER_REQUEST_RE = re.compile(
    r"<USER_REQUEST(?:\s[^>]*)?>(.*?)</USER_REQUEST>",
    re.IGNORECASE | re.DOTALL,
)
_CTRL_BIDI_RE = re.compile(
    r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f\u200e\u200f\u202a-\u202e\u2066-\u2069]"
)
_WS_COLLAPSE_RE = re.compile(r"\s+")
_AGENTS_MD_PREFIX_RE = re.compile(
    r"^\s*(?:#\s*AGENTS\.md\b|<environment_context>|<INSTRUCTIONS>|<permissions\b)",
    re.IGNORECASE,
)


# ------------------------------------------------------------------ shared models


@dataclass(frozen=True)
class TerminalProcessSnapshot:
    """Backend-agnostic point-in-time snapshot of a live terminal (native-pty OR tmux)."""

    session: str
    runtime: str  # "native-pty" | "tmux"
    entity_id: str = ""
    root_pid: int = 0
    fg_pid: int = 0
    fg_process: str = ""
    live_cwd: str = ""
    pane_id: str = ""
    title: str = ""
    command: str = ""
    descendant_pids: tuple[int, ...] = ()
    descendant_commands: dict[int, list[str]] = field(default_factory=dict)
    descendant_start_ticks: dict[int, int] = field(default_factory=dict)
    descendant_start_epoch: dict[int, float] = field(default_factory=dict)


@dataclass(frozen=True)
class ProviderBindHit:
    """Deterministic or correlated binding hit returned by a ProviderDriver hook."""

    provider: str
    session_id: str
    transcript_path: str
    confidence: str  # "hook" | "fd" | "cmdline" | "correlated" | "none"
    source: str
    verified: bool
    agent_pid: int = 0
    agent_start_ticks: int = 0
    cwd: str = ""
    native_title: str = ""
    first_prompt: str = ""
    subagent_excluded: bool = True


@dataclass(frozen=True)
class TranscriptCandidate:
    """Unclaimed transcript candidate eligible for Pass-2 correlation."""

    provider: str
    session_id: str
    transcript_path: str
    mtime: float
    created_at: float = 0.0
    cwd: str = ""
    native_title: str = ""
    first_prompt: str = ""


@dataclass(frozen=True)
class BoundTerminalInfo:
    """Complete introspection + binding + title result for one terminal session."""

    session: str
    entity_id: str
    runtime: str
    live_cwd: str
    fg_pid: int
    fg_process: str
    detected_provider: str
    agent_pid: int
    agent_start_ticks: int
    bound_session_id: str
    bound_transcript_path: str
    binding_confidence: str  # "hook" | "fd" | "cmdline" | "correlated" | "none"
    binding_source: str
    binding_verified: bool
    first_prompt: str
    generated_title: str
    title_source: str  # "user" | "llm" | "first_prompt" | "cwd"
    pane_id: str = ""
    has_transcript: bool = False
    chat_capable: bool = False
    native_title: str = ""
    state: str = "idle"
    state_since: float | None = None
    state_detail: str = ""


# ------------------------------------------------------------------ shared /proc & text helpers


def unwrap_argv(argv: Sequence[str]) -> tuple[int, str, str, str]:
    """Skip leading env assignments and wrapper bins (`env`, `nohup`, `timeout`, ...).

    Returns `(cmd_index, cmd_token, lower_basename, normalized_lower_path)`.
    If no command token exists, returns `(-1, "", "", "")`.
    """
    if not argv:
        return -1, "", "", ""
    idx = 0
    n = len(argv)
    while idx < n:
        tok = str(argv[idx] or "").strip()
        if not tok:
            idx += 1
            continue
        if "=" in tok and not tok.startswith("-"):
            idx += 1
            continue
        base = os.path.basename(tok).lstrip("-").lower()
        if base in WRAPPER_BINS:
            idx += 1
            while idx < n and str(argv[idx] or "").startswith("-"):
                idx += 1
            continue
        break
    if idx >= n:
        return -1, "", "", ""
    cmd = str(argv[idx] or "").strip()
    base = os.path.basename(cmd).lstrip("-").lower()
    low = cmd.replace("\\", "/").lower()
    return idx, cmd, base, low


def normalize_fg_process(argv: Sequence[str] | None = None, fallback_comm: str = "") -> str:
    """Derive a clean foreground process basename for icon/provider display."""
    if argv:
        idx, _cmd, base, _low = unwrap_argv(argv)
        if idx >= 0 and base:
            is_shell_interp = base in ("sh", "bash", "dash", "zsh", "ash", "ksh")
            if base in RUNTIME_BINS or is_shell_interp:
                for arg in argv[idx + 1:]:
                    tok = str(arg or "").strip()
                    if not tok or tok == "--":
                        break
                    if tok.startswith("-"):
                        if is_shell_interp and "c" in tok.lstrip("-"):
                            break
                        continue
                    ab = os.path.basename(tok).lstrip("-").lower()
                    if ab and not ab.startswith("."):
                        if ab.startswith("ducxmax"):
                            return "ducx"
                        return ab
                    break
            if base.startswith("ducxmax"):
                return "ducx"
            return base
    fb = os.path.basename(str(fallback_comm or "").strip()).lstrip("-").lower()
    if fb.startswith("ducxmax"):
        return "ducx"
    return fb


def read_pid_start_ticks(pid: int, *, proc_root: str = "/proc") -> int:
    """Read Linux process starttime ticks (field 22) from `<proc_root>/<pid>/stat`."""
    if not isinstance(pid, int) or pid <= 0 or not proc_root:
        return 0
    try:
        with open(os.path.join(proc_root, str(pid), "stat"), "r", encoding="utf-8", errors="replace") as fh:
            raw = fh.read(1024)
        rparen = raw.rfind(")")
        if rparen == -1:
            return 0
        fields = raw[rparen + 1:].split()
        # Field 22 in /proc/<pid>/stat is index 19 after ')'.
        if len(fields) >= 20 and fields[19].isdigit():
            return int(fields[19])
    except OSError:
        pass
    return 0


def read_proc_boot_time(proc_root: str = "/proc") -> float:
    """Read Linux boot time (epoch seconds) from `<proc_root>/stat`."""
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


def read_proc_start_epoch(
    pid: int,
    *,
    proc_root: str = "/proc",
    btime: float | None = None,
) -> float:
    """Return process start timestamp (epoch seconds) from `<proc_root>/<pid>/stat`, or 0.0."""
    ticks = read_pid_start_ticks(pid, proc_root=proc_root)
    if ticks <= 0:
        return 0.0
    boot = read_proc_boot_time(proc_root) if btime is None else btime
    if boot <= 0.0:
        return 0.0
    try:
        clk_tck = float(os.sysconf("SC_CLK_TCK"))
    except (AttributeError, ValueError, OSError):
        clk_tck = 100.0
    if clk_tck <= 0.0:
        clk_tck = 100.0
    return boot + (float(ticks) / clk_tck)


def is_same_process(pid: int, start_ticks: int, *, proc_root: str = "/proc") -> bool:
    """Return True if *pid* is still alive and matches *start_ticks* (when known)."""
    if not isinstance(pid, int) or pid <= 0:
        return False
    if not proc_root or not os.path.isdir(proc_root):
        return False
    stat_path = os.path.join(proc_root, str(pid), "stat")
    if not os.path.isfile(stat_path):
        return False
    if start_ticks > 0:
        actual = read_pid_start_ticks(pid, proc_root=proc_root)
        if actual > 0:
            return actual == start_ticks
    return True


def read_proc_environ(pid: int, *, proc_root: str = "/proc") -> dict[str, str]:
    """Read selected environment variables from `<proc_root>/<pid>/environ`."""
    out: dict[str, str] = {}
    if not isinstance(pid, int) or pid <= 0 or not proc_root:
        return out
    env_path = os.path.join(proc_root, str(pid), "environ")
    try:
        with open(env_path, "rb") as fh:
            raw = fh.read(65536)
    except OSError:
        return out
    for entry in raw.split(b"\x00"):
        if b"=" not in entry:
            continue
        kb, vb = entry.split(b"=", 1)
        try:
            k = kb.decode("utf-8", errors="ignore").strip()
            v = vb.decode("utf-8", errors="ignore").strip()
        except Exception:  # noqa: BLE001
            continue
        if k and "\x00" not in v:
            out[k] = v
    return out


def iter_proc_fd_targets(pids: Sequence[int], *, proc_root: str = "/proc") -> list[tuple[int, str]]:
    """Return `[(pid, symlink_target), ...]` for all readable `/proc/<pid>/fd/*` entries."""
    targets: list[tuple[int, str]] = []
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
                        targets.append((pid, os.readlink(entry.path)))
                    except OSError:
                        continue
        except OSError:
            continue
    return targets


def candidate_home_dirs(extra_homes: Sequence[str] = ()) -> list[str]:
    """Collect deduplicated candidate home directories, prioritizing local/hot-tier before GPFS."""
    raw: list[str] = []
    for h in extra_homes:
        if isinstance(h, str) and h.strip() and os.path.isabs(h.strip()) and "\x00" not in h:
            raw.append(h.strip())
    raw.append(os.path.expanduser("~"))
    home_env = (os.environ.get("HOME") or "").strip()
    if home_env and os.path.isabs(home_env) and "\x00" not in home_env:
        raw.append(home_env)
    hot_root = (os.environ.get("DSHOK_HOT_ROOT") or "").strip()
    if hot_root and os.path.isabs(hot_root) and "\x00" not in hot_root:
        raw.append(os.path.join(hot_root, "home"))
    for key in ("DSHOK_HOME", "DSHOK_GPFS_HOME"):
        val = (os.environ.get(key) or "").strip()
        if val and os.path.isabs(val) and "\x00" not in val:
            raw.append(val)

    seen: set[str] = set()
    out: list[str] = []
    for h in raw:
        real = os.path.realpath(h)
        if real not in seen:
            seen.add(real)
            out.append(real)
    return out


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


def is_agy_subagent_transcript(tpath: str) -> bool:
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


def clean_prompt_preview(raw: str, max_chars: int = 160) -> str:
    """Normalize a raw user utterance into a clean single-line preview (<= max_chars)."""
    if not raw or not isinstance(raw, str):
        return ""
    text = raw
    # Unwrap <USER_REQUEST>...</USER_REQUEST> if present (Antigravity format).
    m = _USER_REQUEST_RE.search(text)
    if m:
        text = m.group(1)
    # Strip known XML system/metadata wrappers.
    text = _XML_STRIP_BLOCKS_RE.sub(" ", text)
    # Reject injected AGENTS.md / environment wrappers when nothing else remains.
    if _AGENTS_MD_PREFIX_RE.match(text):
        return ""
    text = _CTRL_BIDI_RE.sub("", text)
    text = _WS_COLLAPSE_RE.sub(" ", text).strip()
    if not text:
        return ""
    if max_chars > 1 and len(text) > max_chars:
        return text[: max_chars - 1].rstrip() + "…"
    return text


SAFE_RESUME_SESSION_ID_RE = re.compile(r"^[A-Za-z0-9._:@/-]{1,256}\Z")

# Sentinel permission_mode meaning "do not synthesize permission flags" for resume-only callers.
RESUME_PERMISSION_MODE_PRESERVE = "preserve"


def is_safe_resume_session_id(session_id: Any) -> bool:
    """Return True if *session_id* is safe to pass on a provider resume argv.

    Rejects shell metacharacters, whitespace, a leading ``-``, and ``..`` traversal.
    Allowed characters: ``[A-Za-z0-9._:@/-]`` up to 256 characters.
    """
    if not isinstance(session_id, str) or not session_id or len(session_id) > 256:
        return False
    if session_id.startswith("-") or ".." in session_id:
        return False
    return bool(SAFE_RESUME_SESSION_ID_RE.fullmatch(session_id))


def validate_resume_session_id(session_id: Any) -> str:
    """Validate a resume session ID; empty means "fresh launch" (returns ``""``)."""
    if session_id is None or session_id == "":
        return ""
    if not isinstance(session_id, str):
        raise ValueError(f"invalid resume session_id: {session_id!r}")
    if not is_safe_resume_session_id(session_id):
        raise ValueError(f"unsafe resume session_id: {session_id!r}")
    return session_id


_BINARY_WS_CTRL_RE = re.compile(r"[\s\x00-\x1f\x7f]")


def validate_resume_binary(binary: Any) -> str:
    """Validate a resume executable token.

    Empty/``None`` means "unspecified" (returns ``""``). Leading ``-`` (which would be
    parsed as a flag rather than an executable), whitespace, and control/NUL bytes are
    rejected with ``ValueError``.
    """
    if binary is None:
        return ""
    if not isinstance(binary, str):
        raise ValueError(f"invalid resume binary: {binary!r}")
    if not binary:
        return ""
    if binary.startswith("-") or _BINARY_WS_CTRL_RE.search(binary):
        raise ValueError(f"unsafe resume binary: {binary!r}")
    return binary


def validate_flag_value(value: Any, field: str = "value") -> str:
    """Validate an optional CLI flag value such as ``model`` or ``permission_mode``."""
    if value is None:
        return ""
    if not isinstance(value, str):
        raise ValueError(f"invalid {field}: {value!r}")
    if not value:
        return ""
    if any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in value):
        raise ValueError(f"unsafe {field}: {value!r}")
    cleaned = value.strip()
    if cleaned.startswith("-"):
        raise ValueError(f"unsafe {field}: {value!r}")
    return cleaned


def resolve_resume_binary(
    binary: str = "",
    original_argv: Sequence[str] | None = None,
    default_binary: str = "",
) -> str:
    """Resolve the resume binary from explicit *binary* -> unwrapped ``original_argv`` -> default.

    An explicit *binary* that fails validation raises ``ValueError``. For *original_argv*,
    wrappers/env assignments are skipped first via :func:`unwrap_argv`; the resulting
    executable is adopted only when it passes validation AND its basename is not a
    runtime/wrapper/shell binary (``node``, ``npx``, ``env``, ``python3``, ``sh``, ...),
    in which case we fall back to *default_binary*.
    """
    explicit = validate_resume_binary(binary)
    if explicit:
        return explicit
    if original_argv:
        idx, cmd, base, _low = unwrap_argv(original_argv)
        if idx >= 0 and cmd:
            cand = ""
            try:
                cand = validate_resume_binary(cmd)
            except ValueError:
                cand = ""
            if (
                cand
                and base not in RUNTIME_BINS
                and base not in WRAPPER_BINS
                and base not in SHELL_INTERP_BINS
            ):
                return cand
    return validate_resume_binary(default_binary)


PROVIDER_ALIAS_BINARIES: frozenset[str] = frozenset({
    "ducx", "ducxmax", "ducx-max",
    "opencode", "kiro", "kiro-cli", "pi", "crush", "muse", "aider",
    "antigravity", "antigravity-cli",
})


def resolve_provider_alias_binary(
    provider: str,
    binary: str = "",
    *,
    fg_process: str = "",
) -> str:
    """Return explicit *binary*, or preserve a concrete provider alias / safe fg_process.

    Prevents alias providers such as ``ducx``/``ducxmax`` or ACP sub-agents
    (``opencode``, ``pi``, ``crush``, ``kiro``, ``aider``, ``muse``) from
    degrading to their parent driver's generic default (``codex`` / ``acp``).
    """
    eff = str(binary or "").strip()
    if eff:
        return eff
    prov = str(provider or "").strip()
    if prov.lower() in PROVIDER_ALIAS_BINARIES:
        return prov
    fg = str(fg_process or "").strip()
    if fg.lower() in PROVIDER_ALIAS_BINARIES:
        return fg
    return ""


def clean_extra_args(extra_args: Sequence[str] | None) -> list[str]:
    """Normalize optional extra args to a list of non-empty, NUL-free strings."""
    out: list[str] = []
    for a in (extra_args or []):
        if a is None:
            continue
        s = str(a)
        if not s:
            continue
        if "\x00" in s:
            raise ValueError("extra_args item contains NUL byte")
        out.append(s)
    return out


# ------------------------------------------------------------------ ProviderDriver base


class ProviderDriver:
    """Abstract base driver describing one coding-agent family and its binding hooks."""

    driver_id: str = ""
    default_binary: str = ""
    detect_pattern: re.Pattern[str] | None = None
    # Optional CLI flag appended when forking a structured session back to a terminal.
    resume_fork_flag: str = ""
    # Whether terminal-handoff resume argv should receive the provider session ID.
    handoff_includes_session_id: bool = True

    def capabilities(self) -> ProviderCapabilities:
        raise NotImplementedError

    def aliases(self) -> tuple[str, ...]:
        return self.capabilities().aliases

    def matches_name(self, name: str) -> bool:
        key = (name or "").strip().lower()
        if not key:
            return False
        return key == self.driver_id or key in {a.lower() for a in self.aliases()}

    def matches_argv(self, argv: Sequence[str]) -> bool:
        """Classify a process argv token list against this provider driver."""
        if not argv:
            return False
        idx, cmd, base, _low = unwrap_argv(argv)
        if idx < 0:
            return False
        if self.matches_name(base):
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
                ab = os.path.basename(tok).lstrip("-").lower()
                if self.matches_name(ab):
                    return True
                break
        if self.detect_pattern is not None:
            return bool(self.detect_pattern.search(base))
        return False

    def matches_command(self, command: str) -> bool:
        if not command or not isinstance(command, str):
            return False
        try:
            tokens = shlex.split(command)
        except ValueError:
            tokens = command.split()
        if not tokens:
            return False
        return self.matches_argv(tokens)

    def detect_from_process(
        self,
        argv: Sequence[str],
        *,
        pid: int = 0,
        proc_root: str = "/proc",
        claude_home: str = "",
    ) -> bool:
        """Return True if process `(pid, argv)` belongs to this provider."""
        _ = (pid, proc_root, claude_home)
        return self.matches_argv(argv)

    def extra_transcript_roots_from_proc(
        self,
        pids: Sequence[int],
        *,
        proc_root: str = "/proc",
        fd_targets: Sequence[str] = (),
        claude_home: str = "",
    ) -> list[str]:
        """Derive validated extra transcript roots from process env and open FDs."""
        _ = (pids, proc_root, fd_targets, claude_home)
        return []

    def extract_cmdline_session_id(self, argv: Sequence[str]) -> str:
        """Extract an explicit session/conversation ID from CLI arguments, or `''`."""
        _ = argv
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
        """Deterministic Tier-2 PID-metadata / open-FD binding hook."""
        _ = (pids, proc_root, extra_roots, live_cwd, snapshot, claude_home)
        return None

    def bind_from_pid_or_fd(
        self,
        agent_pids: Sequence[int],
        snapshot: TerminalProcessSnapshot,
        *,
        proc_root: str = "/proc",
        extra_roots: Sequence[str] | None = None,
        claude_home: str = "",
    ) -> ProviderBindHit | None:
        return self.match_open_fd_session(
            agent_pids,
            proc_root=proc_root,
            extra_roots=extra_roots,
            live_cwd=snapshot.live_cwd,
            snapshot=snapshot,
            claude_home=claude_home,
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
        _ = (agent_pids, snapshot, proc_root, extra_roots, claude_home)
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
        """Return bounded unclaimed transcript candidates for *cwd* (Tier-3 correlation)."""
        _ = (cwd, claimed_keys, extra_roots, max_age_s, agent_start_epoch, claude_home)
        return []

    def list_unclaimed_cwd_candidates(
        self,
        cwd: str,
        *,
        claimed_keys: set[str] | None = None,
        extra_roots: Sequence[str] | None = None,
        max_age_s: float = 7 * 86400.0,
        agent_start_epoch: float = 0.0,
        claude_home: str = "",
    ) -> list[TranscriptCandidate]:
        return self.correlate_transcript(
            cwd,
            claimed_keys=claimed_keys,
            extra_roots=extra_roots,
            max_age_s=max_age_s,
            agent_start_epoch=agent_start_epoch,
            claude_home=claude_home,
        )

    def extract_prompt_and_title(
        self,
        transcript_path: str,
        session_id: str = "",
        *,
        extra_roots: Sequence[str] | None = None,
    ) -> tuple[str, str]:
        """Return `(first_prompt, native_title)` from on-disk provider metadata/transcript."""
        _ = (transcript_path, session_id, extra_roots)
        return "", ""

    def extract_first_prompt(
        self,
        transcript_path: str,
        session_id: str = "",
        *,
        extra_roots: Sequence[str] | None = None,
    ) -> str:
        prompt, _title = self.extract_prompt_and_title(
            transcript_path,
            session_id=session_id,
            extra_roots=extra_roots,
        )
        return prompt

    def build_launch_command(
        self,
        *,
        binary: str = "",
        args: list[str] | None = None,
        extra_env: dict[str, str] | None = None,
    ) -> dict[str, Any]:
        exe = (binary or self.default_binary or self.driver_id).strip()
        return {
            "driver": self.driver_id,
            "binary": exe,
            "args": list(args or []),
            "env": dict(extra_env or {}),
        }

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
        """Build the argv for launching (or resuming) this provider in a terminal.

        Drivers override to encode their own resume grammar. ``session_id`` is
        validated via :func:`validate_resume_session_id`; unsafe IDs raise
        ``ValueError`` rather than being interpolated into argv.
        """
        sid = validate_resume_session_id(session_id)
        exe = resolve_resume_binary(binary, original_argv, self.default_binary)
        if not exe:
            raise ValueError(f"provider driver {self.driver_id!r} has no resume binary")
        validate_flag_value(model, "model")
        validate_flag_value(permission_mode, "permission_mode")
        cmd = [exe]
        if sid:
            cmd.extend(["--resume", sid])
        cmd.extend(clean_extra_args(extra_args))
        return cmd
