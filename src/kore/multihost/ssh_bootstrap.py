"""Native `ssh://` config parser, remote bootstrapper, multi-endpoint failover & host registry.

Pure Python standard library only.

Implements:
- REX-25: `~/.ssh/config` parser (ProxyJump, ProxyCommand, Include, wildcards), short `/tmp`
  ControlSocket (<96B avoiding 104B `sun_path` limit & spaces, disabling user ControlMaster),
  MFA-friendly timeouts, dry-run remote install command preview, `--tarball-file` offline
  stdlib tarball bootstrap, and `systemd --user` linger setup.
- REX-26: Ordered multi-endpoint failover (`unix://` -> HTTPS/Tailnet -> `ssh://`, skipping
  missing local Unix sockets), bare hostname probe expansion, `server_id` deduplication
  ("Same server as <primary>"), and persisted explicit host suspend/disconnect state.
"""
from __future__ import annotations

import dataclasses
import fnmatch
import glob
import hashlib
import http.client
import json
import os
import re
import secrets
import shlex
import socket
import ssl
import subprocess
import tarfile
import tempfile
import threading
import time
from dataclasses import dataclass, field
from typing import Any, Callable
from urllib.parse import urlsplit

_MAX_SOCK_BYTES = 95  # strictly < 96 bytes (safe under macOS 104B and Linux 108B sun_path)
_SSH_URI_RE = re.compile(
    r"^ssh://(?:(?P<user>[A-Za-z0-9._-]+)@)?(?P<host>\[[^\]]+\]|[A-Za-z0-9._-]+)"
    r"(?::(?P<port>\d{1,5}))?(?P<socket>/.*)?$"
)
_SAFE_ALIAS_RE = re.compile(r"[^A-Za-z0-9_.-]+")


# ----------------------------------------------------------------- REX-25: ~/.ssh/config


@dataclass
class SshHostConfig:
    alias: str
    hostname: str
    user: str = ""
    port: int = 22
    identity_files: list[str] = field(default_factory=list)
    proxy_jump: str = ""
    proxy_command: str = ""


def _split_ssh_kv(line: str) -> tuple[str, str]:
    stripped = line.strip()
    if not stripped or stripped.startswith("#"):
        return "", ""
    # OpenSSH supports both `Key Value` and `Key=Value`
    m = re.match(r"^([A-Za-z0-9_-]+)\s*(?:=\s*|\s+)(.*)$", stripped)
    if not m:
        return "", ""
    key = m.group(1).lower()
    val = m.group(2).strip()
    if len(val) >= 2 and val[0] == val[-1] and val[0] in ('"', "'"):
        val = val[1:-1]
    return key, val


def _read_ssh_blocks(
    path: str,
    *,
    _depth: int = 0,
    _seen: set[str] | None = None,
) -> list[tuple[list[str], dict[str, list[str]]]]:
    """Parse an OpenSSH config file (following Include directives) into ordered Host blocks."""
    if _depth > 8:
        return []
    expanded = os.path.expanduser(path)
    real = os.path.realpath(expanded)
    seen = _seen if _seen is not None else set()
    if real in seen or not os.path.isfile(expanded):
        return []
    seen.add(real)

    blocks: list[tuple[list[str], dict[str, list[str]]]] = []
    cur_patterns: list[str] = ["*"]
    cur_opts: dict[str, list[str]] = {}
    base_dir = os.path.dirname(expanded)

    def _flush() -> None:
        if cur_opts:
            blocks.append((list(cur_patterns), {k: list(v) for k, v in cur_opts.items()}))

    try:
        with open(expanded, encoding="utf-8", errors="replace") as fh:
            for raw in fh:
                key, val = _split_ssh_kv(raw)
                if not key:
                    continue
                if key == "include":
                    _flush()
                    cur_opts = {}
                    for pat in shlex.split(val):
                        if not os.path.isabs(pat) and not pat.startswith("~"):
                            pat = os.path.join(base_dir, pat)
                        for inc_file in sorted(glob.glob(os.path.expanduser(pat))):
                            blocks.extend(_read_ssh_blocks(inc_file, _depth=_depth + 1, _seen=seen))
                    continue
                if key == "host":
                    _flush()
                    cur_patterns = shlex.split(val) if val else ["*"]
                    cur_opts = {}
                    continue
                if key == "match":
                    # Stop attributing subsequent Match directives to the previous Host block
                    _flush()
                    cur_patterns = []
                    cur_opts = {}
                    continue
                if cur_patterns:
                    cur_opts.setdefault(key, []).append(val)
        _flush()
    except OSError:
        pass
    return blocks


def _host_matches_patterns(alias: str, patterns: list[str]) -> bool:
    matched = False
    for pat in patterns:
        if pat.startswith("!"):
            if fnmatch.fnmatchcase(alias, pat[1:]):
                return False
        elif fnmatch.fnmatchcase(alias, pat):
            matched = True
    return matched


