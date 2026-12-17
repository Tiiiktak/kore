"""Enterprise fail-closed Device Policy, systemd unit templates & `xterm-kore` terminfo helpers.

Pure Python standard library only.

Implements REX-32:
- Fail-closed `/etc/kore/device-policy.json` (and `.jsonc`) + environment policy loader.
- Strictest intersection merge across multiple policy sources.
- Refuses (fail-closed) if policy file is a symlink, group/world-writable (`mode & 0o022`),
  non-root owned when enforced, unreadable, or malformed JSON/JSONC.
- Personal / Shared (socket-activated) / Login-Server (PAM broker) systemd unit templates.
- `xterm-kore` terminfo source and `/etc/ssh/ssh_config.d/50-kore.conf` downgrade snippet.
"""
from __future__ import annotations

import json
import os
import re
import stat
from dataclasses import dataclass
from typing import Any, Iterable, Mapping

DEFAULT_POLICY_PATHS = (
    "/etc/kore/device-policy.json",
    "/etc/kore/device-policy.jsonc",
)

DENY_ALL_ORIGIN = "__deny_all__"

_SEMVER_RE = re.compile(r"^v?(\d+)(?:\.(\d+))?(?:\.(\d+))?")
_STRICT_SEMVER_RE = re.compile(r"^v?\d+(?:\.\d+){0,2}\Z")


@dataclass(frozen=True)
class DevicePolicy:
    enforced: bool = False
    allow_remote_access: bool = True
    allow_anonymous: bool = False
    allow_resume_trust: bool = True
    min_version: str = ""
    allowed_nodes: tuple[str, ...] = ()
    error: str = ""  # non-empty => FAIL-CLOSED!
    allow_tunnel: bool = True
    websocket_origins: tuple[str, ...] = ()

    @property
    def is_fail_closed(self) -> bool:
        return bool(self.error)

    @property
    def minimum_version(self) -> str:
        return self.min_version

    def to_dict(self) -> dict[str, Any]:
        return {
            "enforced": self.enforced,
            "allow_remote_access": self.allow_remote_access,
            "allow_anonymous": self.allow_anonymous,
            "allow_resume_trust": self.allow_resume_trust,
            "allow_tunnel": self.allow_tunnel,
            "min_version": self.min_version,
            "allowed_nodes": list(self.allowed_nodes),
            "websocket_origins": list(self.websocket_origins),
            "error": self.error,
        }


def _fail_closed(reason: str) -> DevicePolicy:
    return DevicePolicy(
        enforced=True,
        allow_remote_access=False,
        allow_anonymous=False,
        allow_resume_trust=False,
        allow_tunnel=False,
        min_version="",
        allowed_nodes=(),
        websocket_origins=(),
        error=reason,
    )


def strip_jsonc_comments(raw: str) -> str:
    """Strip `//` line comments, `/* ... */` block comments, and trailing commas from JSONC."""
    out: list[str] = []
    i = 0
    n = len(raw)
    in_str = False
    escape = False
    while i < n:
        ch = raw[i]
        if in_str:
            out.append(ch)
            if escape:
                escape = False
            elif ch == "\\":
                escape = True
            elif ch == '"':
                in_str = False
            i += 1
            continue
        if ch == '"':
            in_str = True
            out.append(ch)
            i += 1
            continue
        if ch == "/" and i + 1 < n and raw[i + 1] == "/":
            i += 2
            while i < n and raw[i] != "\n":
                i += 1
            continue
        if ch == "/" and i + 1 < n and raw[i + 1] == "*":
            i += 2
            closed = False
            while i + 1 < n:
                if raw[i] == "*" and raw[i + 1] == "/":
                    i += 2
                    closed = True
                    break
                i += 1
            if not closed:
                raise ValueError("unterminated block comment in JSONC")
            continue
        out.append(ch)
        i += 1

    # Remove trailing commas before `}` or `]` outside strings
    text = "".join(out)
    cleaned: list[str] = []
    in_str = False
    escape = False
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]
        if in_str:
            cleaned.append(ch)
            if escape:
                escape = False
            elif ch == "\\":
                escape = True
            elif ch == '"':
                in_str = False
            i += 1
            continue
        if ch == '"':
            in_str = True
            cleaned.append(ch)
            i += 1
            continue
        if ch == ",":
            j = i + 1
            while j < n and text[j] in " \t\r\n":
                j += 1
            if j < n and text[j] in "}]":
                i += 1
                continue
        cleaned.append(ch)
        i += 1
    return "".join(cleaned)


