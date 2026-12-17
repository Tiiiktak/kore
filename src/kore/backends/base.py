"""Core session backend abstractions, types, and provider command builders.

100% Python stdlib only. Shared by tmux, native-pty, and structured backends.
"""

from __future__ import annotations

import os
import re
import shlex
import shutil
import socket
import sys
import tempfile
from dataclasses import asdict, dataclass
from typing import Any, Literal, Mapping, Protocol, runtime_checkable

AgentProvider = Literal["claude", "agy", "codex", "acp", "shell"]
SessionRuntime = Literal["tmux", "native-pty", "structured"]
SessionView = Literal["terminal", "chat"]

AGENT_PROVIDERS: tuple[str, ...] = ("claude", "agy", "codex", "acp", "shell")
SESSION_RUNTIMES: tuple[str, ...] = ("tmux", "native-pty", "structured")
SESSION_VIEWS: tuple[str, ...] = ("terminal", "chat")

SESSION_NAME_RE = re.compile(r"^[A-Za-z0-9_-]{1,64}\Z")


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
    if "\n" in raw or "\r" in raw or not SESSION_NAME_RE.match(raw):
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


# ------------------------------------------------------------------ Convergent terminal env & shell init

MAX_KORE_HOSTS_BYTES = 1024
_FALSEY_ENV = frozenset({"0", "false", "no", "off"})

# Internal server/daemon secrets, control paths & parent-terminal vars that MUST NOT
# leak from the server/PtyDaemon process env into spawned user terminal panes.
INTERNAL_DAEMON_ENV_STRIP: frozenset[str] = frozenset(
    {
        "KORE_AGENT_TOKEN",
        "KORE_ADMIN_TOKEN",
        "KORE_AGENTS_FILE",
        "KORE_REGISTRY",
        "KORE_HOSTS_FILE",
        "KORE_RUNTIME_DIR",
        "KORE_STATE_HOME",
        "KORE_EVENTS_DB",
        "KORE_EVENTS_DB_PATH",
        "WB_TOKEN",
        "WB_TOKEN_FILE",
        "WB_PORT",
        "WB_HOST",
        "KORE_REVERSE_PROXY_URL",
        "KORE_ORIG_HTTP_PROXY",
        "KORE_ORIG_HTTPS_PROXY",
        "KORE_ORIG_ALL_PROXY",
        "KORE_ORIG_NO_PROXY",
        "RSI_CCOPS_STATE",
        "VSCODE_SHELL_INTEGRATION",
        "GHOSTTY_RESOURCES_DIR",
        "KITTY_SHELL_INTEGRATION",
        "__KORE_SHELL_INIT",
        "CLAUDECODE",
    }
)

# Subset stripped when spawning PtyDaemon itself (preserving KORE_RUNTIME_DIR/KORE_STATE_HOME
# so daemon state resolution still honors explicit caller settings while dropping all secrets).
DAEMON_SPAWN_ENV_STRIP: frozenset[str] = INTERNAL_DAEMON_ENV_STRIP - frozenset(
    {"KORE_RUNTIME_DIR", "KORE_STATE_HOME"}
)

_SHARED_FSTYPES_LEX = frozenset(
    {"gpfs", "mmfs", "nfs", "nfs4", "lustre", "ceph", "cifs", "smb3", "glusterfs", "afs", "panfs", "beegfs", "9p"}
)
_SHARED_PREFIXES_LEX = ("nfs", "fuse.sshfs", "fuse.ceph", "fuse.gluster", "fuse.s3", "fuse.oss", "fuse.bos")


def strip_internal_daemon_env(
    env: Mapping[str, str], *, keep_runtime_paths: bool = False
) -> dict[str, str]:
    """Return a copy of *env* with Kore server/daemon secrets & internal control vars stripped."""
    deny = DAEMON_SPAWN_ENV_STRIP if keep_runtime_paths else INTERNAL_DAEMON_ENV_STRIP
    out: dict[str, str] = {}
    for k, v in env.items():
        if k in deny:
            continue
        if k.startswith("KORE_EVENTS_DB") or (k.startswith("KORE_ORIG_") and k.endswith("_PROXY")):
            continue
        out[k] = v
    return out