def _resolve_options_for_alias(
    alias: str,
    blocks: list[tuple[list[str], dict[str, list[str]]]],
) -> SshHostConfig:
    """Apply OpenSSH first-match-wins semantics across all matching Host blocks."""
    hostname = ""
    user = ""
    port = 22
    port_set = False
    identities: list[str] = []
    proxy_jump = ""
    proxy_command = ""

    for patterns, opts in blocks:
        if not _host_matches_patterns(alias, patterns):
            continue
        if not hostname and "hostname" in opts:
            hostname = opts["hostname"][0]
        if not user and "user" in opts:
            user = opts["user"][0]
        if not port_set and "port" in opts:
            try:
                p = int(opts["port"][0])
                if 1 <= p <= 65535:
                    port = p
                    port_set = True
            except ValueError:
                pass
        if "identityfile" in opts:
            for ident in opts["identityfile"]:
                exp = os.path.expanduser(ident)
                if exp not in identities:
                    identities.append(exp)
        if not proxy_jump and "proxyjump" in opts:
            pj = opts["proxyjump"][0]
            proxy_jump = "" if pj.lower() == "none" else pj
        if not proxy_command and "proxycommand" in opts:
            pc = opts["proxycommand"][0]
            proxy_command = "" if pc.lower() == "none" else pc

    eff_host = (hostname or alias).replace("%h", alias)
    return SshHostConfig(
        alias=alias,
        hostname=eff_host,
        user=user,
        port=port,
        identity_files=identities,
        proxy_jump=proxy_jump,
        proxy_command=proxy_command,
    )


def parse_ssh_config(path: str = "~/.ssh/config") -> dict[str, SshHostConfig]:
    """Parse `~/.ssh/config` into `{alias: SshHostConfig}` for every concrete Host alias."""
    blocks = _read_ssh_blocks(path)
    concrete_aliases: list[str] = []
    seen: set[str] = set()
    for patterns, _ in blocks:
        for pat in patterns:
            if not pat or pat.startswith("!") or any(ch in pat for ch in "*?[]"):
                continue
            if pat not in seen:
                seen.add(pat)
                concrete_aliases.append(pat)
    return {alias: _resolve_options_for_alias(alias, blocks) for alias in concrete_aliases}


def _validate_no_ctrl(val: str, field_name: str) -> str:
    s = str(val or "")
    if any(ch in s for ch in ("\r", "\n", "\x00")):
        raise ValueError(f"{field_name} must not contain CR, LF, or NUL bytes")
    return s


def parse_ssh_uri(ssh_uri: str) -> tuple[str, str, int | None, str]:
    """Parse `ssh://[USER@]HOST[:PORT][/SOCKET]` or bare `[USER@]HOST` into (user, host, port, sock)."""
    raw = (ssh_uri or "").strip()
    if not raw:
        raise ValueError("empty ssh target")
    if any(ch in raw for ch in ("\r", "\n", "\x00")):
        raise ValueError(f"invalid ssh target: {ssh_uri!r}")
    if raw.startswith("ssh://"):
        m = _SSH_URI_RE.match(raw)
        if not m:
            raise ValueError(f"invalid ssh URI: {ssh_uri!r}")
        user = m.group("user") or ""
        host = m.group("host").strip("[]")
        if not host or host.startswith("-") or user.startswith("-"):
            raise ValueError(f"invalid ssh URI (leading '-' rejected): {ssh_uri!r}")
        port_s = m.group("port")
        port = int(port_s) if port_s else None
        if port is not None and not (1 <= port <= 65535):
            raise ValueError(f"invalid ssh port: {port}")
        sock = m.group("socket") or ""
        return user, host, port, sock
    # Bare [user@]host[:port]
    user = ""
    rest = raw
    if "@" in rest:
        user, rest = rest.split("@", 1)
    port = None
    if ":" in rest and not rest.startswith("["):
        h, p = rest.rsplit(":", 1)
        if p.isdigit():
            rest = h
            port = int(p)
    if not rest or rest.startswith("-") or user.startswith("-"):
        raise ValueError(f"invalid ssh target: {ssh_uri!r}")
    return user, rest, port, ""


def resolve_ssh_host(ssh_uri: str, *, config_path: str = "~/.ssh/config") -> SshHostConfig:
    """Resolve an `ssh://` URI or alias against `~/.ssh/config` (URI overrides config)."""
    uri_user, alias, uri_port, _ = parse_ssh_uri(ssh_uri)
    blocks = _read_ssh_blocks(config_path)
    cfg = _resolve_options_for_alias(alias, blocks)
    if uri_user:
        cfg.user = uri_user
    if uri_port is not None:
        cfg.port = uri_port
    return cfg


