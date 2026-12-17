"""kore CLI — unified multi-node multiplexer & legacy server/client/ops/mcp entrypoint.

    kore            (no args) same as `kore server` — the one-command start
    kore server     start/manage the central Kore node & web workbench
    kore client     list/inspect connected clients (`ls|inspect`), OR join THIS machine
                    as a worker node (`kore client --server <ip:port> --token <tok>`)
    kore new / ls / run / split / send / send-key / capture / kill / open / cp / forward / do
    kore focus / zoom / move / swap / resize
    kore session / window / block / client
    kore events / wait / api / actions / prompt
    kore whoami / status [--cluster --gpu] / hosts / node / config / terminfo
    kore skill / hook / completion / adopt / down / upgrade / mcp / ops / doctor

100% Python stdlib only. Preserves 100% backwards compatibility for all legacy commands,
cluster-identity flags (`--agents-file`, `--agent-token`, `--prefix`, `--node-ip`),
and helper symbols.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import runpy
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from typing import Any

PKG = os.path.dirname(os.path.abspath(__file__))

try:
    from kore import __version__ as _VERSION
except Exception:
    _VERSION = "?"

REPO = os.environ.get("KORE_REPO", "Tiiiktak/kore")
INSTALL_URL = os.environ.get(
    "KORE_INSTALL_URL", f"https://raw.githubusercontent.com/{REPO}/main/install.sh"
)

_PROXY_VARS = (
    "http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY",
    "all_proxy", "ALL_PROXY", "no_proxy", "NO_PROXY",
)
_ORIG_PROXY = {v: os.environ[v] for v in _PROXY_VARS if v in os.environ}

STATE_HOME = os.path.expanduser(os.environ.get("KORE_STATE_HOME") or "~/.kore")
RUNTIME_DIR = os.environ.get("KORE_RUNTIME_DIR") or os.path.join(
    tempfile.gettempdir(), f"kore-{os.getuid()}"
)
HOST = (socket.gethostname() or "host").split(".")[0]
PIDFILE = os.path.join(RUNTIME_DIR, f"server-{HOST}.pid")
RUNFILE = os.path.join(RUNTIME_DIR, f"server-{HOST}.run")
LOGFILE = os.path.join(RUNTIME_DIR, f"server-{HOST}.log")
OLD_PIDFILE = os.path.join(STATE_HOME, f"server-{HOST}.pid")
OLD_RUNFILE = os.path.join(STATE_HOME, f"server-{HOST}.run")
LEGACY_PIDFILE = os.path.join(STATE_HOME, "kore.pid")
CLIENT_PIDFILE = os.path.join(RUNTIME_DIR, f"client-{HOST}.pid")
CLIENT_RUNFILE = os.path.join(RUNTIME_DIR, f"client-{HOST}.run")
CLIENT_LOGFILE = os.path.join(RUNTIME_DIR, f"client-{HOST}.log")
CLIENT_STATUS = os.path.join(RUNTIME_DIR, f"client-{HOST}.status")
OLD_CLIENT_PIDFILE = os.path.join(STATE_HOME, f"client-{HOST}.pid")
AGENT_TOKEN_FILE = os.path.join(STATE_HOME, "agent.token")

SERVER_PY = "workbench/server.py"
AGENT_PY = "kore-agent.py"
_SCRIPTS = {
    "mcp": "kore-bridge.py",
    "ops": "koreops.py",
}

_IDENTITY = [
    ("--agents-file", "AGENTS_FILE", "agent registry path (node_ip -> url)"),
    ("--agent-token", "AGENT_TOKEN", "server<->client agent shared secret (the /exec fence and the client-join token)"),
    ("--prefix", "BRIDGE_PREFIX", "tmux session name prefix (default kore-)"),
    ("--node-ip", "NODE_IP", "override this node's advertised IP"),
]


def _env(suffix: str, default: str = "") -> str:
    return os.environ.get("KORE_" + suffix, default)


def _set_env(suffix: str, value: str) -> None:
    os.environ["KORE_" + suffix] = value


def _setdefault_env(suffix: str, value: str) -> None:
    if "KORE_" + suffix not in os.environ:
        _set_env(suffix, value)


_DEFAULT_NO_PROXY = ("10.0.0.0/8", "127.0.0.1", "localhost")


def _merge_no_proxy(*values: str) -> str:
    """Merge NO_PROXY / no_proxy entries, preserving existing rules alongside loopback."""
    out: list[str] = []
    seen: set[str] = set()
    for raw in (*values, *_DEFAULT_NO_PROXY):
        if not raw:
            continue
        for item in str(raw).split(","):
            tok = item.strip()
            if not tok:
                continue
            key = tok.lower()
            if key not in seen:
                seen.add(key)
                out.append(tok)
    return ",".join(out)


def _apply_env_defaults() -> None:
    """Steer writable state under ~/.kore / RUNTIME_DIR and apply proxy hygiene."""
    os.makedirs(os.path.join(RUNTIME_DIR, "agent-state"), mode=0o700, exist_ok=True)
    os.environ.setdefault("KORE_RUNTIME_DIR", RUNTIME_DIR)
    os.environ.setdefault("RSI_CCOPS_STATE", os.path.join(RUNTIME_DIR, "ccops"))
    os.environ.setdefault("WB_TOKEN_FILE", os.path.join(STATE_HOME, "wb.token"))
    _setdefault_env("AGENTS_FILE", os.path.join(RUNTIME_DIR, "agents.json"))
    _setdefault_env("REGISTRY", os.path.join(STATE_HOME, "sessions.json"))
    _setdefault_env("BRIDGE_PREFIX", "kore-")
    orig_http = os.environ.get("http_proxy") or os.environ.get("HTTP_PROXY") or ""
    orig_https = os.environ.get("https_proxy") or os.environ.get("HTTPS_PROXY") or ""
    if orig_http:
        os.environ.setdefault("KORE_ORIG_HTTP_PROXY", orig_http)
    if orig_https:
        os.environ.setdefault("KORE_ORIG_HTTPS_PROXY", orig_https)
    for v in ("http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"):
        os.environ.pop(v, None)
    merged_no_proxy = _merge_no_proxy(
        os.environ.get("NO_PROXY", ""),
        os.environ.get("no_proxy", ""),
    )
    os.environ["NO_PROXY"] = merged_no_proxy
    os.environ["no_proxy"] = merged_no_proxy


def _run(rel: str, argv: list) -> int:
    """Run a packaged entry script as if it were `python <script> <argv>`."""
    path = os.path.join(PKG, rel)
    sys.argv = [path, *argv]
    runpy.run_path(path, run_name="__main__")
    return 0


# --------------------------------------------------------------------- tokens


def _load_agent_token() -> str:
    try:
        with open(AGENT_TOKEN_FILE, encoding="utf-8") as f:
            tok = f.read().strip()
        if tok:
            return tok
    except OSError:
        pass
    tok = secrets.token_urlsafe(32)
    os.makedirs(STATE_HOME, exist_ok=True)
    fd = os.open(AGENT_TOKEN_FILE, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as f:
        f.write(tok + "\n")
    return tok


# ----------------------------------------------------------------- server / client


def _pid_alive(pid: int, marker: str) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        pass
    try:
        with open(f"/proc/{pid}/cmdline", "rb") as f:
            return marker.encode() in f.read()
    except OSError:
        return True


def _pidfile_read(path: str, marker: str) -> int:
    try:
        with open(path, encoding="utf-8") as f:
            parts = f.read().split()
        pid = int(parts[0])
    except (OSError, ValueError, IndexError):
        return 0
    if len(parts) > 1 and parts[1] != HOST:
        return 0
    return pid if _pid_alive(pid, marker) else 0


def _pidfile_write(path: str, pid: int) -> None:
    os.makedirs(os.path.dirname(path), mode=0o700, exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        f.write(f"{pid} {HOST}\n")


def _read_pid() -> int:
    return (
        _pidfile_read(PIDFILE, "workbench/server.py")
        or _pidfile_read(OLD_PIDFILE, "workbench/server.py")
        or _pidfile_read(LEGACY_PIDFILE, "workbench/server.py")
    )


def _read_client_pid() -> int:
    return (
        _pidfile_read(CLIENT_PIDFILE, "kore-agent.py")
        or _pidfile_read(OLD_CLIENT_PIDFILE, "kore-agent.py")
    )


def _health_ok(host: str, port: str, timeout: float = 1.0) -> bool:
    import urllib.request  # noqa: PLC0415
    probe = "127.0.0.1" if host in ("0.0.0.0", "") else host
    try:
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        with opener.open(f"http://{probe}:{port}/api/health", timeout=timeout) as r:
            return r.status == 200
    except Exception:
        return False


def _active_wb_token_file(cfg: dict | None = None) -> str:
    if isinstance(cfg, dict):
        tf = str(cfg.get("token_file") or "").strip()
        if tf:
            expanded = os.path.expanduser(tf)
            if os.path.isfile(expanded) and os.access(expanded, os.R_OK):
                return expanded
    return os.path.expanduser(
        os.environ.get("WB_TOKEN_FILE") or os.path.join(STATE_HOME, "wb.token")
    )


def _link(port: str, cfg: dict | None = None) -> tuple[str, str]:
    tok = ""
    tok_file = _active_wb_token_file(cfg if cfg is not None else _runfile_read())
    try:
        with open(tok_file, encoding="utf-8") as f:
            tok = f.read().strip()
    except OSError:
        pass
    q = f"/?token={tok}" if tok else "/"
    ip = _detect_node_ip()
    return f"http://{ip}:{port}{q}", f"http://127.0.0.1:{port}{q}"


def _join_cmd(port: str, tok: str) -> str:
    ip = _detect_node_ip()
    return f"kore client --server {ip}:{port} --token {tok}"


def _runfile_write(host: str, port: str, prefix: str, token_file: str = "") -> None:
    eff_tok_file = os.path.abspath(
        os.path.expanduser(
            token_file or os.environ.get("WB_TOKEN_FILE") or os.path.join(STATE_HOME, "wb.token")
        )
    )
    os.makedirs(os.path.dirname(RUNFILE), mode=0o700, exist_ok=True)
    with open(RUNFILE, "w", encoding="utf-8") as f:
        f.write(f"host={host}\nport={port}\nprefix={prefix}\ntoken_file={eff_tok_file}\n")


def _runfile_read() -> dict:
    cfg: dict = {}
    try:
        with open(RUNFILE if os.path.exists(RUNFILE) else OLD_RUNFILE, encoding="utf-8") as f:
            for line in f:
                line = line.strip()
                if "=" in line:
                    k, v = line.split("=", 1)
                    cfg[k] = v
    except OSError:
        pass
    return cfg


def _server_banner(pid: int, port: str, prefix: str, tok: str, *, already: bool) -> None:
    primary, local = _link(port)
    lead = (
        f"kore server is already running (pid {pid}, prefix={prefix})."
        if already
        else f"kore server is up  —  pid {pid}, prefix={prefix}"
    )
    sys.stdout.write(
        f"\n{lead}\n\n"
        f"  👉  open the dashboard (token included — one click, no login):\n\n"
        f"      {primary}\n      {local}\n\n"
        f"  add another machine — run this on it (needs network both ways):\n\n"
        f"      {_join_cmd(port, tok)}\n\n"
        f"      (kore not installed there yet?  curl -fsSL {INSTALL_URL} | sh)\n\n"
        f"  logs:  {LOGFILE}\n  stop:  kore down\n\n"
    )
    if shutil.which("tmux"):
        tv, ver = _tmux_version()
        if ver is not None and ver < TMUX_RECOMMENDED:
            sys.stdout.write(
                f"  ⚠  {tv} is older than {'.'.join(map(str, TMUX_RECOMMENDED))}: kore works, "
                f"but {_tmux_degraded(ver)}.\n     Run `kore doctor` for how to upgrade "
                f"tmux on this machine.\n\n"
            )


def _server(rest: list) -> int:
    if any(a in ("-h", "--help") for a in rest):
        sys.stdout.write(
            "usage: kore server [start|status|stop|restart|logs|install|uninstall] [options]\n\n"
            "Start or manage the local Kore server and web workbench.\n\n"
            "Subcommands:\n"
            "  start       Start the local Kore server (default)\n"
            "  status      Show local or cluster server status\n"
            "  stop        Stop the local Kore server and worker client\n"
            "  restart     Restart the local Kore server\n"
            "  logs        Show or follow local server logs (-f, -n)\n"
            "  install     Print/install systemd or launchd service unit\n"
            "  uninstall   Remove installed service unit\n\n"
            "Options:\n"
            "  -r, --restart, --force  Restart the server if already running\n"
            "  -h, --help              Show this help message and exit\n"
        )
        return 0
    restart = any(a in ("--restart", "--force", "-r") for a in rest)
    rest = [a for a in rest if a not in ("--restart", "--force", "-r")]

    tok = _env("AGENT_TOKEN") or _load_agent_token()
    _set_env("AGENT_TOKEN", tok)

    os.environ.setdefault("WB_HOST", "0.0.0.0")
    os.environ.setdefault("WB_PORT", "8198")
    host, port = os.environ["WB_HOST"], os.environ["WB_PORT"]
    prefix = _env("BRIDGE_PREFIX")

    pid = _read_pid()
    if pid and _health_ok(host, port):
        if restart:
            sys.stdout.write("kore is running; --restart requested, bringing it down first...\n")
            _stop_pid(pid)
            _rm(PIDFILE, RUNFILE, OLD_PIDFILE, OLD_RUNFILE, LEGACY_PIDFILE)
        else:
            prev = _runfile_read()
            desired = {"host": host, "port": port, "prefix": prefix}
            drift = [(k, prev.get(k, "?"), v) for k, v in desired.items() if k in prev and prev[k] != v]
            if drift:
                primary, local = _link(port, prev)
                sys.stdout.write(
                    f"\n⚠  kore is already running (pid {pid}) — the config you passed is "
                    f"NOT applied to a live board:\n"
                )
                for k, old, new in drift:
                    sys.stdout.write(f"       {k}: running={old}  requested={new}\n")
                sys.stdout.write(
                    "\n    To apply it, restart the board:\n"
                    "       kore server --restart    (or:  kore down && kore server)\n\n"
                    f"    Current board:\n      👉  {primary}\n      {local}\n\n"
                )
                return 0
            _server_banner(pid, port, prefix, tok, already=True)
            return 0

    os.makedirs(STATE_HOME, exist_ok=True)
    log = open(LOGFILE, "a", encoding="utf-8")
    log.write(f"\n===== kore server {time.strftime('%Y-%m-%d %H:%M:%S')} =====\n")
    log.flush()
    proc = subprocess.Popen(
        [sys.executable, "-I", os.path.join(PKG, SERVER_PY)],
        stdin=subprocess.DEVNULL,
        stdout=log,
        stderr=log,
        cwd=RUNTIME_DIR,
        start_new_session=True,
        env=os.environ.copy(),
    )
    _pidfile_write(PIDFILE, proc.pid)
    _runfile_write(host, port, prefix)

    try:
        r_hooks = subprocess.run(
            [sys.executable, os.path.join(PKG, AGENT_PY), "install-hooks"],
            env=os.environ.copy(),
            timeout=30,
            capture_output=True,
            text=True,
        )
        if r_hooks.returncode != 0:
            detail = (r_hooks.stderr or r_hooks.stdout or "").strip()
            log.write(
                f"[kore] install-hooks exited {r_hooks.returncode}"
                + (f": {detail[-500:]}" if detail else "")
                + "\n"
            )
            log.flush()
    except subprocess.TimeoutExpired:
        log.write("[kore] install-hooks timed out after 30s\n")
        log.flush()
    except Exception as exc:  # noqa: BLE001
        log.write(f"[kore] install-hooks warning: {type(exc).__name__}: {exc}\n")
        log.flush()

    deadline = time.time() + 15
    while time.time() < deadline:
        if proc.poll() is not None:
            sys.stderr.write(f"\nkore failed to start (exited {proc.returncode}). Last log lines:\n")
            _tail(LOGFILE, 15)
            return 1
        if _health_ok(host, port):
            break
        time.sleep(0.25)
    else:
        sys.stderr.write(f"\nkore started (pid {proc.pid}) but did not answer within 15s; check {LOGFILE}\n")
        return 1

    _server_banner(proc.pid, port, prefix, tok, already=False)
    return 0


def _client(rest: list) -> int:
    ap = argparse.ArgumentParser(
        prog="kore client",
        description="Join this machine to a kore server as a worker node (paste the join "
                    "command the server printed). Runs in the background; stop with `kore down`.\n"
                    "To list connected browser/CLI clients instead, run `kore client ls`.",
    )
    ap.add_argument("--server", required=True, metavar="IP:PORT",
                    help="the server's dashboard address, e.g. 10.0.0.7:8198 (no default)")
    ap.add_argument("--token", required=True, metavar="TOK",
                    help="the agent token from the server's join command (no default)")
    ap.add_argument("--foreground", action="store_true",
                    help="run the agent in this terminal instead of the background")
    args, passthrough = ap.parse_known_args(rest)

    from urllib.parse import urlsplit as _urlsplit  # noqa: PLC0415

    raw_server = args.server.strip().rstrip("/")
    orig_scheme = ""
    if "://" in raw_server:
        sp = _urlsplit(raw_server)
        orig_scheme = (sp.scheme or "").lower()
        if orig_scheme not in ("http", "https", "ws", "wss"):
            sys.stderr.write(
                f"kore client: unsupported --server scheme {orig_scheme!r} (expected http/https/ws/wss)\n"
            )
            return 2
        netloc = (sp.netloc or "").strip()
        if not netloc:
            sys.stderr.write("kore client: --server must include a host (e.g. 10.0.0.7:8198 or wss://host)\n")
            return 2
        shost = (sp.hostname or "").strip()
        sport = str(sp.port or (443 if orig_scheme in ("https", "wss") else 80))
        server = netloc
        http_scheme = "https" if orig_scheme in ("https", "wss") else "http"
        http_url = f"{http_scheme}://{netloc}"
        url = f"{orig_scheme}://{netloc}{sp.path or ''}"
    else:
        server = raw_server
        if not server or ":" not in server:
            sys.stderr.write("kore client: --server must be <ip:port> or http(s)/ws(s)://... (e.g. 10.0.0.7:8198)\n")
            return 2
        shost, sport = server.rsplit(":", 1)
        http_url = f"http://{server}"
        url = http_url
    if not _env("NODE_IP") and shost in (_detect_node_ip(), "127.0.0.1", "localhost"):
        sys.stdout.write(
            f"This machine is the server ({server}) — it is already a worker node, so "
            f"there is nothing to join. Run `kore client …` on the OTHER machine.\n"
        )
        return 0

    if not _health_url_ok(http_url):
        sys.stderr.write(
            f"\n✗ cannot reach the kore server at {http_url} from this machine.\n"
            f"    • is that the server's address as seen from THIS machine?\n"
            f"    • is the server up (`kore status` on the server)?\n"
            f"    • is port {sport} open from this machine to the server?\n\n"
        )
        return 1

    tok_ok = _token_accepted(http_url, args.token)
    if tok_ok is False:
        sys.stderr.write(
            f"\n✗ the server at {url} rejected this token.\n"
            f"    Copy the exact join line the server shows (dashboard → 添加机器, or run\n"
            f"    `kore` on the server) — the token is the long value after --token.\n\n"
        )
        return 1

    _set_env("BRIDGE_URL", url)
    _set_env("AGENT_TOKEN", args.token)
    if args.foreground:
        sys.stderr.write(f"[kore] joining server {url} as a worker node (foreground)\n")
        return _run(AGENT_PY, passthrough)

    if _read_client_pid():
        sys.stdout.write("a kore client is already running on this machine — restarting it with the new settings...\n")
        _stop_client()

    os.makedirs(STATE_HOME, exist_ok=True)
    try:
        os.remove(CLIENT_STATUS)
    except OSError:
        pass
    log = open(CLIENT_LOGFILE, "a", encoding="utf-8")
    log.write(f"\n===== kore client {time.strftime('%Y-%m-%d %H:%M:%S')} -> {url} =====\n")
    log.flush()
    proc = subprocess.Popen(
        [sys.executable, "-I", os.path.join(PKG, AGENT_PY), *passthrough],
        stdin=subprocess.DEVNULL,
        stdout=log,
        stderr=log,
        cwd=RUNTIME_DIR,
        start_new_session=True,
        env=os.environ.copy(),
    )
    _pidfile_write(CLIENT_PIDFILE, proc.pid)
    with open(CLIENT_RUNFILE, "w", encoding="utf-8") as f:
        f.write(f"server={server}\n")

    st: dict = {}
    deadline = time.time() + 20
    while time.time() < deadline:
        cur = _client_status()
        if cur.get("pid") == proc.pid:
            st = cur
            break
        if proc.poll() is not None:
            break
        time.sleep(0.25)

    def _fail(msg: str) -> int:
        _stop_client(quiet=True)
        sys.stderr.write(msg)
        return 1

    if not st:
        if proc.poll() is not None:
            sys.stderr.write(f"\n✗ the client agent exited (code {proc.returncode}). Last log lines:\n")
            _tail(CLIENT_LOGFILE, 12)
            _stop_client(quiet=True)
            return 1
        return _fail(f"\n✗ no answer from the server within 20s; see {CLIENT_LOGFILE}\n")
    if st.get("rejected"):
        return _fail(
            f"\n✗ {st.get('error')}.\n"
            f"    Copy the exact `kore client …` line the server shows "
            f"(dashboard → 添加机器, or `kore` on the server).\n\n"
        )
    if not st.get("ok"):
        return _fail(f"\n✗ registration failed: {st.get('error')}\n    log: {CLIENT_LOGFILE}\n\n")

    node = st.get("node_ip", "?")
    agent_url = st.get("agent_url", "")
    sys.stdout.write(f"\n✓ joined {url} as worker node {node}  (agent {agent_url}, pid {proc.pid})\n")
    if st.get("reachable") is False:
        port = agent_url.rsplit(":", 1)[-1] if agent_url else "?"
        sys.stdout.write(
            f"\n⚠  but the server cannot reach this machine's agent at {agent_url}:\n"
            f"       {st.get('reach_error')}\n"
            f"   The node shows up, yet its sessions cannot be driven until this is fixed:\n"
            f"     • open TCP port {port} on this machine to the server ({shost}), or\n"
            f"     • if {node} is not the address the server should use, rejoin with\n"
            f"       KORE_NODE_IP=<reachable-ip> kore client --server {server} --token …\n"
        )
    sys.stdout.write(f"\n  logs:  {CLIENT_LOGFILE}\n  stop:  kore down\n\n")
    return 0


_SESSION_RE = re.compile(r"^[A-Za-z0-9_-]{1,64}$")


def _tmux_out(*args: str) -> tuple:
    try:
        r = subprocess.run(["tmux", *args], capture_output=True, text=True, timeout=10)
        return r.returncode, r.stdout, r.stderr
    except FileNotFoundError:
        return 127, "", "tmux is not installed"
    except subprocess.TimeoutExpired:
        return 124, "", "tmux did not answer"


def _adopt(rest: list) -> int:
    ap = argparse.ArgumentParser(
        prog="kore adopt",
        description="Add existing tmux sessions on this machine to kore (renames NAME to "
                    "<prefix>NAME). With no NAME, list the sessions that can be added.",
    )
    ap.add_argument("names", nargs="*", metavar="NAME", help="tmux session(s) to add")
    ap.add_argument("--all", action="store_true", help="add every session that can be added")
    args = ap.parse_args(rest)
    prefix = _env("BRIDGE_PREFIX", "kore-")

    rc, out, _err = _tmux_out("list-sessions", "-F", "#{session_name}\t#{session_windows}\t#{session_attached}")
    if rc == 127:
        sys.stderr.write("tmux is not installed or not on PATH.\n")
        return 2
    rows = [ln.split("\t") for ln in out.splitlines() if ln.strip()] if rc == 0 else []
    existing = {r[0] for r in rows}

    def why_not(name: str) -> str:
        if name.startswith(prefix):
            return f"already managed (has the {prefix!r} prefix)"
        if not _SESSION_RE.match(name):
            return "name may only contain letters, digits, - and _"
        if len(prefix + name) > 48:
            return f"{prefix + name!r} would be longer than 48 characters"
        if prefix + name in existing:
            return f"a session named {prefix + name!r} already exists"
        return ""

    candidates = [r for r in rows if not r[0].startswith(prefix)]
    if not args.names and not args.all:
        if not candidates:
            sys.stdout.write(f"no tmux sessions without the {prefix!r} prefix on this machine.\n")
            return 0
        sys.stdout.write("tmux sessions on this machine that kore does not manage yet:\n\n")
        for r in candidates:
            name = r[0]
            win = r[1] if len(r) > 1 else "?"
            att = " (attached)" if len(r) > 2 and r[2] not in ("", "0") else ""
            w = why_not(name)
            sys.stdout.write(f"  {name:24} {win} window(s){att}" + (f"   — can't add: {w}" if w else "") + "\n")
        sys.stdout.write(
            f"\nadd one:   kore adopt <name>     (renames it to {prefix}<name>)\n"
            f"add all:   kore adopt --all\n"
        )
        return 0

    names = [r[0] for r in candidates if not why_not(r[0])] if args.all else args.names
    status = 0
    for name in names:
        if name not in existing:
            sys.stderr.write(f"✗ {name}: no tmux session with that name\n")
            status = 1
            continue
        w = why_not(name)
        if w:
            sys.stderr.write(f"✗ {name}: {w}\n")
            status = 1
            continue
        rc, _o, e = _tmux_out("rename-session", "-t", f"={name}", prefix + name)
        if rc != 0:
            sys.stderr.write(f"✗ {name}: {e.strip() or 'tmux rename-session failed'}\n")
            status = 1
            continue
        existing.add(prefix + name)
        sys.stdout.write(f"✓ {name} -> {prefix + name}  (now on the dashboard)\n")
    if not names:
        sys.stdout.write("nothing to add.\n")
    return status


def _client_status() -> dict:
    try:
        with open(CLIENT_STATUS, encoding="utf-8") as f:
            d = json.load(f)
        return d if isinstance(d, dict) else {}
    except (OSError, ValueError):
        return {}


def _token_accepted(url: str, token: str):
    import urllib.error  # noqa: PLC0415
    import urllib.request  # noqa: PLC0415
    req = urllib.request.Request(
        url.rstrip("/") + "/api/agents/register",
        data=b"{}",
        headers={"Content-Type": "application/json", "Authorization": "Bearer " + token},
        method="POST",
    )
    try:
        urllib.request.build_opener(urllib.request.ProxyHandler({})).open(req, timeout=8)
        return True
    except urllib.error.HTTPError as e:
        if e.code in (401, 403):
            return False
        return True if e.code == 400 else None
    except Exception:
        return None


def _health_url_ok(url: str, timeout: float = 5.0) -> bool:
    import urllib.request  # noqa: PLC0415
    try:
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        with opener.open(url.rstrip("/") + "/api/health", timeout=timeout) as r:
            return r.status == 200
    except Exception:
        return False


def _tail(path: str, n: int) -> None:
    try:
        with open(path, encoding="utf-8", errors="replace") as f:
            lines = f.readlines()
        for ln in lines[-n:]:
            sys.stderr.write("    " + ln.rstrip("\n") + "\n")
    except OSError:
        pass


def _stop_pid(pid: int) -> None:
    import signal  # noqa: PLC0415
    try:
        os.kill(pid, signal.SIGTERM)
    except OSError:
        return
    for _ in range(40):
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return
        time.sleep(0.25)
    try:
        os.kill(pid, signal.SIGKILL)
    except OSError:
        pass


def _rm(*paths: str) -> None:
    for p in paths:
        try:
            os.remove(p)
        except OSError:
            pass


def _stop_client(quiet: bool = False) -> bool:
    pid = _read_client_pid()
    if pid:
        _stop_pid(pid)
        if not quiet:
            sys.stdout.write(f"kore client stopped (pid {pid}).\n")
    _rm(CLIENT_PIDFILE, CLIENT_RUNFILE, OLD_CLIENT_PIDFILE)
    return bool(pid)


def _down(rest: list) -> int:
    if any(a in ("-h", "--help") for a in rest):
        sys.stdout.write(
            "usage: kore down\n\n"
            "Stop the local Kore server and worker client.\n\n"
            "Options:\n"
            "  -h, --help  Show this help message and exit\n"
        )
        return 0
    stopped = False
    pid = _read_pid()
    if pid:
        _stop_pid(pid)
        sys.stdout.write(f"kore server stopped (pid {pid}).\n")
        stopped = True
    _rm(PIDFILE, RUNFILE, OLD_PIDFILE, OLD_RUNFILE)
    if pid and os.path.exists(LEGACY_PIDFILE):
        _rm(LEGACY_PIDFILE, os.path.join(STATE_HOME, "kore.run"))
    stopped = _stop_client() or stopped
    if not stopped:
        sys.stdout.write("kore is not running on this machine.\n")
    return 0


def _emit_daemon_health() -> None:
    """Print a compact native-pty daemon health line for `kore status`."""
    try:
        from kore.cli_cmds.cluster import _daemon_status_info, _daemon_status_line  # noqa: PLC0415
        sys.stdout.write(_daemon_status_line(_daemon_status_info()) + "\n")
    except Exception:  # noqa: BLE001
        pass


def _status(_rest: list) -> int:
    pid, cpid = _read_pid(), _read_client_pid()
    if not pid and not cpid:
        sys.stdout.write(
            "kore is NOT running on this machine.  Start the server with:  kore\n"
            "  (or join a server:  kore client --server <ip:port> --token <tok>)\n"
        )
        _emit_daemon_health()
        return 1
    rc = 0
    if pid:
        cfg = _runfile_read()
        port = cfg.get("port", os.environ.get("WB_PORT", "8198"))
        prefix = cfg.get("prefix", _env("BRIDGE_PREFIX"))
        live = _health_ok(cfg.get("host", os.environ.get("WB_HOST", "127.0.0.1")), port)
        primary, local = _link(port, cfg)
        sys.stdout.write(
            f"kore server running  —  pid {pid}, prefix={prefix}, "
            f"health={'ok' if live else 'NOT answering'}\n\n  👉  {primary}\n      {local}\n\n"
        )
        rc = 0 if live else 1
    if cpid:
        st = _client_status()
        age = int(time.time() - float(st.get("at", 0) or 0)) if st else -1
        if st.get("ok"):
            state = f"registered as node {st.get('node_ip')}, last heartbeat {age}s ago"
            if st.get("reachable") is False:
                state += f"\n    ⚠ server cannot reach this agent: {st.get('reach_error')}"
        else:
            state = f"NOT registered: {st.get('error') or 'no heartbeat yet'}"
            rc = 1
        sys.stdout.write(
            f"kore client running  —  pid {cpid}, server {st.get('server', '?')}\n"
            f"    {state}\n    log: {CLIENT_LOGFILE}\n\n"
        )
    _emit_daemon_health()
    return rc


# --------------------------------------------------------------------------- doctor

TMUX_RECOMMENDED = (3, 0)


def _tmux_version() -> tuple:
    try:
        tv = subprocess.run(["tmux", "-V"], capture_output=True, text=True, timeout=5).stdout.strip()
    except Exception:
        return "", None
    m = re.search(r"(\d+)\.(\d+)", tv)
    return tv, ((int(m.group(1)), int(m.group(2))) if m else None)


def _tmux_degraded(ver: tuple) -> str:
    if ver < (2, 9):
        return (
            "the dashboard cannot fit the window to the browser (resize-window needs "
            "2.9+), and typing uses a fallback path"
        )
    return "dashboard typing uses a fallback path (send-keys -H needs 3.0+)"


def _os_release() -> dict:
    out: dict = {}
    try:
        with open("/etc/os-release", encoding="utf-8") as f:
            for line in f:
                if "=" in line:
                    k, v = line.rstrip("\n").split("=", 1)
                    out[k] = v.strip('"')
    except OSError:
        pass
    return out


def _tmux_upgrade_steps() -> list:
    steps: list = []
    sudo = "" if (hasattr(os, "geteuid") and os.geteuid() == 0) else "sudo "
    if sys.platform == "darwin":
        steps.append("brew install tmux        # or: brew upgrade tmux")
    else:
        osr = _os_release()
        ids = f"{osr.get('ID', '')} {osr.get('ID_LIKE', '')}".lower()
        if any(d in ids for d in ("debian", "ubuntu")) and shutil.which("apt-get"):
            steps.append(f"{sudo}apt-get update && {sudo}apt-get install -y tmux")
        elif any(d in ids for d in ("rhel", "centos", "fedora", "rocky", "alma")):
            pm = "dnf" if shutil.which("dnf") else "yum"
            steps.append(f"{sudo}{pm} install -y tmux")
        elif "alpine" in ids:
            steps.append(f"{sudo}apk add tmux")
        elif "arch" in ids:
            steps.append(f"{sudo}pacman -S tmux")
        elif "suse" in ids:
            steps.append(f"{sudo}zypper install tmux")
        if shutil.which("brew"):
            steps.append("brew install tmux        # Homebrew on Linux, no root needed")
    if shutil.which("conda") or shutil.which("mamba") or shutil.which("micromamba"):
        tool = next(t for t in ("mamba", "micromamba", "conda") if shutil.which(t))
        steps.append(f"{tool} install -y -c conda-forge tmux")
    steps.append("build from source: https://github.com/tmux/tmux/releases")
    return steps


def _detect_node_ip() -> str:
    ip = _env("NODE_IP")
    if ip:
        return ip
    try:
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        try:
            s.connect(("10.255.255.255", 1))
            return s.getsockname()[0]
        finally:
            s.close()
    except Exception:
        try:
            return socket.gethostbyname(socket.gethostname())
        except Exception:
            return "127.0.0.1"


_NET_FS = {
    "nfs", "nfs4", "cifs", "smb3", "gpfs", "lustre", "ceph", "glusterfs",
    "fuse.sshfs", "9p", "afs",
}


def _fs_type(path: str) -> str:
    try:
        path = os.path.realpath(path)
        best, typ = "", ""
        with open("/proc/mounts", encoding="utf-8") as f:
            for line in f:
                parts = line.split()
                if len(parts) < 3:
                    continue
                mnt = parts[1].replace("\\040", " ")
                if (path == mnt or path.startswith(mnt.rstrip("/") + "/")) and len(mnt) >= len(best):
                    best, typ = mnt, parts[2]
        return typ
    except OSError:
        return ""


def _doctor(rest: list) -> int:
    if any(a in ("-h", "--help") for a in rest):
        sys.stdout.write(
            "usage: kore doctor\n\n"
            "Run environment, tmux, agent skill, and terminfo preflight checks.\n\n"
            "Options:\n"
            "  -h, --help  Show this help message and exit\n"
        )
        return 0
    rows: list = []

    def add(level: str, label: str, detail: str = "") -> None:
        rows.append((level, label, detail))

    add("PASS", "prefix", _env("BRIDGE_PREFIX", "kore-"))

    for tool in ("tmux", "claude"):
        where = shutil.which(tool)
        if where:
            add("PASS", f"{tool} on PATH", where)
        else:
            add("WARN" if tool == "claude" else "FAIL", f"{tool} on PATH", "not found")

    tmux_hint: list = []
    if shutil.which("tmux"):
        tv, ver = _tmux_version()
        if ver is None:
            add("PASS", "tmux version", tv or "unknown")
        elif ver < TMUX_RECOMMENDED:
            add("WARN", "tmux version", f"{tv} — works, but " + _tmux_degraded(ver))
            tmux_hint = _tmux_upgrade_steps()
        else:
            add("PASS", "tmux version", tv)

    for label, path in (("install dir", PKG), ("runtime dir", RUNTIME_DIR)):
        fs = _fs_type(path)
        if fs in _NET_FS:
            add("WARN", f"{label} on local disk", f"{path} is on {fs} — move it to local disk")
        else:
            add("PASS", f"{label} on local disk", f"{path} ({fs or 'unknown'})")

    token = _env("AGENT_TOKEN", "")
    if token:
        add("PASS", "agent token", "set (client /exec fenced)")
    elif os.path.exists(AGENT_TOKEN_FILE):
        add("PASS", "agent token", f"minted at {AGENT_TOKEN_FILE}")
    else:
        add("WARN", "agent token", "none yet — `kore server` mints one on first start")

    agents_file = _env("AGENTS_FILE", os.path.join(RUNTIME_DIR, "agents.json"))
    adir = os.path.dirname(agents_file) or "."
    if os.path.isdir(adir) and os.access(adir, os.W_OK):
        add("PASS", "agents dir writable", adir)
    elif not os.path.exists(adir):
        add("WARN", "agents dir", f"{adir} does not exist yet")
    else:
        add("FAIL", "agents dir writable", adir)

    if os.path.exists(agents_file):
        try:
            data = json.load(open(agents_file, encoding="utf-8"))
            ttl = float(_env("AGENT_TTL", "45"))
            now = time.time()
            fresh = [
                ip for ip, r in data.items()
                if isinstance(r, dict) and now - float(r.get("last_seen", 0)) <= ttl
            ]
            add("PASS" if fresh else "WARN", "agents.json", f"{len(data)} client(s), {len(fresh)} TTL-fresh")
        except Exception as e:
            add("FAIL", "agents.json", f"unparseable: {e}")
    else:
        add("WARN", "agents.json", f"none yet at {agents_file}")

    ip = _detect_node_ip()
    if ip == "127.0.0.1":
        add("WARN", "node-ip autodetect", "collapsed to 127.0.0.1 — set --node-ip / $KORE_NODE_IP")
    else:
        add("PASS", "node-ip", ip)

    tok_file = _active_wb_token_file(_runfile_read())
    if os.path.exists(tok_file):
        mode = oct(os.stat(tok_file).st_mode & 0o777)
        add("PASS" if mode == "0o600" else "WARN", "WB token file", f"{tok_file} mode {mode}")
    else:
        add("PASS", "WB token file", f"will be generated at {tok_file}")

    # Additional multiplexer checks: terminfo & KORE_* terminal env
    from kore.cli_cmds.cluster import _terminfo_entry_installed  # noqa: PLC0415
    ti_ok = _terminfo_entry_installed("xterm-kore")
    add("PASS" if ti_ok else "WARN", "xterm-kore terminfo", "installed" if ti_ok else "not installed (`kore terminfo setup`)")
    add(
        "PASS" if os.environ.get("KORE_BLOCK") else "PASS",
        "terminal env",
        f"KORE_BLOCK={os.environ.get('KORE_BLOCK') or '(outside kore terminal)'}",
    )

    # Immortal native-PTY health: PtyDaemon, kore-pty-shim, vt_store, libghostty-vt
    try:
        from kore.cli_cmds.cluster import _daemon_status_info  # noqa: PLC0415
        dinfo = _daemon_status_info()
        if dinfo.get("running"):
            add("PASS", "PtyDaemon", f"running pid={dinfo.get('pid') or '?'} ({dinfo.get('probe')}) "
                                     f"active={dinfo.get('sessions_active', 0)} dormant={dinfo.get('sessions_dormant', 0)}")
        else:
            add("WARN", "PtyDaemon", f"not running (socket {dinfo.get('socket_path')})")
        shim_mode = str(dinfo.get("shim_mode") or "")
        shim_bin = str(dinfo.get("shim_binary") or "")
        if shim_mode == "c99":
            add("PASS", "kore-pty-shim", f"C99 binary {shim_bin}")
        elif shim_mode == "disabled":
            add("PASS", "kore-pty-shim", "disabled (KORE_PTY_SHIM=0, direct PTY mode)")
        else:
            cc = dinfo.get("shim_compiler") or ""
            add("WARN", "kore-pty-shim", "Python fallback" + (f" (compiler available: {cc})" if cc else " (no C compiler)"))
        if dinfo.get("libghostty_vt"):
            add("PASS", "libghostty-vt", str(dinfo.get("libghostty_vt_path") or "available"))
        else:
            add("WARN", "libghostty-vt", "not found — stdlib VtEngine fallback active")
        add("PASS", "vt_store", f"{dinfo.get('vt_store_checkpoints', 0)} checkpoint(s) at {dinfo.get('vt_store_dir')}")
    except Exception as exc:  # noqa: BLE001
        add("WARN", "native-pty health", f"unavailable: {exc}")

    width = max(len(label) for _, label, _ in rows)
    worst = 0
    rank = {"PASS": 0, "WARN": 1, "FAIL": 2}
    mark = {"PASS": "✓", "WARN": "!", "FAIL": "✗"}
    sys.stdout.write("\nkore doctor\n" + "-" * (width + 12) + "\n")
    for level, label, detail in rows:
        worst = max(worst, rank[level])
        sys.stdout.write(f"  {mark[level]} {level:4} {label.ljust(width)}  {detail}\n")
    sys.stdout.write("\n")
    if tmux_hint:
        sys.stdout.write(f"  Upgrade tmux to {'.'.join(map(str, TMUX_RECOMMENDED))}+:\n")
        for line in tmux_hint:
            sys.stdout.write(f"    {line}\n")
        sys.stdout.write("\n")
    return 0 if worst < 2 else 1


# --------------------------------------------------------------------------- upgrade


def _vtuple(s: str) -> tuple:
    nums = re.findall(r"\d+", s.lstrip("vV"))[:3]
    return tuple(int(n) for n in nums) + (0,) * (3 - len(nums))


def _is_semver(s: str) -> bool:
    return bool(re.match(r"v?\d+\.\d+\.\d+$", s))


def _net_env() -> dict:
    env = os.environ.copy()
    for v in _PROXY_VARS:
        env.pop(v, None)
    env.update(_ORIG_PROXY)
    return env


def _gh_token() -> str:
    return (
        os.environ.get("KORE_GITHUB_TOKEN")
        or os.environ.get("GITHUB_TOKEN")
        or os.environ.get("GH_TOKEN")
        or ""
    )


def _git_url(tok: str = "") -> str:
    if tok:
        return f"https://x-access-token:{tok}@github.com/{REPO}.git"
    return f"https://github.com/{REPO}.git"


def _redact(s: str) -> str:
    return re.sub(r"x-access-token:[^@]*@", "x-access-token:***@", s)


def _latest_tag(tok: str) -> tuple:
    try:
        r = subprocess.run(
            ["git", "ls-remote", "--tags", "--refs", _git_url(tok)],
            capture_output=True, text=True, env=_net_env(), timeout=30,
        )
    except FileNotFoundError:
        return "", "git is not installed"
    except subprocess.TimeoutExpired:
        return "", "timed out reaching github.com"
    if r.returncode != 0:
        return "", _redact((r.stderr or "git ls-remote failed").strip())
    tags = [ln.rsplit("/", 1)[-1].strip() for ln in r.stdout.splitlines() if _is_semver(ln.rsplit("/", 1)[-1].strip())]
    if not tags:
        return "", "no vX.Y.Z tags on the remote"
    return sorted(tags, key=_vtuple)[-1], ""


def _proxy_opener():
    import urllib.request  # noqa: PLC0415
    pmap = {}
    for scheme in ("http", "https"):
        val = (
            _ORIG_PROXY.get(f"{scheme}_proxy")
            or _ORIG_PROXY.get(f"{scheme.upper()}_PROXY")
            or _ORIG_PROXY.get("all_proxy")
            or _ORIG_PROXY.get("ALL_PROXY")
        )
        if val:
            pmap[scheme] = val
    return urllib.request.build_opener(urllib.request.ProxyHandler(pmap))


def _latest_tag_http() -> tuple:
    try:
        with _proxy_opener().open(f"https://github.com/{REPO}/releases/latest", timeout=30) as r:
            tag = r.geturl().rstrip("/").rsplit("/", 1)[-1]
    except Exception as e:
        return "", f"could not reach github.com ({type(e).__name__}: {e})"
    return (tag, "") if _is_semver(tag) else ("", f"no release tag in {tag!r}")


def _install_source() -> tuple:
    root = os.path.dirname(os.path.dirname(PKG))
    if os.path.isfile(os.path.join(root, ".kore-install")):
        return "script", root
    if os.path.isdir(os.path.join(root, ".git")):
        return "clone", root
    if shutil.which("uv"):
        try:
            r = subprocess.run(["uv", "tool", "list"], capture_output=True, text=True, timeout=10)
            if r.returncode == 0 and any(ln.strip().split(" ")[0] == "kore" for ln in r.stdout.splitlines()):
                return "uv-tool", ""
        except Exception:
            pass
    return "other", ""


def _upgrade_script(root: str, ref: str) -> int:
    marker: dict = {}
    try:
        with open(os.path.join(root, ".kore-install"), encoding="utf-8") as f:
            for line in f:
                if "=" in line:
                    k, v = line.strip().split("=", 1)
                    marker[k] = v
    except OSError:
        pass
    try:
        with _proxy_opener().open(INSTALL_URL, timeout=30) as r:
            script = r.read()
    except Exception as e:
        sys.stderr.write(f"could not download the installer {INSTALL_URL}: {e}\n")
        return 1
    env = _net_env()
    env["KORE_VERSION"] = ref
    env["KORE_INSTALL_DIR"] = os.path.dirname(root)
    if marker.get("bin_dir"):
        env["KORE_BIN_DIR"] = marker["bin_dir"]
    if marker.get("repo"):
        env["KORE_REPO"] = marker["repo"]
    env["KORE_PYTHON"] = sys.executable
    sys.stdout.write(f"  $ curl -fsSL {INSTALL_URL} | sh -s -- --version {ref}\n\n")
    return subprocess.run(["sh", "-s", "--", "--no-modify-path"], input=script, env=env).returncode


def _upgrade_uvtool(ref: str, tok: str) -> int:
    spec = f"git+{_git_url(tok)}@{ref}"
    cmd = ["uv", "tool", "install", "--reinstall", spec]
    sys.stdout.write("  $ " + _redact(" ".join(cmd)) + "\n\n")
    return subprocess.run(cmd, env=_net_env()).returncode


def _upgrade_clone(root: str, ref: str, explicit: bool) -> int:
    env = _net_env()
    if explicit:
        subprocess.run(["git", "-C", root, "fetch", "--tags", "--quiet"], env=env)
        return subprocess.run(["git", "-C", root, "checkout", ref], env=env).returncode
    return subprocess.run(["git", "-C", root, "pull", "--ff-only"], env=env).returncode


def _upgrade(rest: list) -> int:
    ap = argparse.ArgumentParser(
        prog="kore upgrade",
        description="Upgrade kore to the latest release (or a pinned --version).",
    )
    ap.add_argument("--version", "--ref", dest="ref", default="", metavar="REF")
    ap.add_argument("--check", action="store_true")
    args = ap.parse_args(rest)

    tok = _gh_token()
    kind, root = _install_source()
    cur = _VERSION
    ref, latest = args.ref, ""
    if not ref:
        latest, err = _latest_tag(tok)
        if not latest:
            latest, err2 = _latest_tag_http()
            err = err if latest else f"{err}; {err2}"
        if not latest:
            sys.stderr.write(f"could not determine the latest release tag: {err}.\n")
            return 1
        ref = latest

    cur_v = _vtuple(cur) if _is_semver(cur) else None
    ref_v = _vtuple(ref) if _is_semver(ref) else None
    tag = "  (latest release)" if latest and ref == latest else ""
    sys.stdout.write(f"\nkore {cur}  →  {ref}{tag}    [{kind} install]\n")
    if cur_v and ref_v and ref_v == cur_v and not args.ref:
        sys.stdout.write("already up to date.\n\n")
        return 0
    if args.check:
        if cur_v and ref_v and ref_v > cur_v:
            sys.stdout.write("a newer version is available — run `kore upgrade` to install.\n\n")
        return 0
    if kind == "other":
        sys.stdout.write(f"\nreinstall with:\n    curl -fsSL {INSTALL_URL} | sh\n\n")
        return 1

    if kind == "script":
        rc = _upgrade_script(root, ref)
    elif kind == "clone":
        rc = _upgrade_clone(root, ref, bool(args.ref))
    else:
        rc = _upgrade_uvtool(ref, tok)
    if rc != 0:
        sys.stderr.write("\nupgrade failed (see output above).\n")
        return 1
    sys.stdout.write("\n✓ upgraded. Apply with:  kore down && kore\n\n")
    return 0


# ----------------------------------------------------------------- Backwards-compat HTTP shim


def _cli_server_url() -> str:
    from kore.cli_runtime import discover_server_url  # noqa: PLC0415
    return discover_server_url()


def _cli_wb_token() -> str:
    from kore.cli_runtime import discover_wb_token  # noqa: PLC0415
    return discover_wb_token()


def _cli_http_json(
    method: str,
    path: str,
    *,
    body: dict | None = None,
    raw_body: bytes | None = None,
    extra_headers: dict[str, str] | None = None,
    timeout: float = 30.0,
) -> tuple[int, Any]:
    from kore.cli_runtime import KoreApiClient  # noqa: PLC0415
    cli = KoreApiClient(timeout=timeout)
    return cli.request(method, path, body=body, raw_body=raw_body, extra_headers=extra_headers, timeout=timeout)


# Sentinel reference so cli_runtime detects monkeypatching of `cli._cli_http_json`!
_ORIG_CLI_HTTP_JSON = _cli_http_json


def _mcp_help() -> int:
    sys.stdout.write(
        "usage: kore mcp\n\n"
        "Run the Kore MCP-over-stdio server (kore-bridge.py).\n\n"
        "Options:\n"
        "  -h, --help  Show this help message and exit\n"
    )
    return 0


# ----------------------------------------------------------------- Unified Entrypoint


def main(argv: list[str] | None = None) -> int:
    from kore.cli_cmds import ALL_COMMANDS, dispatch_command, render_root_help  # noqa: PLC0415
    from kore.cli_runtime import (  # noqa: PLC0415
        EXIT_OK,
        EXIT_USAGE,
        CliContext,
        CliError,
        GlobalOptions,
        Style,
        UsageError,
        extract_global_flags,
    )

    raw = list(sys.argv[1:] if argv is None else argv)
    _apply_env_defaults()

    # Multicall support: argv[0] == kore-open -> `kore open ...`
    prog_base = os.path.basename(sys.argv[0] or "") if argv is None else ""
    if prog_base == "kore-open" and (not raw or raw[0] not in ALL_COMMANDS):
        raw = ["open", *raw]

    opts = GlobalOptions.from_env()
    try:
        # Parse ONLY flags appearing before the first positional command token
        opts, tail = extract_global_flags(raw, stop_at_positional=True)

        # Apply legacy cluster-identity flags to KORE_* env before dispatch
        if opts.agents_file is not None:
            _set_env("AGENTS_FILE", opts.agents_file)
        if opts.agent_token is not None:
            _set_env("AGENT_TOKEN", opts.agent_token)
        if opts.prefix is not None:
            _set_env("BRIDGE_PREFIX", opts.prefix)
        if opts.node_ip is not None:
            _set_env("NODE_IP", opts.node_ip)

        # Handle root --help / -h / --version / -V (before any subcommand)
        if tail and tail[0] in ("-h", "--help"):
            sys.stdout.write(render_root_help(_VERSION, style=Style.for_ctx(opts)))
            return EXIT_OK
        if tail and tail[0] in ("-V", "--version"):
            sys.stdout.write(f"kore {_VERSION}\n")
            return EXIT_OK

        # Bare `kore` (no subcommand) -> one-command start (`kore server`), unless target/output flags were given
        if not tail:
            if opts.host or opts.session or opts.block or opts.window or opts.client or opts.as_json or opts.quiet:
                raise UsageError("missing command (run `kore --help` for usage)")
            return _server([])

        command = tail[0]
        rest = tail[1:]

        if command not in ALL_COMMANDS:
            st = Style.for_stderr(opts)
            if command.startswith("-"):
                sys.stderr.write(f"{st.red('kore:')} unknown option {command!r} (run `kore --help`)\n")
            else:
                sys.stderr.write(f"{st.red('kore:')} unknown command {command!r} (run `kore --help`)\n")
            return EXIT_USAGE

        # Legacy pass-through commands
        if command == "down":
            return _down(rest)
        if command == "upgrade":
            return _upgrade(rest)
        if command == "doctor":
            return _doctor(rest)
        if command == "mcp":
            if any(a in ("-h", "--help") for a in rest):
                return _mcp_help()
            return _run(_SCRIPTS[command], rest)
        if command in _SCRIPTS:
            return _run(_SCRIPTS[command], rest)

        ctx = CliContext(opts)
        return dispatch_command(command, rest, ctx)

    except CliError as exc:
        # Exit 2 aborts before writing any stdout JSON; errors always go to stderr.
        st = Style.for_stderr(opts)
        sys.stderr.write(f"{st.red('kore:')} {exc.message}\n")
        return exc.code
    except SystemExit as exc:
        return int(exc.code) if isinstance(exc.code, int) else 0


if __name__ == "__main__":
    sys.exit(main())