def _path_is_shared_mount_lexical(path: str, *, mounts_path: str = "/proc/mounts") -> bool:
    """Fast lexical /proc/mounts check without calling stat/realpath on stalled GPFS/NFS."""
    if not path:
        return False
    target = os.path.abspath(os.path.expanduser(path))
    if not os.path.isfile(mounts_path):
        return False
    best_mp = ""
    best_fs = ""
    try:
        with open(mounts_path, "r", encoding="utf-8", errors="replace") as fh:
            for line in fh:
                parts = line.split()
                if len(parts) < 3:
                    continue
                mp = parts[1].replace("\\040", " ").replace("\\011", "\t")
                fs = parts[2].strip().lower()
                if mp == "/":
                    matched = target.startswith("/")
                else:
                    mp_norm = mp.rstrip("/")
                    matched = target == mp_norm or target.startswith(mp_norm + "/")
                if matched and len(mp) >= len(best_mp):
                    best_mp = mp
                    best_fs = fs
    except OSError:
        return False
    if not best_fs:
        return False
    return best_fs in _SHARED_FSTYPES_LEX or any(best_fs.startswith(p) for p in _SHARED_PREFIXES_LEX)


def _kore_version() -> str:
    try:
        from kore import __version__ as _ver  # noqa: PLC0415

        return str(_ver or "0.8.0")
    except Exception:  # noqa: BLE001
        return "0.8.0"


def resolve_kore_bin_dir(extra_env: Mapping[str, str] | None = None) -> str:
    """Resolve the directory containing `kore` / `kore-open` executables."""
    if isinstance(extra_env, Mapping):
        cand = str(extra_env.get("KORE_BIN_DIR") or "").strip()
        if cand:
            return cand
    env_cand = os.environ.get("KORE_BIN_DIR", "").strip()
    if env_cand:
        return env_cand
    for exe in ("kore-open", "kore"):
        found = shutil.which(exe)
        if found:
            return os.path.dirname(os.path.abspath(found))
    py_bin = os.path.dirname(os.path.abspath(sys.executable or ""))
    return py_bin or "/usr/local/bin"


def _kore_open_exists(bin_dir: str, path_env: str = "") -> bool:
    """Return True if an executable `kore-open` exists in *bin_dir* or *path_env*."""
    if bin_dir:
        cand = os.path.join(bin_dir, "kore-open")
        try:
            if os.path.isfile(cand) and os.access(cand, os.X_OK):
                return True
        except OSError:
            pass
    try:
        found = shutil.which("kore-open", path=path_env if path_env else None)
        if found:
            return True
    except OSError:
        pass
    return False


def _xterm_kore_terminfo_installed(env: Mapping[str, str] | None = None) -> bool:
    """Check whether compiled `xterm-kore` terminfo exists in standard search paths.

    Skips probing paths sitting on network/shared mounts (GPFS/NFS) so terminal
    spawning inside the single-threaded PtyDaemon selector loop never stalls.
    """
    eff_env = os.environ if env is None else env
    home = os.path.expanduser(str(eff_env.get("HOME") or "~"))
    dirs: list[str] = []
    t_env = str(eff_env.get("TERMINFO") or "").strip()
    if t_env and not _path_is_shared_mount_lexical(t_env):
        dirs.append(t_env)
    if home and not _path_is_shared_mount_lexical(home):
        dirs.append(os.path.join(home, ".terminfo"))
    t_dirs = str(eff_env.get("TERMINFO_DIRS") or "").strip()
    if t_dirs:
        for entry in t_dirs.split(":"):
            cand = entry or "/usr/share/terminfo"
            if not _path_is_shared_mount_lexical(cand):
                dirs.append(cand)
    dirs.extend(["/etc/terminfo", "/lib/terminfo", "/usr/share/terminfo"])
    for base in dirs:
        if not base:
            continue
        for sub in ("x", "78"):
            if os.path.isfile(os.path.join(base, sub, "xterm-kore")):
                return True
    return False