def short_control_socket(alias: str, runtime_dir: str) -> str:
    """Generate a Unix ControlSocket path guaranteed < 96 bytes (avoids 104B sun_path limit).

    Also avoids directories containing spaces (e.g. macOS `Application Support`) by falling
    back to `/tmp` with a deterministic hash suffix.
    """
    safe_alias = _SAFE_ALIAS_RE.sub("_", (alias or "host").strip())[:24] or "host"
    digest = hashlib.sha256(f"{runtime_dir}|{alias}|{os.getuid()}".encode("utf-8")).hexdigest()[:12]
    base_dir = (runtime_dir or "").strip() or tempfile.gettempdir()
    candidate = os.path.join(base_dir, f"kssh-{safe_alias}-{digest}.sock")
    if len(candidate.encode("utf-8")) <= _MAX_SOCK_BYTES and " " not in candidate:
        return candidate
    # Fallback to /tmp with compact fixed-length name (< 36 bytes)
    tmp_dir = "/tmp" if os.path.isdir("/tmp") else tempfile.gettempdir()
    short = os.path.join(tmp_dir, f"kssh-{os.getuid()}-{digest}.sock")
    if len(short.encode("utf-8")) <= _MAX_SOCK_BYTES and " " not in short:
        return short
    return f"/tmp/ks-{digest}.sock"


def build_ssh_command(
    ssh_uri: str,
    *,
    config_path: str = "~/.ssh/config",
    runtime_dir: str = "",
    use_control_socket: bool = False,
    batch_mode: bool = False,
    connect_timeout_s: int = 15,
    mfa_friendly: bool = True,
    remote_cmd: str = "",
) -> list[str]:
    """Construct an `ssh` argv that disables user ControlMaster, applies short ControlSocket,
    honors ProxyJump/ProxyCommand, and uses MFA-friendly timeouts."""
    cfg = resolve_ssh_host(ssh_uri, config_path=config_path)
    cmd = [
        "ssh",
        "-o", f"ConnectTimeout={max(5, int(connect_timeout_s))}",
        "-o", "ServerAliveInterval=15",
        "-o", "ServerAliveCountMax=3",
        "-o", "StrictHostKeyChecking=accept-new",
    ]
    if batch_mode:
        cmd.extend(["-o", "BatchMode=yes"])
    elif mfa_friendly:
        # Allow interactive keyboard-interactive / MFA challenges without replaying OTPs
        cmd.extend([
            "-o", "BatchMode=no",
            "-o", "NumberOfPasswordPrompts=1",
            "-o", "ConnectionAttempts=2",
        ])

    # Explicitly override user's ControlMaster to prevent hijacking / stale mux errors
    if use_control_socket:
        ctl = short_control_socket(cfg.alias, runtime_dir or tempfile.gettempdir())
        cmd.extend([
            "-o", "ControlMaster=auto",
            "-o", f"ControlPath={ctl}",
            "-o", "ControlPersist=60s",
        ])
    else:
        cmd.extend([
            "-o", "ControlMaster=no",
            "-o", "ControlPath=none",
        ])

    if cfg.hostname.startswith("-") or cfg.user.startswith("-") or cfg.proxy_jump.startswith("-"):
        raise ValueError("ssh host/user/proxy_jump must not start with '-'")
    if cfg.proxy_jump:
        cmd.extend(["-J", cfg.proxy_jump])
    if cfg.proxy_command:
        cmd.extend(["-o", f"ProxyCommand={cfg.proxy_command}"])
    if cfg.port != 22:
        cmd.extend(["-p", str(cfg.port)])
    for ident in cfg.identity_files:
        cmd.extend(["-i", ident])

    target = f"{cfg.user}@{cfg.hostname}" if cfg.user else cfg.hostname
    cmd.extend(["--", target])
    if remote_cmd:
        cmd.append(remote_cmd)
    return cmd


def pack_offline_tarball(output_path: str, src_root: str | None = None) -> str:
    """Package Kore's pure-stdlib Python source into a `.tar.gz` for offline `--tarball-file` bootstrap."""
    if src_root is None:
        # Locate `src/kore` relative to this file
        src_root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    src_root = os.path.abspath(src_root)
    if not os.path.isdir(src_root):
        raise FileNotFoundError(f"kore source directory not found: {src_root}")
    out_abs = os.path.abspath(output_path)
    os.makedirs(os.path.dirname(out_abs) or ".", exist_ok=True)
    tmp_out = f"{out_abs}.tmp.{os.getpid()}"

    def _filter(ti: tarfile.TarInfo) -> tarfile.TarInfo | None:
        parts = ti.name.split("/")
        if "__pycache__" in parts or "node_modules" in parts or "web" in parts:
            return None
        if ti.name.endswith((".pyc", ".pyo")):
            return None
        return ti

    try:
        with tarfile.open(tmp_out, "w:gz") as tf:
            tf.add(src_root, arcname="kore", filter=_filter)
        os.replace(tmp_out, out_abs)
    except Exception:
        try:
            os.unlink(tmp_out)
        except OSError:
            pass
        raise
    return out_abs