def _semver_key(v: str) -> tuple[int, int, int]:
    m = _SEMVER_RE.match((v or "").strip())
    if not m:
        return (0, 0, 0)
    return (int(m.group(1)), int(m.group(2) or 0), int(m.group(3) or 0))


def version_meets_minimum(current: str, minimum: str) -> bool:
    min_clean = (minimum or "").strip()
    if not min_clean:
        return True
    if not _STRICT_SEMVER_RE.match(min_clean):
        return False
    cur_clean = (current or "").strip()
    if not cur_clean or not _SEMVER_RE.match(cur_clean):
        return False
    return _semver_key(cur_clean) >= _semver_key(min_clean)


def _parse_bool_strict(data: Mapping[str, Any], key: str, default: bool) -> bool:
    if key not in data:
        return default
    val = data[key]
    if not isinstance(val, bool):
        raise ValueError(f"policy field {key!r} must be boolean, got {type(val).__name__}")
    return val


def _parse_str_list_strict(data: Mapping[str, Any], key: str) -> tuple[str, ...]:
    if key not in data or data[key] is None:
        return ()
    val = data[key]
    if not isinstance(val, list) or not all(isinstance(x, str) for x in val):
        raise ValueError(f"policy field {key!r} must be a list of strings")
    return tuple(dict.fromkeys(x.strip() for x in val if x.strip()))


def parse_policy_dict(data: Any) -> DevicePolicy:
    """Parse a JSON object into a `DevicePolicy`, failing closed on malformed schema."""
    if not isinstance(data, dict):
        return _fail_closed("policy root must be a JSON object")
    try:
        allow_remote = _parse_bool_strict(data, "allow_remote_access", True)
        allow_anon = _parse_bool_strict(data, "allow_anonymous", False)
        allow_resume = _parse_bool_strict(data, "allow_resume_trust", True)
        allow_tunnel = _parse_bool_strict(data, "allow_tunnel", True)
        min_ver_raw = data.get("minimum_version", data.get("min_version", ""))
        if min_ver_raw is None:
            min_ver = ""
        elif isinstance(min_ver_raw, str):
            min_ver = min_ver_raw.strip()
            if min_ver and not _STRICT_SEMVER_RE.match(min_ver):
                raise ValueError(f"invalid policy min_version: {min_ver!r}")
        else:
            raise ValueError("policy field 'min_version' must be a string")
        allowed_nodes = _parse_str_list_strict(data, "allowed_nodes")
        ws_origins = _parse_str_list_strict(data, "websocket_origins")
        return DevicePolicy(
            enforced=True,
            allow_remote_access=allow_remote,
            allow_anonymous=allow_anon,
            allow_resume_trust=allow_resume,
            allow_tunnel=allow_tunnel,
            min_version=min_ver,
            allowed_nodes=allowed_nodes,
            websocket_origins=ws_origins,
            error="",
        )
    except ValueError as exc:
        return _fail_closed(str(exc))