def _ssh_term_guard_installed(env: Mapping[str, str] | None = None) -> bool:
    """Check whether an OpenSSH downgrade guard for `xterm-kore` is present."""
    eff_env = os.environ if env is None else env
    home = os.path.expanduser(str(eff_env.get("HOME") or "~"))
    candidates: list[str] = ["/etc/ssh/ssh_config.d/50-kore.conf"]
    if home and not _path_is_shared_mount_lexical(home):
        candidates.append(os.path.join(home, ".ssh", "config.d", "50-kore.conf"))
        candidates.append(os.path.join(home, ".ssh", "config"))
    for path in candidates:
        try:
            if not os.path.isfile(path):
                continue
            with open(path, "r", encoding="utf-8", errors="replace") as fh:
                content = fh.read(65536)
            if "xterm-kore" in content and "xterm-256color" in content:
                return True
        except OSError:
            continue
    return False


def _xterm_kore_ready(env: Mapping[str, str] | None = None) -> bool:
    """Return True only when BOTH `xterm-kore` terminfo and OpenSSH guard are verified."""
    return _xterm_kore_terminfo_installed(env) and _ssh_term_guard_installed(env)


def _cap_kore_hosts(raw_hosts: str, max_bytes: int = MAX_KORE_HOSTS_BYTES) -> str:
    """Cap comma-separated KORE_HOSTS cleanly at <= max_bytes without splitting a token."""
    cleaned = [h.strip() for h in str(raw_hosts or "").split(",") if h.strip()]
    if not cleaned:
        return ""
    kept: list[str] = []
    total = 0
    for item in cleaned:
        item_bytes = len(item.encode("utf-8"))
        sep = 1 if kept else 0
        if total + sep + item_bytes > max_bytes:
            break
        kept.append(item)
        total += sep + item_bytes
    return ",".join(kept)