def _render_user_systemd_unit(*, server_url: str, reverse: bool) -> str:
    rev_flag = " --reverse" if reverse else ""
    return (
        "[Unit]\n"
        "Description=Kore Client Agent (user)\n"
        "After=network-online.target\n\n"
        "[Service]\n"
        "Type=simple\n"
        "EnvironmentFile=%h/.kore/agent.env\n"
        f"ExecStart=/usr/bin/env python3 %h/.local/share/kore/kore/kore-agent.py{rev_flag}\n"
        "Restart=always\n"
        "RestartSec=3\n\n"
        "[Install]\n"
        "WantedBy=default.target\n"
    )


def build_bootstrap_plan(
    ssh_uri: str,
    *,
    server_url: str,
    agent_token: str,
    reverse: bool = True,
    offline_tarball: str = "",
) -> list[str]:
    """Build an ordered preview list of remote shell commands to bootstrap a Kore agent.

    Token value is kept redacted in preview strings (never printed verbatim in logs/UI).
    """
    _validate_no_ctrl(server_url, "server_url")
    _validate_no_ctrl(agent_token, "agent_token")
    cfg = resolve_ssh_host(ssh_uri)
    if cfg.hostname.startswith("-") or cfg.user.startswith("-"):
        raise ValueError("ssh host/user must not start with '-'")
    target = f"{cfg.user}@{cfg.hostname}" if cfg.user else cfg.hostname
    q_url = shlex.quote(server_url)
    rev_flag = " --reverse" if reverse else ""
    token_hint = "<KORE_AGENT_TOKEN>" if agent_token else "<EMPTY>"

    steps: list[str] = [
        "python3 -c 'import sys; assert sys.version_info >= (3, 8), sys.version; print(sys.version.split()[0])'",
        "mkdir -p \"$HOME/.local/share/kore\" \"$HOME/.kore\" \"$HOME/.kore/staging\" \"$HOME/.config/systemd/user\" && chmod 700 \"$HOME/.kore\" \"$HOME/.kore/staging\"",
    ]
    if offline_tarball:
        _validate_no_ctrl(offline_tarball, "offline_tarball")
        tb_name = os.path.basename(offline_tarball)
        steps.append(
            f"# upload local offline tarball {shlex.quote(offline_tarball)} -> {target}:~/.kore/staging/{shlex.quote(tb_name)} (mode 0700 dir)"
        )
        steps.append(
            f'tar -xzf "$HOME/.kore/staging/"{shlex.quote(tb_name)} -C "$HOME/.local/share/kore" '
            f'&& rm -f "$HOME/.kore/staging/"{shlex.quote(tb_name)}'
        )
    else:
        steps.append(
            "command -v kore >/dev/null 2>&1 || "
            "python3 -m pip install --user --no-deps kore-workbench || "
            "echo 'provide --tarball-file for air-gapped install'"
        )

    steps.append(
        f"umask 077 && printf 'KORE_BRIDGE_URL=%s\\nKORE_AGENT_TOKEN=%s\\nKORE_AGENT_REVERSE=%s\\n' "
        f"{q_url} {shlex.quote(token_hint)} {'1' if reverse else '0'} > \"$HOME/.kore/agent.env\""
    )
    steps.append(
        "if command -v systemctl >/dev/null 2>&1 && systemctl --user status >/dev/null 2>&1; then "
        "systemctl --user daemon-reload && systemctl --user enable --now kore-agent.service && "
        "(loginctl enable-linger \"$USER\" 2>/dev/null || true); "
        f"else nohup env KORE_BRIDGE_URL={q_url} KORE_AGENT_REVERSE={'1' if reverse else '0'} "
        f"python3 \"$HOME/.local/share/kore/kore/kore-agent.py\"{rev_flag} >\"$HOME/.kore/agent.log\" 2>&1 & fi"
    )
    return steps