def _load_env_policy(env: Mapping[str, str]) -> DevicePolicy | None:
    keys = (
        "KORE_POLICY_ALLOW_REMOTE_ACCESS",
        "KORE_POLICY_ALLOW_ANONYMOUS",
        "KORE_POLICY_ALLOW_RESUME_TRUST",
        "KORE_POLICY_ALLOW_TUNNEL",
        "KORE_POLICY_MIN_VERSION",
        "KORE_POLICY_ALLOWED_NODES",
        "KORE_POLICY_WEBSOCKET_ORIGINS",
    )
    if not any(k in env and str(env[k]).strip() != "" for k in keys):
        return None

    def _env_bool(k: str, default: bool) -> bool:
        raw = str(env.get(k, "")).strip().lower()
        if not raw:
            return default
        if raw in ("1", "true", "yes", "on"):
            return True
        if raw in ("0", "false", "no", "off"):
            return False
        raise ValueError(f"invalid boolean value for {k}: {raw!r}")

    try:
        allow_remote = _env_bool("KORE_POLICY_ALLOW_REMOTE_ACCESS", True)
        allow_anon = _env_bool("KORE_POLICY_ALLOW_ANONYMOUS", False)
        allow_resume = _env_bool("KORE_POLICY_ALLOW_RESUME_TRUST", True)
        allow_tunnel = _env_bool("KORE_POLICY_ALLOW_TUNNEL", True)
        min_ver = str(env.get("KORE_POLICY_MIN_VERSION", "")).strip()
        if min_ver and not _STRICT_SEMVER_RE.match(min_ver):
            raise ValueError(f"invalid KORE_POLICY_MIN_VERSION: {min_ver!r}")
        nodes = tuple(
            dict.fromkeys(x.strip() for x in str(env.get("KORE_POLICY_ALLOWED_NODES", "")).split(",") if x.strip())
        )
        origins = tuple(
            dict.fromkeys(x.strip() for x in str(env.get("KORE_POLICY_WEBSOCKET_ORIGINS", "")).split(",") if x.strip())
        )
        return DevicePolicy(
            enforced=True,
            allow_remote_access=allow_remote,
            allow_anonymous=allow_anon,
            allow_resume_trust=allow_resume,
            allow_tunnel=allow_tunnel,
            min_version=min_ver,
            allowed_nodes=nodes,
            websocket_origins=origins,
            error="",
        )
    except ValueError as exc:
        return _fail_closed(str(exc))


def merge_device_policies(policies: Iterable[DevicePolicy]) -> DevicePolicy:
    """Merge multiple DevicePolicy sources taking the strictest intersection."""
    items = [p for p in policies if p is not None]
    if not items:
        return DevicePolicy()

    for p in items:
        if p.error:
            return _fail_closed(p.error)

    enforced = any(p.enforced for p in items)
    allow_remote = all(p.allow_remote_access for p in items)
    allow_anon = all(p.allow_anonymous for p in items)
    allow_resume = all(p.allow_resume_trust for p in items)
    allow_tunnel = all(p.allow_tunnel for p in items)

    min_ver = ""
    for p in items:
        if p.min_version and (not min_ver or _semver_key(p.min_version) > _semver_key(min_ver)):
            min_ver = p.min_version

    # Set intersection for non-empty allowlists
    node_sets = [set(p.allowed_nodes) for p in items if p.allowed_nodes]
    if not node_sets:
        allowed_nodes: tuple[str, ...] = ()
    else:
        inter = set.intersection(*node_sets)
        allowed_nodes = tuple(sorted(inter))
        if not allowed_nodes:
            # Disjoint allowlists => fail closed with explicit error so callers never treat () as unrestricted
            return _fail_closed("disjoint allowed_nodes")

    origin_sets = [set(p.websocket_origins) for p in items if p.websocket_origins]
    if not origin_sets:
        ws_origins: tuple[str, ...] = ()
    else:
        inter_o = set.intersection(*origin_sets)
        if not inter_o or inter_o == {DENY_ALL_ORIGIN}:
            # Disjoint non-empty origin allowlists MUST fail closed — NEVER collapse to () (unrestricted)
            return DevicePolicy(
                enforced=True,
                allow_remote_access=allow_remote,
                allow_anonymous=False,
                allow_resume_trust=allow_resume,
                allow_tunnel=allow_tunnel,
                min_version=min_ver,
                allowed_nodes=allowed_nodes,
                websocket_origins=(DENY_ALL_ORIGIN,),
                error="disjoint websocket_origins",
            )
        ws_origins = tuple(sorted(inter_o))

    return DevicePolicy(
        enforced=enforced,
        allow_remote_access=allow_remote,
        allow_anonymous=allow_anon,
        allow_resume_trust=allow_resume,
        allow_tunnel=allow_tunnel,
        min_version=min_ver,
        allowed_nodes=allowed_nodes,
        websocket_origins=ws_origins,
        error="",
    )