def build_kore_terminal_env(
    *,
    session_name: str,
    block_id: str,
    entity_id: str = "",
    backend: str = "native-pty",
    node_ip: str = "",
    node_label: str = "",
    server_url: str = "",
    wb_token: str = "",
    osc7577_token: str = "",
    bin_dir: str = "",
    ssh_auth_sock: str = "",
    hosts_hint: str = "",
    provider: str = "",
    base_env: Mapping[str, str] | None = None,
    extra_env: Mapping[str, str] | None = None,
    include_base: bool = True,
    strip_tmux: bool = True,
    xterm_kore_ready: bool | None = None,
    kore_open_exists: bool | None = None,
) -> dict[str, str]:
    """Build the canonical Kore terminal environment for BOTH `native-pty` and `tmux`.

    When *include_base* is True (e.g. `native-pty` child Popen), returns a complete child
    environment inheriting from *base_env* (default `os.environ`) with internal daemon
    secrets/control paths (and `TMUX`/`TMUX_PANE` if *strip_tmux* is True) stripped.
    When *include_base* is False (e.g. `tmux new-session -e` / `set-environment`), returns
    ONLY the Kore-managed and caller-supplied variables to inject cleanly into tmux.
    """
    src_base: Mapping[str, str] = os.environ if base_env is None else base_env
    extra: dict[str, str] = (
        {str(k): str(v) for k, v in extra_env.items() if str(k)}
        if isinstance(extra_env, Mapping)
        else {}
    )

    out: dict[str, str] = strip_internal_daemon_env(src_base) if include_base else {}
    if include_base and strip_tmux:
        out.pop("TMUX", None)
        out.pop("TMUX_PANE", None)

    eff_entity = str(entity_id or "").strip() or str(block_id or session_name)
    eff_block = str(block_id or "").strip() or eff_entity
    eff_backend = str(backend or "native-pty").strip() or "native-pty"

    eff_node_ip = (
        str(node_ip or "").strip()
        or str(extra.get("KORE_NODE_IP") or "").strip()
        or str(extra.get("KORE_NODE") or "").strip()
        or str(src_base.get("KORE_NODE_IP") or "").strip()
        or str(src_base.get("KORE_NODE") or "").strip()
    )
    eff_node_label = (
        str(node_label or "").strip()
        or str(extra.get("KORE_NODE_LABEL") or "").strip()
        or str(src_base.get("KORE_NODE_LABEL") or "").strip()
        or (socket.gethostname() or "host").split(".")[0]
    )
    eff_server_url = (
        str(server_url or "").strip()
        or str(extra.get("KORE_SERVER_URL") or "").strip()
        or str(extra.get("KORE_SERVER") or "").strip()
        or str(src_base.get("KORE_SERVER_URL") or "").strip()
        or str(src_base.get("KORE_SERVER") or "").strip()
        or str(src_base.get("KORE_BRIDGE_URL") or "").strip()
    )
    eff_wb_token = (
        str(wb_token or "").strip()
        or str(extra.get("KORE_WB_TOKEN") or "").strip()
        or str(src_base.get("KORE_WB_TOKEN") or "").strip()
        or str(src_base.get("WB_TOKEN") or "").strip()
    )
    eff_bin_dir = (
        str(bin_dir or "").strip()
        or str(extra.get("KORE_BIN_DIR") or "").strip()
        or resolve_kore_bin_dir(extra)
    )
    eff_ssh_sock = (
        str(ssh_auth_sock or "").strip()
        or str(extra.get("SSH_AUTH_SOCK") or "").strip()
        or str(src_base.get("KORE_VIRTUAL_SSH_AUTH_SOCK") or "").strip()
    )
    eff_hosts = _cap_kore_hosts(
        str(hosts_hint or "").strip()
        or str(extra.get("KORE_HOSTS") or "").strip()
        or str(src_base.get("KORE_HOSTS") or "").strip()
    )

    # Terminal identification & capabilities
    kore_term = (
        str(extra.get("KORE_TERM") or "").strip()
        or str(src_base.get("KORE_TERM") or "").strip()
    )
    if kore_term:
        out["TERM"] = kore_term
    elif (xterm_kore_ready if xterm_kore_ready is not None else _xterm_kore_ready(src_base)):
        out["TERM"] = "xterm-kore"
    else:
        out["TERM"] = "xterm-256color"
    out["COLORTERM"] = "truecolor"
    out["TERM_PROGRAM"] = "kore"
    out["TERM_PROGRAM_VERSION"] = _kore_version()
    if include_base:
        out.setdefault("LANG", "en_US.UTF-8")

    # Identity & routing anchors
    if eff_backend == "native-pty":
        out["KORE_PTY_NAME"] = session_name
    out["KORE_SESSION"] = session_name
    out["KORE_SESSION_ID"] = eff_entity
    out["KORE_ENTITY_ID"] = eff_entity
    out["KORE_BLOCK"] = eff_block
    out["KORE_BACKEND"] = eff_backend

    if eff_node_ip:
        out["KORE_NODE"] = eff_node_ip
        out["KORE_NODE_IP"] = eff_node_ip
    if eff_node_label:
        out["KORE_NODE_LABEL"] = eff_node_label
    if eff_server_url:
        out["KORE_SERVER"] = eff_server_url
        out["KORE_SERVER_URL"] = eff_server_url
    if eff_wb_token:
        out["KORE_WB_TOKEN"] = eff_wb_token
    if osc7577_token:
        out["OSC7577_TOKEN"] = osc7577_token
        out["KORE_OSC7577_TOKEN"] = osc7577_token
    if eff_ssh_sock:
        out["SSH_AUTH_SOCK"] = eff_ssh_sock
    if eff_hosts:
        out["KORE_HOSTS"] = eff_hosts

    # Prepend KORE_BIN_DIR to PATH so `kore` / `kore-open` always resolve cleanly.
    cur_path = str(extra.get("PATH") or src_base.get("PATH") or "")
    eff_path = cur_path
    if eff_bin_dir:
        out["KORE_BIN_DIR"] = eff_bin_dir
        if os.path.isabs(eff_bin_dir):
            path_parts = [p for p in cur_path.split(":") if p]
            if eff_bin_dir not in path_parts:
                eff_path = f"{eff_bin_dir}:{cur_path}" if cur_path else eff_bin_dir
                out["PATH"] = eff_path
            elif include_base and cur_path:
                out["PATH"] = cur_path

    # BROWSER=kore-open only if unset, KORE_BROWSER != off, and kore-open exists.
    kore_browser_opt = (
        str(extra.get("KORE_BROWSER") or "").strip().lower()
        or str(src_base.get("KORE_BROWSER") or "").strip().lower()
    )
    if kore_browser_opt in _FALSEY_ENV:
        if include_base and "BROWSER" not in extra and out.get("BROWSER") == "kore-open":
            out.pop("BROWSER", None)
    else:
        existing_browser = (
            str(extra.get("BROWSER") or "").strip()
            or str(src_base.get("BROWSER") or "").strip()
        )
        has_kore_open = (
            kore_open_exists
            if kore_open_exists is not None
            else _kore_open_exists(eff_bin_dir, eff_path)
        )
        if not existing_browser and has_kore_open:
            out["BROWSER"] = "kore-open"

    if provider:
        out.update(provider_env_overrides(provider))

    # Apply explicit caller overrides last (preserving KORE_HOSTS byte cap and PATH prepend).
    for k, v in extra.items():
        if k == "KORE_HOSTS":
            capped = _cap_kore_hosts(v)
            if capped:
                out["KORE_HOSTS"] = capped
        elif k == "PATH" and eff_bin_dir and os.path.isabs(eff_bin_dir):
            parts = [p for p in v.split(":") if p]
            out["PATH"] = v if eff_bin_dir in parts else (f"{eff_bin_dir}:{v}" if v else eff_bin_dir)
        else:
            out[k] = v

    return out