def bootstrap_remote_host(
    ssh_uri: str,
    *,
    server_url: str,
    agent_token: str,
    reverse: bool = True,
    dry_run: bool = False,
    offline_tarball: str = "",
    config_path: str = "~/.ssh/config",
    runtime_dir: str = "",
    mfa_timeout_s: int = 300,
) -> dict[str, Any]:
    """Bootstrap a remote host over `ssh://` (or preview commands when `dry_run=True`)."""
    _validate_no_ctrl(server_url, "server_url")
    _validate_no_ctrl(agent_token, "agent_token")
    cfg = resolve_ssh_host(ssh_uri, config_path=config_path)
    if cfg.hostname.startswith("-") or cfg.user.startswith("-") or cfg.proxy_jump.startswith("-"):
        raise ValueError("ssh host/user/proxy_jump must not start with '-'")
    ctl_sock = short_control_socket(cfg.alias, runtime_dir or tempfile.gettempdir())
    commands = build_bootstrap_plan(
        ssh_uri,
        server_url=server_url,
        agent_token=agent_token,
        reverse=reverse,
        offline_tarball=offline_tarball,
    )
    unit_text = _render_user_systemd_unit(server_url=server_url, reverse=reverse)
    if dry_run:
        return {
            "ok": True,
            "dry_run": True,
            "ssh_uri": ssh_uri,
            "host": dataclasses.asdict(cfg),
            "control_socket": ctl_sock,
            "reverse": reverse,
            "offline_tarball": offline_tarball,
            "commands": commands,
            "systemd_unit": unit_text,
        }

    stage_rel = ""
    remote_tb = "kore-offline.tar.gz"
    if offline_tarball:
        if not os.path.isfile(offline_tarball):
            return {"ok": False, "error": f"offline tarball not found: {offline_tarball}"}
        tb_name = os.path.basename(offline_tarball)
        if not tb_name or tb_name in (".", "..") or tb_name.startswith("-") or any(c in tb_name for c in "\r\n\x00/"):
            return {"ok": False, "error": f"invalid tarball filename: {tb_name!r}"}
        stage_tag = f"stage-{secrets.token_hex(8)}"
        stage_rel = f".kore/staging/{stage_tag}"
        # Create private 0700 staging directory under $HOME before scp upload
        mkdir_cmd = build_ssh_command(
            ssh_uri,
            config_path=config_path,
            runtime_dir=runtime_dir,
            remote_cmd=f'umask 077 && mkdir -p "$HOME/.kore" "$HOME/{stage_rel}" && chmod 700 "$HOME/.kore" "$HOME/.kore/staging" "$HOME/{stage_rel}"',
        )
        r_mk = subprocess.run(mkdir_cmd, capture_output=True, text=True, timeout=mfa_timeout_s)
        if r_mk.returncode != 0:
            return {"ok": False, "error": f"remote staging dir creation failed: {r_mk.stderr.strip() or r_mk.stdout.strip()}"}

        target = f"{cfg.user}@{cfg.hostname}" if cfg.user else cfg.hostname
        scp_cmd = [
            "scp",
            "-o", "ControlMaster=no",
            "-o", "ControlPath=none",
            "-o", "StrictHostKeyChecking=accept-new",
        ]
        if cfg.port != 22:
            scp_cmd.extend(["-P", str(cfg.port)])
        if cfg.proxy_jump:
            scp_cmd.extend(["-J", cfg.proxy_jump])
        if cfg.proxy_command:
            scp_cmd.extend(["-o", f"ProxyCommand={cfg.proxy_command}"])
        for ident in cfg.identity_files:
            scp_cmd.extend(["-i", ident])
        # Use fixed safe remote filename inside randomized private stage_rel to prevent legacy scp shell injection
        scp_cmd.extend(["--", offline_tarball, f"{target}:{stage_rel}/{remote_tb}"])
        r_scp = subprocess.run(scp_cmd, capture_output=True, text=True, timeout=mfa_timeout_s)
        if r_scp.returncode != 0:
            return {"ok": False, "error": f"scp tarball failed: {r_scp.stderr.strip() or r_scp.stdout.strip()}"}

    # Randomized heredoc delimiters + shlex.quote values prevent heredoc breakout & shell injection
    env_eof = f"KORE_ENV_EOF_{secrets.token_hex(8)}"
    unit_eof = f"KORE_UNIT_EOF_{secrets.token_hex(8)}"
    q_url = shlex.quote(server_url)
    q_tok = shlex.quote(agent_token)
    extract_step = (
        f'tar -xzf "$HOME/{stage_rel}/{remote_tb}" -C "$HOME/.local/share/kore" '
        f'&& rm -rf "$HOME/{stage_rel}"'
        if offline_tarball and stage_rel else "true"
    )

    # Run bootstrap script via stdin (avoids putting agent_token in remote argv / ps output!)
    remote_script = "\n".join([
        "set -e",
        "python3 -c 'import sys; assert sys.version_info >= (3, 8)'",
        'mkdir -p "$HOME/.local/share/kore" "$HOME/.kore" "$HOME/.config/systemd/user"',
        'chmod 700 "$HOME/.kore"',
        extract_step,
        "umask 077",
        f'cat > "$HOME/.kore/agent.env" <<\'{env_eof}\'',
        f"KORE_BRIDGE_URL={q_url}",
        f"KORE_AGENT_TOKEN={q_tok}",
        f"KORE_AGENT_REVERSE={'1' if reverse else '0'}",
        env_eof,
        f'cat > "$HOME/.config/systemd/user/kore-agent.service" <<\'{unit_eof}\'',
        unit_text.rstrip("\n"),
        unit_eof,
        "if command -v systemctl >/dev/null 2>&1 && systemctl --user status >/dev/null 2>&1; then",
        "  systemctl --user daemon-reload",
        "  systemctl --user enable --now kore-agent.service",
        '  loginctl enable-linger "$USER" 2>/dev/null || true',
        "else",
        '  set -a; . "$HOME/.kore/agent.env"; set +a',
        f'  nohup python3 "$HOME/.local/share/kore/kore/kore-agent.py"{" --reverse" if reverse else ""} >"$HOME/.kore/agent.log" 2>&1 &',
        "fi",
        "echo KORE_BOOTSTRAP_OK",
    ]) + "\n"

    ssh_cmd = build_ssh_command(
        ssh_uri,
        config_path=config_path,
        runtime_dir=runtime_dir,
        remote_cmd="sh -s",
    )
    r = subprocess.run(ssh_cmd, input=remote_script, capture_output=True, text=True, timeout=mfa_timeout_s)
    if r.returncode != 0 or "KORE_BOOTSTRAP_OK" not in r.stdout:
        return {
            "ok": False,
            "rc": r.returncode,
            "stdout": r.stdout[-2000:],
            "stderr": r.stderr[-2000:],
            "error": r.stderr.strip() or f"remote bootstrap exited {r.returncode}",
        }
    return {
        "ok": True,
        "dry_run": False,
        "ssh_uri": ssh_uri,
        "host": dataclasses.asdict(cfg),
        "control_socket": ctl_sock,
        "stdout": r.stdout[-2000:],
    }


