"""Core session backend abstractions, types, and provider command builders.

100% Python stdlib only. Shared by tmux, native-pty, and structured backends.
"""

from __future__ import annotations

import os
import re
import shlex
import tempfile
from dataclasses import asdict, dataclass
from typing import Any, Literal, Protocol, runtime_checkable

AgentProvider = Literal["claude", "agy", "codex", "acp", "shell"]
SessionRuntime = Literal["tmux", "native-pty", "structured"]
SessionView = Literal["terminal", "chat"]

AGENT_PROVIDERS: tuple[str, ...] = ("claude", "agy", "codex", "acp", "shell")
SESSION_RUNTIMES: tuple[str, ...] = ("tmux", "native-pty", "structured")
SESSION_VIEWS: tuple[str, ...] = ("terminal", "chat")

SESSION_NAME_RE = re.compile(r"^[A-Za-z0-9_-]{1,64}$")


def runtime_dir() -> str:
    """Host-local runtime directory (never on shared $HOME/.kore)."""
    return os.environ.get("KORE_RUNTIME_DIR") or os.path.join(
        tempfile.gettempdir(), f"kore-{os.getuid()}"
    )


def default_prefix() -> str:
    """Session name prefix (kept in sync with kore-bridge's KORE_BRIDGE_PREFIX)."""
    return os.environ.get("KORE_BRIDGE_PREFIX", "kore-")


def normalize_session_name(name: str, prefix: str | None = None) -> str:
    """Ensure session name carries the prefix and matches SESSION_NAME_RE."""
    pfx = default_prefix() if prefix is None else prefix
    raw = name if (not pfx or name.startswith(pfx)) else pfx + name
    if not SESSION_NAME_RE.match(raw):
        raise ValueError(
            f"invalid session name: {name!r} (alphanumeric, - and _ only, <=64 chars)"
        )
    return raw


def quote_path(p: str) -> str:
    """Quote a path for a shell while keeping a leading `~` expandable."""
    if p == "~":
        return '"$HOME"'
    if p.startswith("~/"):
        return '"$HOME"' + shlex.quote("/" + p[2:])
    return shlex.quote(p)


@dataclass
class SessionSpec:
    """Specification for creating a new session on any backend."""

    name: str
    cwd: str = "~"
    role: str = ""
    provider: AgentProvider = "claude"
    runtime: SessionRuntime = "tmux"
    view: SessionView = "terminal"
    cols: int = 120
    rows: int = 36
    command: list[str] | None = None
    env: dict[str, str] | None = None
    resume_id: str = ""
    ephemeral: bool = False
    pixel_w: int = 0
    pixel_h: int = 0
    entity_id: str = ""
    block_type: str = "terminal"
    systemd_scope: bool | None = None


@dataclass
class SessionMeta:
    """Normalized metadata for a session managed by any backend."""

    id: str
    name: str
    backend: SessionRuntime
    provider: AgentProvider
    node_ip: str
    cwd: str
    cols: int
    rows: int
    status: str
    pid: int | None = None
    created_at: float = 0.0
    role: str = ""
    default_view: SessionView = "terminal"
    provider_session_id: str = ""
    transcript_path: str = ""
    ephemeral: bool = False
    entity_id: str = ""
    block_type: str = "terminal"
    pixel_w: int = 0
    pixel_h: int = 0
    pid_start_ticks: int = 0

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> SessionMeta:
        return cls(
            id=str(data.get("id") or data.get("name") or ""),
            name=str(data.get("name") or data.get("id") or ""),
            backend=data.get("backend", "native-pty"),
            provider=data.get("provider", "shell"),
            node_ip=str(data.get("node_ip") or "127.0.0.1"),
            cwd=str(data.get("cwd") or "~"),
            cols=int(data.get("cols") or 120),
            rows=int(data.get("rows") or 36),
            status=str(data.get("status") or "unknown"),
            pid=int(data["pid"]) if data.get("pid") is not None else None,
            created_at=float(data.get("created_at") or 0.0),
            role=str(data.get("role") or ""),
            default_view=data.get("default_view", "terminal"),
            provider_session_id=str(data.get("provider_session_id") or ""),
            transcript_path=str(data.get("transcript_path") or ""),
            ephemeral=bool(data.get("ephemeral", False)),
            entity_id=str(data.get("entity_id") or ""),
            block_type=str(data.get("block_type") or "terminal"),
            pixel_w=int(data.get("pixel_w") or 0),
            pixel_h=int(data.get("pixel_h") or 0),
            pid_start_ticks=int(data.get("pid_start_ticks") or 0),
        )