_SHELL_INIT_BASH = r'''# Kore lightweight shell integration (OSC 7 CWD + OSC 133 prompt marks)
[[ $- == *i* ]] || return 0
[ "${KORE_SHELL_INTEGRATION:-1}" = "0" ] && return 0
[ -n "${VSCODE_SHELL_INTEGRATION-}${GHOSTTY_RESOURCES_DIR-}${KITTY_SHELL_INTEGRATION-}${__KORE_SHELL_INIT-}" ] && return 0
__KORE_SHELL_INIT=1
__kore_cmd_ran=0
__kore_osc7() {
  local host="${HOSTNAME:-$(hostname 2>/dev/null)}"
  local pwd_enc="${PWD//%/%25}"
  pwd_enc="${pwd_enc// /%20}"
  pwd_enc="${pwd_enc//#/%23}"
  pwd_enc="${pwd_enc//\?/%3F}"
  printf '\033]7;file://%s%s\007' "$host" "$pwd_enc"
}
__kore_precmd() {
  local rc=$?
  if [ "$__kore_cmd_ran" = "1" ]; then
    printf '\033]133;D;%s\007' "$rc"
    __kore_cmd_ran=0
  fi
  __kore_osc7
  printf '\033]133;A\007'
  return "$rc"
}
if (( BASH_VERSINFO[0] > 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] >= 4) )); then
  PS0="${PS0-}"$'\033]133;C\007'
fi
__kore_prev_debug_trap="$(trap -p DEBUG 2>/dev/null | sed -n "s/^trap -- '\(.*\)' DEBUG$/\1/p")"
__kore_debug_trap() {
  local __kore_rc=$?
  if [ -z "${COMP_LINE-}" ] && [ "${BASH_COMMAND-}" != "__kore_precmd" ]; then
    if [ "$__kore_cmd_ran" = "0" ]; then
      __kore_cmd_ran=1
      if (( BASH_VERSINFO[0] < 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] < 4) )); then
        printf '\033]133;C\007'
      fi
    fi
  fi
  if [ -n "${__kore_prev_debug_trap-}" ]; then
    eval "$__kore_prev_debug_trap"
  fi
  return "$__kore_rc"
}
trap '__kore_debug_trap' DEBUG
PS1="${PS1-}\[\033]133;B\007\]"
if [[ "$(declare -p PROMPT_COMMAND 2>/dev/null)" == "declare -a"* ]]; then
  PROMPT_COMMAND+=(__kore_precmd)
else
  __kore_pc="${PROMPT_COMMAND-}"
  while [[ "$__kore_pc" == \;* || "$__kore_pc" == [[:space:]]* ]]; do __kore_pc="${__kore_pc#?}"; done
  while [[ "$__kore_pc" == *\; || "$__kore_pc" == *[[:space:]] ]]; do __kore_pc="${__kore_pc%?}"; done
  PROMPT_COMMAND="__kore_precmd${__kore_pc:+;$__kore_pc}"
  unset __kore_pc
fi
'''