# ----------------------------------------------------------------- REX-26: Failover, Dedup, Suspend


def expand_bare_hostname(host: str) -> list[str]:
    """Expand a bare hostname into ordered probe candidates (`https:443` -> `https:7297` -> `http:7297`)."""
    h = (host or "").strip()
    if not h:
        return []
    if "://" in h:
        return [h]
    return [f"https://{h}:443", f"https://{h}:7297", f"http://{h}:7297"]


def probe_endpoint(
    endpoint: str,
    *,
    timeout: float = 2.0,
    probe_fn: Callable[[str, float], tuple[bool, str]] | None = None,
) -> tuple[bool, str]:
    """Probe a single endpoint (`unix://`, `http://`, `https://`, `ssh://`).

    Automatically skips `unix://` endpoints whose local socket file does not exist.
    """
    ep = (endpoint or "").strip()
    if not ep:
        return False, "empty endpoint"
    if probe_fn is not None:
        return probe_fn(ep, timeout)

    if ep.startswith("unix://"):
        sock_path = ep[len("unix://"):]
        if not sock_path or not os.path.exists(sock_path):
            return False, f"unix socket not present: {sock_path}"
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.settimeout(timeout)
        try:
            s.connect(sock_path)
            return True, "ok"
        except OSError as exc:
            return False, str(exc)
        finally:
            s.close()

    if ep.startswith("ssh://"):
        try:
            cfg = resolve_ssh_host(ep)
            s = socket.create_connection((cfg.hostname, cfg.port), timeout=timeout)
            s.close()
            return True, "tcp reachable"
        except Exception as exc:  # noqa: BLE001
            return False, str(exc)

    if ep.startswith(("http://", "https://", "ws://", "wss://")):
        u = urlsplit(ep)
        scheme = u.scheme.lower()
        host = u.hostname or ""
        if not host:
            return False, "missing host"
        use_tls = scheme in ("https", "wss")
        port = u.port or (443 if use_tls else 80)
        try:
            if use_tls:
                ctx = ssl.create_default_context()
                conn: http.client.HTTPConnection = http.client.HTTPSConnection(host, port, timeout=timeout, context=ctx)
            else:
                conn = http.client.HTTPConnection(host, port, timeout=timeout)
            try:
                conn.request("GET", "/ping")
                resp = conn.getresponse()
                resp.read()
                if resp.status < 500:
                    return True, f"HTTP {resp.status}"
                return False, f"HTTP {resp.status}"
            finally:
                conn.close()
        except Exception as exc:  # noqa: BLE001
            return False, str(exc)

    return False, f"unsupported scheme: {ep}"


def resolve_best_endpoint(
    endpoints: list[str],
    *,
    timeout: float = 2.0,
    probe_fn: Callable[[str, float], tuple[bool, str]] | None = None,
) -> tuple[str | None, list[dict[str, Any]]]:
    """Try ordered endpoints (`unix://` -> HTTPS/Tailnet -> `ssh://`) and return the first live one."""
    expanded: list[str] = []
    for raw in endpoints:
        expanded.extend(expand_bare_hostname(raw))
    attempts: list[dict[str, Any]] = []
    for ep in expanded:
        ok, detail = probe_endpoint(ep, timeout=timeout, probe_fn=probe_fn)
        attempts.append({"endpoint": ep, "ok": ok, "detail": detail})
        if ok:
            return ep, attempts
    return None, attempts