def _load_policy_file(path: str, *, require_root_owner: bool | None = None) -> DevicePolicy | None:
    """Load and validate a single device policy file, failing closed on any security violation."""
    try:
        st = os.lstat(path)
    except FileNotFoundError:
        return None
    except OSError as exc:
        return _fail_closed(f"unable to stat policy file {path}: {exc}")

    # 1. Symlink refusal (catches both live and dangling symlinks)
    if stat.S_ISLNK(st.st_mode):
        return _fail_closed(f"policy file must not be a symlink: {path}")

    # 2. Must be a regular file
    if not stat.S_ISREG(st.st_mode):
        return _fail_closed(f"policy file must be a regular file: {path}")

    # 3. Group/world-writable refusal (mode & 0o022)
    if st.st_mode & 0o022:
        return _fail_closed(
            f"policy file is group/world-writable (mode {oct(stat.S_IMODE(st.st_mode))}): {path}"
        )

    # 4. Root ownership check when enforced or running as root
    enforce_root = (os.geteuid() == 0) if require_root_owner is None else bool(require_root_owner)
    if enforce_root and st.st_uid != 0:
        return _fail_closed(f"policy file must be owned by root (uid=0, got uid={st.st_uid}): {path}")

    # 5. Open with O_NOFOLLOW to prevent TOCTOU symlink swap
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0)
    try:
        fd = os.open(path, flags)
    except OSError as exc:
        return _fail_closed(f"failed to open policy file {path}: {exc}")

    fd_owned = True
    try:
        fst = os.fstat(fd)
        if fst.st_ino != st.st_ino or fst.st_dev != st.st_dev:
            return _fail_closed(f"policy file changed during load: {path}")
        if fst.st_size > 256 * 1024:
            return _fail_closed(f"policy file exceeds 256 KiB limit: {path}")
        fd_owned = False
        with os.fdopen(fd, "r", encoding="utf-8") as fh:
            raw = fh.read()
    except (OSError, UnicodeDecodeError) as exc:
        return _fail_closed(f"failed to read policy file {path}: {exc}")
    finally:
        if fd_owned:
            try:
                os.close(fd)
            except OSError:
                pass

    try:
        stripped = strip_jsonc_comments(raw)
        data = json.loads(stripped)
    except (ValueError, json.JSONDecodeError) as exc:
        return _fail_closed(f"malformed JSON/JSONC in policy file {path}: {exc}")

    return parse_policy_dict(data)


def load_device_policy(
    path: str | None = None,
    *,
    env: Mapping[str, str] | None = None,
    require_root_owner: bool | None = None,
    default_paths: Iterable[str] = DEFAULT_POLICY_PATHS,
) -> DevicePolicy:
    """Load effective `DevicePolicy` from `/etc/kore/device-policy.json[c]` + env overrides.

    Always loads and intersects system policy files (`/etc/kore/device-policy.json` and
    `.jsonc`) even when `KORE_DEVICE_POLICY_PATH` is set. Fails closed if an explicitly
    requested policy path is missing, a symlink, group/world-writable (`& 0o022`),
    non-root owned when enforced, or malformed JSON/JSONC.
    """
    eff_env = os.environ if env is None else env
    policies: list[DevicePolicy] = []

    if path is not None:
        fp = _load_policy_file(path, require_root_owner=require_root_owner)
        if fp is None:
            policies.append(_fail_closed(f"policy file missing: {path}"))
        else:
            policies.append(fp)
    else:
        for cand in default_paths:
            fp = _load_policy_file(cand, require_root_owner=require_root_owner)
            if fp is not None:
                policies.append(fp)
        env_path = str(eff_env.get("KORE_DEVICE_POLICY_PATH", "")).strip()
        if env_path:
            fp = _load_policy_file(env_path, require_root_owner=require_root_owner)
            if fp is None:
                policies.append(_fail_closed(f"policy file missing: {env_path}"))
            else:
                policies.append(fp)

    ep = _load_env_policy(eff_env)
    if ep is not None:
        policies.append(ep)

    return merge_device_policies(policies)


# ----------------------------------------------------------------- Systemd & Terminfo Templates