def provider_env_overrides(provider: str) -> dict[str, str]:
    """Extra environment variables needed when launching a provider."""
    if provider == "claude":
        # Allows Claude Code to run with --dangerously-skip-permissions inside containers.
        return {"IS_SANDBOX": "1"}
    return {}


def build_provider_command(
    provider: str,
    *,
    resume_id: str = "",
    extra_args: list[str] | None = None,
    binary: str = "",
    model: str = "",
    permission_mode: str = "",
) -> list[str]:
    """Return the argv list for launching an agent provider or interactive shell."""
    prov = (provider or "claude").strip()
    remaining_extra = [str(a) for a in (extra_args or []) if str(a)]
    if prov == "claude":
        cmd = [binary or "claude"]
        pm = (permission_mode or "").strip()
        pm_low = pm.lower().replace("_", "-")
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
        if model:
            cmd.extend(["--model", str(model)])
        if resume_id:
            cmd.extend(["--resume", resume_id])
    elif prov == "agy":
        cmd = [binary or "agy"]
        if resume_id:
            cmd.extend(["--resume", resume_id])
    elif prov == "codex":
        cmd = [binary or "codex"]
        if resume_id:
            cmd.extend(["resume", resume_id])
        if model:
            cmd.extend(["--model", str(model)])
    elif prov == "acp":
        if binary:
            cmd = [binary]
        elif remaining_extra:
            cmd = [remaining_extra[0]]
            remaining_extra = remaining_extra[1:]
        else:
            cmd = ["acp"]
    elif prov == "shell":
        shell_bin = binary or os.environ.get("SHELL") or "/bin/bash"
        cmd = [shell_bin, "-l"]
    else:
        raise ValueError(
            f"unknown agent provider {provider!r}; expected one of {AGENT_PROVIDERS}"
        )
    if remaining_extra:
        cmd.extend(remaining_extra)
    return cmd


def build_provider_shell_cmd(
    provider: str,
    cwd: str,
    *,
    resume_id: str = "",
    extra_args: list[str] | None = None,
    binary: str = "",
    model: str = "",
    permission_mode: str = "",
) -> str:
    """Build a safely shell-quoted launch command string (e.g. for tmux send-keys)."""
    raw_cwd = cwd or "~"
    if raw_cwd == "~" or raw_cwd.startswith("/") or raw_cwd.startswith("~/"):
        target = raw_cwd
    else:
        target = f"~/{raw_cwd}"

    argv = build_provider_command(
        provider,
        resume_id=resume_id,
        extra_args=extra_args,
        binary=binary,
        model=model,
        permission_mode=permission_mode,
    )
    env_map = provider_env_overrides(provider)
    env_prefix = "".join(f"{k}={shlex.quote(v)} " for k, v in env_map.items())
    cmd_part = " ".join(shlex.quote(arg) for arg in argv)
    return f"cd {quote_path(target)} && {env_prefix}{cmd_part}"


@runtime_checkable
class SessionBackend(Protocol):
    """Unified session management interface implemented by all runtimes."""

    def list_sessions(self) -> list[SessionMeta]: ...

    def create(self, spec: SessionSpec) -> SessionMeta: ...

    def write(self, session_id: str, data: bytes) -> None: ...

    def resize(
        self, session_id: str, cols: int, rows: int, *, owner: str = ""
    ) -> dict[str, Any]: ...

    def kill(self, session_id: str) -> bool: ...

    def get_meta(self, session_id: str) -> SessionMeta | None: ...