_SHELL_INIT_ZSH = r'''# Kore lightweight shell integration (OSC 7 CWD + OSC 133 prompt marks)
[[ -o interactive ]] || return 0
[[ "${KORE_SHELL_INTEGRATION:-1}" == "0" ]] && return 0
[[ -n "${VSCODE_SHELL_INTEGRATION-}${GHOSTTY_RESOURCES_DIR-}${KITTY_SHELL_INTEGRATION-}${__KORE_SHELL_INIT-}" ]] && return 0
__KORE_SHELL_INIT=1
__kore_cmd_ran=0
autoload -Uz add-zsh-hook
__kore_precmd() {
  local rc=$?
  if (( __kore_cmd_ran )); then
    printf '\033]133;D;%s\007' "$rc"
    __kore_cmd_ran=0
  fi
  local pwd_enc="${PWD//%/%25}"
  pwd_enc="${pwd_enc// /%20}"
  pwd_enc="${pwd_enc//#/%23}"
  pwd_enc="${pwd_enc//\?/%3F}"
  printf '\033]7;file://%s%s\007' "${HOST:-$(hostname 2>/dev/null)}" "$pwd_enc"
  printf '\033]133;A\007'
  return "$rc"
}
__kore_preexec() {
  __kore_cmd_ran=1
  printf '\033]133;C\007'
}
PROMPT="${PROMPT}"$'%{\033]133;B\007%}'
add-zsh-hook precmd __kore_precmd
add-zsh-hook preexec __kore_preexec
'''

_SHELL_INIT_FISH = r'''# Kore lightweight shell integration (OSC 7 CWD + OSC 133 prompt marks)
if status is-interactive; and test "$KORE_SHELL_INTEGRATION" != "0"; and not set -q VSCODE_SHELL_INTEGRATION; and not set -q GHOSTTY_RESOURCES_DIR; and not set -q KITTY_SHELL_INTEGRATION; and not set -q __KORE_SHELL_INIT
  set -g __KORE_SHELL_INIT 1
  function __kore_postexec --on-event fish_postexec
    printf '\033]133;D;%s\007' $status
  end
  function __kore_preexec --on-event fish_preexec
    printf '\033]133;C\007'
  end
  function __kore_prompt --on-event fish_prompt
    set -l pwd_enc (string replace -a '%' '%25' -- "$PWD" | string replace -a ' ' '%20' | string replace -a '#' '%23' | string replace -a '?' '%3F')
    printf '\033]7;file://%s%s\007' "$hostname" "$pwd_enc"
    printf '\033]133;A\007'
    printf '\033]133;B\007'
  end
end
'''


def render_shell_init(shell: str) -> str:
    """Return lightweight guarded OSC 7 + OSC 133 shell integration snippet for bash/zsh/fish."""
    norm = os.path.basename(str(shell or "").strip()).lower()
    if norm == "bash":
        return _SHELL_INIT_BASH
    if norm == "zsh":
        return _SHELL_INIT_ZSH
    if norm == "fish":
        return _SHELL_INIT_FISH
    raise ValueError(f"unsupported shell {shell!r}; expected one of: bash, zsh, fish")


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