@dataclass
class HostEntry:
    alias: str
    endpoints: list[str] = field(default_factory=list)
    node_ip: str = ""
    server_id: str = ""
    suspended: bool = False
    last_endpoint: str = ""
    updated_at: float = 0.0

    def to_dict(self) -> dict[str, Any]:
        return {
            "alias": self.alias,
            "endpoints": list(self.endpoints),
            "node_ip": self.node_ip,
            "server_id": self.server_id,
            "suspended": bool(self.suspended),
            "last_endpoint": self.last_endpoint,
            "updated_at": self.updated_at,
        }

    @classmethod
    def from_dict(cls, raw: dict[str, Any]) -> "HostEntry":
        return cls(
            alias=str(raw.get("alias") or ""),
            endpoints=[str(e) for e in (raw.get("endpoints") or []) if str(e).strip()],
            node_ip=str(raw.get("node_ip") or ""),
            server_id=str(raw.get("server_id") or ""),
            suspended=bool(raw.get("suspended", False)),
            last_endpoint=str(raw.get("last_endpoint") or ""),
            updated_at=float(raw.get("updated_at") or 0.0),
        )


class HostRegistry:
    """Persistent multi-endpoint host registry with `server_id` deduplication and explicit suspend."""

    def __init__(self, path: str) -> None:
        self.path = path
        self._lock = threading.RLock()
        self._hosts: dict[str, HostEntry] = {}
        self._suspended_ips: set[str] = set()
        self._mtime_ns: int = -1
        self._size: int = -1
        self._load()

    def _reload_if_changed_locked(self) -> None:
        """Auto-reload `hosts.json` if another process updated or removed it (mtime_ns / size check)."""
        if not self.path:
            return
        try:
            st = os.stat(self.path)
        except FileNotFoundError:
            if self._mtime_ns != -1:
                self._hosts.clear()
                self._suspended_ips.clear()
                self._mtime_ns = -1
                self._size = -1
            return
        except OSError:
            return
        if st.st_mtime_ns != self._mtime_ns or st.st_size != self._size:
            self._load()

    def _load(self) -> None:
        if not self.path or not os.path.isfile(self.path):
            self._hosts.clear()
            self._suspended_ips.clear()
            self._mtime_ns = -1
            self._size = -1
            return
        try:
            st = os.stat(self.path)
            with open(self.path, encoding="utf-8") as fh:
                data = json.load(fh)
        except (OSError, ValueError):
            return
        if not isinstance(data, dict):
            return
        new_hosts: dict[str, HostEntry] = {}
        hosts = data.get("hosts")
        if isinstance(hosts, dict):
            for k, v in hosts.items():
                if isinstance(v, dict):
                    ent = HostEntry.from_dict(v)
                    if not ent.alias:
                        ent.alias = str(k)
                    new_hosts[ent.alias] = ent
        susp = data.get("suspended_nodes")
        new_susp = {str(x).strip() for x in susp if str(x).strip()} if isinstance(susp, list) else set()
        self._hosts = new_hosts
        self._suspended_ips = new_susp
        self._mtime_ns = st.st_mtime_ns
        self._size = st.st_size

    def _save(self) -> None:
        if not self.path:
            return
        os.makedirs(os.path.dirname(os.path.abspath(self.path)), exist_ok=True)
        payload = {
            "hosts": {k: v.to_dict() for k, v in sorted(self._hosts.items())},
            "suspended_nodes": sorted(self._suspended_ips),
        }
        tmp = f"{self.path}.tmp.{os.getpid()}.{threading.get_ident()}"
        with open(tmp, "w", encoding="utf-8") as fh:
            json.dump(payload, fh, ensure_ascii=False, indent=2)
        os.replace(tmp, self.path)
        try:
            st = os.stat(self.path)
            self._mtime_ns = st.st_mtime_ns
            self._size = st.st_size
        except OSError:
            pass

    def put_host(
        self,
        alias: str,
        endpoints: list[str],
        *,
        node_ip: str = "",
        server_id: str = "",
        suspended: bool | None = None,
    ) -> HostEntry:
        clean_alias = (alias or "").strip()
        if not clean_alias:
            raise ValueError("alias required")
        with self._lock:
            self._reload_if_changed_locked()
            prev = self._hosts.get(clean_alias)
            ent = HostEntry(
                alias=clean_alias,
                endpoints=[str(e).strip() for e in endpoints if str(e).strip()],
                node_ip=node_ip or (prev.node_ip if prev else ""),
                server_id=server_id or (prev.server_id if prev else ""),
                suspended=(prev.suspended if prev else False) if suspended is None else bool(suspended),
                last_endpoint=prev.last_endpoint if prev else "",
                updated_at=time.time(),
            )
            self._hosts[clean_alias] = ent
            if ent.node_ip:
                if ent.suspended:
                    self._suspended_ips.add(ent.node_ip)
                else:
                    self._suspended_ips.discard(ent.node_ip)
            self._save()
            return ent

    def remove_host(self, alias: str) -> bool:
        with self._lock:
            self._reload_if_changed_locked()
            ent = self._hosts.pop(alias, None)
            if ent is None:
                return False
            if ent.node_ip:
                self._suspended_ips.discard(ent.node_ip)
            self._save()
            return True

    def suspend_host(self, key: str) -> bool:
        """Explicitly disconnect/suspend a host by alias or node_ip (persisted across restarts)."""
        clean = (key or "").strip()
        if not clean:
            return False
        with self._lock:
            self._reload_if_changed_locked()
            changed = False
            if clean in self._hosts:
                ent = self._hosts[clean]
                ent.suspended = True
                ent.updated_at = time.time()
                if ent.node_ip:
                    self._suspended_ips.add(ent.node_ip)
                changed = True
            for ent in self._hosts.values():
                if ent.node_ip == clean:
                    ent.suspended = True
                    ent.updated_at = time.time()
                    changed = True
            if clean not in self._suspended_ips:
                self._suspended_ips.add(clean)
                changed = True
            if changed:
                self._save()
            return changed

    def resume_host(self, key: str) -> bool:
        """Re-enable a previously suspended host by alias or node_ip."""
        clean = (key or "").strip()
        if not clean:
            return False
        with self._lock:
            self._reload_if_changed_locked()
            changed = False
            if clean in self._hosts:
                ent = self._hosts[clean]
                if ent.suspended:
                    ent.suspended = False
                    ent.updated_at = time.time()
                    changed = True
                if ent.node_ip and ent.node_ip in self._suspended_ips:
                    self._suspended_ips.discard(ent.node_ip)
                    changed = True
            for ent in self._hosts.values():
                if ent.node_ip == clean and ent.suspended:
                    ent.suspended = False
                    ent.updated_at = time.time()
                    changed = True
            if clean in self._suspended_ips:
                self._suspended_ips.discard(clean)
                changed = True
            if changed:
                self._save()
            return changed

    def is_suspended(self, key: str) -> bool:
        clean = (key or "").strip()
        if not clean:
            return False
        with self._lock:
            self._reload_if_changed_locked()
            if clean in self._suspended_ips:
                return True
            ent = self._hosts.get(clean)
            if ent is not None and ent.suspended:
                return True
            for h in self._hosts.values():
                if h.node_ip == clean and h.suspended:
                    return True
            return False

    def deduplicated_view(self) -> list[dict[str, Any]]:
        """Return host entries with `server_id` deduplication annotations.

        Multiple entries sharing the same non-empty `server_id` collapse to a single
        primary active connection; duplicates carry `duplicate_of` and
        `note = "Same server as <primary>"`.
        """
        with self._lock:
            self._reload_if_changed_locked()
            seen_sid: dict[str, str] = {}
            out: list[dict[str, Any]] = []
            for alias in sorted(self._hosts):
                ent = self._hosts[alias]
                row = ent.to_dict()
                row["duplicate_of"] = ""
                row["note"] = ""
                if ent.server_id:
                    primary = seen_sid.get(ent.server_id)
                    if primary is None:
                        seen_sid[ent.server_id] = alias
                    else:
                        row["duplicate_of"] = primary
                        row["note"] = f"Same server as {primary}"
                out.append(row)
            return out

    def active_targets(self) -> list[HostEntry]:
        """Return non-suspended, deduplicated primary hosts."""
        with self._lock:
            self._reload_if_changed_locked()
            seen_sid: set[str] = set()
            result: list[HostEntry] = []
            for alias in sorted(self._hosts):
                ent = self._hosts[alias]
                if ent.suspended or (ent.node_ip and ent.node_ip in self._suspended_ips):
                    continue
                if ent.server_id:
                    if ent.server_id in seen_sid:
                        continue
                    seen_sid.add(ent.server_id)
                result.append(ent)
            return result

    def connect_host(
        self,
        alias: str,
        *,
        timeout: float = 2.0,
        probe_fn: Callable[[str, float], tuple[bool, str]] | None = None,
    ) -> dict[str, Any]:
        with self._lock:
            self._reload_if_changed_locked()
            ent = self._hosts.get(alias)
            if ent is None:
                return {"ok": False, "error": f"unknown host {alias!r}"}
            if ent.suspended:
                return {"ok": False, "suspended": True, "error": f"host {alias!r} is suspended"}
            endpoints = list(ent.endpoints)
        best, attempts = resolve_best_endpoint(endpoints, timeout=timeout, probe_fn=probe_fn)
        if best is None:
            return {"ok": False, "error": f"no reachable endpoint for {alias!r}", "attempts": attempts}
        with self._lock:
            if alias in self._hosts:
                self._hosts[alias].last_endpoint = best
                self._hosts[alias].updated_at = time.time()
                self._save()
        return {"ok": True, "alias": alias, "endpoint": best, "attempts": attempts}