def render_systemd_units(
    mode: str,
    *,
    binary: str = "/usr/local/bin/kore",
    user: str = "kore",
) -> dict[str, str]:
    """Render systemd unit templates for `personal`, `shared`, or `login-server` (PAM) mode."""
    m = (mode or "personal").strip().lower()
    if m == "personal":
        return {
            "kore-personal.service": (
                "[Unit]\n"
                "Description=Kore Personal Server (%u)\n"
                "After=network-online.target\n\n"
                "[Service]\n"
                "Type=simple\n"
                "Environment=KORE_RUNTIME_DIR=%t/kore\n"
                f"ExecStart={binary} server --foreground\n"
                "Restart=on-failure\n"
                "RestartSec=2\n"
                "Delegate=yes\n\n"
                "[Install]\n"
                "WantedBy=default.target\n"
            ),
        }
    if m == "shared":
        return {
            "kore.socket": (
                "[Unit]\n"
                "Description=Kore Shared Server Socket\n\n"
                "[Socket]\n"
                "ListenStream=/run/kore/kore.sock\n"
                f"SocketUser={user}\n"
                f"SocketGroup={user}\n"
                "SocketMode=0660\n"
                "DirectoryMode=0750\n\n"
                "[Install]\n"
                "WantedBy=sockets.target\n"
            ),
            "kore.service": (
                "[Unit]\n"
                "Description=Kore Shared Server\n"
                "Requires=kore.socket\n"
                "After=network-online.target\n\n"
                "[Service]\n"
                "Type=simple\n"
                f"User={user}\n"
                f"Group={user}\n"
                "RuntimeDirectory=kore\n"
                "RuntimeDirectoryMode=0750\n"
                "Environment=KORE_RUNTIME_DIR=/run/kore\n"
                f"ExecStart={binary} server --foreground\n"
                "NoNewPrivileges=yes\n"
                "PrivateTmp=yes\n"
                "Restart=on-failure\n"
                "RestartSec=3\n\n"
                "[Install]\n"
                "WantedBy=multi-user.target\n"
            ),
        }
    if m in ("login-server", "login_server", "pam"):
        return {
            "kore-login-server.socket": (
                "[Unit]\n"
                "Description=Kore Login Server Broker Socket\n\n"
                "[Socket]\n"
                "# World-accessible broker socket: listener MUST authenticate peers via SO_PEERCRED + PAM\n"
                "ListenStream=/run/kore-login/broker.sock\n"
                "SocketMode=0666\n"
                "DirectoryMode=0755\n\n"
                "[Install]\n"
                "WantedBy=sockets.target\n"
            ),
            "kore-login-server.service": (
                "[Unit]\n"
                "Description=Kore Login Server (PAM Session Broker)\n"
                "Requires=kore-login-server.socket\n"
                "After=network-online.target systemd-logind.service\n\n"
                "[Service]\n"
                "Type=simple\n"
                "User=root\n"
                "PAMName=kore-login\n"
                "KillMode=process\n"
                "Environment=KORE_LOGIN_ACCOUNTS=/etc/kore/accounts.jsonc\n"
                f"ExecStart={binary} server --login-broker\n"
                "Restart=on-failure\n"
                "RestartSec=2\n\n"
                "[Install]\n"
                "WantedBy=multi-user.target\n"
            ),
            "pam.d/kore-login": (
                "# PAM service definition for kore-login-server\n"
                "account    required     pam_nologin.so\n"
                "account    include      system-auth\n"
                "session    required     pam_limits.so\n"
                "session    optional     pam_systemd.so\n"
                "session    include      system-auth\n"
            ),
        }
    raise ValueError(f"unsupported systemd mode: {mode!r} (expected personal, shared, or login-server)")


def render_xterm_kore_terminfo() -> str:
    """Return terminfo source for `xterm-kore` (extends `xterm-256color` with sync output & OSC 52)."""
    return (
        "xterm-kore|Kore modern terminal emulator,\n"
        "\tuse=xterm-256color,\n"
        "\tTc, RGB, Sync,\n"
        "\tSmulx=\\E[4:%p1%dm,\n"
        "\tSetulc=\\E[58:2::%p1%{65536}%/%d:%p1%{256}%/%{255}%&%d:%p1%{255}%&%d%;m,\n"
        "\tMs=\\E]52;%p1%s;%p2%s\\007,\n"
    )


def render_ssh_term_downgrade_config() -> str:
    """Return `/etc/ssh/ssh_config.d/50-kore.conf` safely downgrading `xterm-kore` -> `xterm-256color`
    for legacy remote hosts lacking the `xterm-kore` terminfo entry."""
    return (
        "# Managed by Kore: avoid unknown TERM errors on remote hosts lacking xterm-kore.\n"
        "# Uses Match exec with /bin/sh (safe across nushell/tcsh) and avoids SetEnv on OpenSSH < 7.8.\n"
        "Match host * exec \"/bin/sh -c 'test \\\"$TERM\\\" = xterm-kore'\"\n"
        "    SetEnv TERM=xterm-256color\n"
    )
