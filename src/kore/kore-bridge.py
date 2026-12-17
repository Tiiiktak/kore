#!/usr/bin/env python3
"""kore MCP server — exposes worker-node Claude Code sessions to an MCP client.

Mechanism: a "kore session" is a tmux session named `kore-<name>` on a node, running
the interactive Claude Code CLI. We drive it with `tmux send-keys` and read it with
`tmux capture-pane`, inferring busy/waiting/idle from the CLI's own UI strings.

Routing is per node and needs no configuration: a command for THIS host (the server's
own node) runs here directly with `subprocess`; a command for any other node is POSTed
to that node's kore-agent over HTTP. The server is therefore also a worker — a single
machine needs nothing but the server itself, and extra nodes join as clients whose
agents register into the roster.

Transport: MCP over stdio. stdout carries protocol JSON only; diagnostics go to
stderr.
"""

from __future__ import annotations

import inspect
import json
import os
import re
import shlex
import sys
import tempfile
import threading
import time
import types
from typing import Any

def _bridge_version() -> str:
    try:
        pkg_parent = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        if pkg_parent not in sys.path:
            sys.path.insert(0, pkg_parent)
        import kore  # noqa: PLC0415
        return str(getattr(kore, "__version__", "") or "0.8.1")
    except Exception:  # noqa: BLE001
        return "0.8.1"


PROTOCOL_VERSION = "2025-06-18"
SERVER_NAME = "kore"
SERVER_VERSION = _bridge_version()

TMUX_PREFIX = os.environ.get("KORE_BRIDGE_PREFIX", "kore-")
REGISTRY_FILE = os.path.expanduser(os.environ.get("KORE_REGISTRY", "~/.kore/sessions.json"))
MAX_OUTPUT_CHARS = int(os.environ.get("KORE_MAX_OUTPUT_CHARS", "20000"))

# --------------------------------------------------------------------- routing
# How this engine reaches a node. There is no switch: `sh()` decides per node. A command
# for THIS host (the server's own node, see _local_node_ip) runs here with subprocess; a
# command for any other node is POSTed to that node's kore-agent /exec. So the server is
# also a worker, and the cluster is "self + whatever clients have registered".
#
# The node_ip -> agent-url registry. SEPARATE from REGISTRY_FILE (the name -> node_ip
# *session* registry above): that one maps a session to where it lives, this one maps a
# node to the HTTP agent that reaches it. A client's kore-agent writes it (by POSTing to
# the server's register door); the engine only ever reads it.
# Default is host-LOCAL (not ~/.kore): read on every remote command and rewritten by every
# heartbeat, it must not sit on an NFS home that can stall one open() for minutes. Keep in
# sync with cli.RUNTIME_DIR.
KORE_AGENTS_FILE = os.path.expanduser(os.environ.get("KORE_AGENTS_FILE") or os.path.join(
    os.environ.get("KORE_RUNTIME_DIR") or os.path.join(tempfile.gettempdir(), f"kore-{os.getuid()}"),
    "agents.json"))
KORE_HOSTS_FILE = os.path.expanduser(os.environ.get("KORE_HOSTS_FILE") or os.path.join(
    os.environ.get("KORE_RUNTIME_DIR") or os.path.join(tempfile.gettempdir(), f"kore-{os.getuid()}"),
    "hosts.json"))
# How long an agent's registry entry is trusted after its last heartbeat. Generous on
# purpose (heartbeat ~15s): a node that flaps for one missed beat must not vanish from
# the roster. Readers filter by this; nobody deletes a stale entry (flap-safe).
KORE_AGENT_TTL = float(os.environ.get("KORE_AGENT_TTL", "45"))
# Shared secret the engine presents to a client agent's /exec and /tap. Empty = auth
# off, which an agent refuses unless it is bound to localhost. A leaked token is
# arbitrary RCE on every node, so it is the whole structural fence in front of /exec.
KORE_AGENT_TOKEN = os.environ.get("KORE_AGENT_TOKEN", "")
# Override node-ip autodetect (the egress IP a peer would reach this host by). Read by
# _local_node_ip here and by kore-agent on the node; the escape hatch when autodetect
# picks the wrong interface.
KORE_NODE_IP = os.environ.get("KORE_NODE_IP", "").strip()

# Legacy "Claude Code is working" strings. Current Claude Code no longer prints most of them;
# pane_state() uses them only as a fallback and only on the last lines of the pane.
BUSY_MARKERS = ("esc to interrupt", "Topsy-turvying", "Thinking", "esc to cancel", "Generating")
READY_MARKERS = ("bypass permissions", "Welcome back", "for getting started", "What can I help", ">")
CHROME_MARKERS = (
    "───", "━━━", "bypass permissions", "new task?", "/clear to save",
    "shift+tab", "← for agents", "⏵⏵",
)

ANSI_RE = re.compile(r"\x1b\[[0-9;?]*[a-zA-Z]|\x1b\][^\x07]*\x07|\x1b[()][AB012]")
IP_RE = re.compile(r"^\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3}\Z")
SESSION_NAME_RE = re.compile(r"^[a-zA-Z0-9_-]{1,64}\Z")
TMUX_KEY_RE = re.compile(r"^[A-Za-z0-9-]{1,16}\Z")
ENV_KEY_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]{0,63}\Z")

_stdout_lock = threading.Lock()
_session_locks: dict[str, threading.RLock] = {}
_session_locks_guard = threading.Lock()


def log(msg: str) -> None:
    print(f"[kore-bridge] {msg}", file=sys.stderr, flush=True)


def validate_ip(ip: str) -> str:
    if not isinstance(ip, str) or "\n" in ip or "\r" in ip or not IP_RE.match(ip):
        raise ValueError(f"invalid node IP: {ip!r}")
    if not all(0 <= int(p) <= 255 for p in ip.split(".")):
        raise ValueError(f"IP octets out of range: {ip!r}")
    return ip


def norm_name(name: str) -> str:
    if not isinstance(name, str) or "\n" in name or "\r" in name:
        raise ValueError(f"invalid session name: {name!r} (alphanumeric, - and _ only, <=64 chars)")
    raw = name if name.startswith(TMUX_PREFIX) else TMUX_PREFIX + name
    if not SESSION_NAME_RE.match(raw):
        raise ValueError(f"invalid session name: {name!r} (alphanumeric, - and _ only, <=64 chars)")
    return raw


def quote_path(p: str) -> str:
    """Quote a path for a remote shell while keeping a leading `~` expandable.

    Plain `shlex.quote("~")` yields `'~'`, which no shell expands, so the default
    cwd would break. `~/x` becomes `"$HOME"'/x'`: $HOME still expands, the rest is
    literal, and nothing a caller supplies can end the quoting early.
    """
    if p == "~":
        return '"$HOME"'
    if p.startswith("~/"):
        return '"$HOME"' + shlex.quote("/" + p[2:])
    return shlex.quote(p)


def validate_key(key: str) -> str:
    """tmux key names only. `key` is interpolated into a remote command, and every
    real tmux key (Enter, Escape, C-c, M-x, PageUp, F1, BSpace…) fits this shape, so
    anything else is a caller trying to append a second command."""
    if not isinstance(key, str) or "\n" in key or "\r" in key or not TMUX_KEY_RE.match(key):
        raise ValueError(f"invalid tmux key: {key!r} (letters, digits and - only, <=16 chars)")
    return key


def validate_env_map(env: dict[str, Any] | None) -> dict[str, str]:
    """Strictly validate caller env keys and reject NUL/CR/LF in values."""
    if not env:
        return {}
    out: dict[str, str] = {}
    for raw_k, raw_v in env.items():
        k = str(raw_k)
        v = str(raw_v)
        if not ENV_KEY_RE.match(k):
            raise ValueError(f"invalid environment variable name: {raw_k!r}")
        if "\x00" in v or "\r" in v or "\n" in v:
            raise ValueError(f"invalid control character in environment variable value for {k!r}")
        out[k] = v
    return out


def session_lock(node_ip: str, name: str) -> threading.RLock:
    """Serialize commands per session so concurrent sends cannot interleave keystrokes."""
    key = f"{node_ip}/{name}"
    with _session_locks_guard:
        lock = _session_locks.get(key)
        if lock is None:
            lock = threading.RLock()
            _session_locks[key] = lock
        return lock


def sh(node_ip: str, cmd: str, timeout: int = 30) -> dict[str, Any]:
    """Run one shell command "on node_ip" and return {stdout, stderr, rc}.

    The single chokepoint every kore_* verb and every koreops read/write ultimately funnels
    through, which is why routing lives here and nowhere else. The decision is per node and
    needs no configuration: the server's OWN node runs locally; any other node is reached
    over HTTP. Both backends honour the SAME contract — a dict with exactly stdout/stderr/rc
    — so callers (kore_start's `"OK" in stdout`, node_run's `rc`) never learn which ran it.
    """
    if node_ip == _local_node_ip():
        return _sh_local(node_ip, cmd, timeout)
    return _sh_http(node_ip, cmd, timeout)


def _sh_local(node_ip: str, cmd: str, timeout: int = 30) -> dict[str, Any]:
    """Self node: run right here with subprocess (`node_ip` is this host)."""
    import signal  # noqa: PLC0415
    import subprocess  # noqa: PLC0415 - kept local to the backend that uses it

    # Strip inherited TMUX/TMUX_PANE so local Kore tmux commands never leak into an
    # unrelated outer tmux socket (while preserving TMUX_TMPDIR for isolated tests).
    child_env = dict(os.environ)
    child_env.pop("TMUX", None)
    child_env.pop("TMUX_PANE", None)

    proc = subprocess.Popen(
        cmd,
        shell=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        errors="replace",
        env=child_env,
        start_new_session=True,
    )
    try:
        stdout, stderr = proc.communicate(timeout=timeout)
        return {"stdout": stdout, "stderr": stderr, "rc": proc.returncode}
    except subprocess.TimeoutExpired:
        try:
            os.killpg(proc.pid, signal.SIGTERM)
        except OSError:
            pass
        try:
            proc.wait(timeout=1.0)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except OSError:
                pass
            try:
                proc.wait(timeout=2.0)
            except subprocess.TimeoutExpired:
                pass
        return {"stdout": "", "stderr": f"command timed out after {timeout}s", "rc": 124}
    except BaseException:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except OSError:
            pass
        try:
            proc.wait(timeout=1.0)
        except Exception:  # noqa: BLE001
            pass
        raise
    finally:
        for stream in (proc.stdout, proc.stderr):
            if stream is not None:
                try:
                    stream.close()
                except OSError:
                    pass


def _resolve_reverse_proxy_url() -> str:
    """Resolve the loopback internal reverse-agent proxy URL for subprocess callers.

    Reads `KORE_REVERSE_PROXY_URL` first, then falls back to `<runtime_dir>/reverse_proxy.url`
    written by `server.py`. Only accepts loopback `http://127.0.0.1:...`, `http://[::1]:...`,
    or `http://localhost:...` URLs.
    """
    candidates: list[str] = []
    env_url = os.environ.get("KORE_REVERSE_PROXY_URL", "").strip().rstrip("/")
    if env_url:
        candidates.append(env_url)
    dirs: list[str] = []
    for d in (
        os.environ.get("KORE_RUNTIME_DIR", "").strip(),
        os.path.dirname(os.path.abspath(KORE_AGENTS_FILE)) if KORE_AGENTS_FILE else "",
        os.path.join(tempfile.gettempdir(), f"kore-{os.getuid()}"),
    ):
        if d:
            ad = os.path.abspath(os.path.expanduser(d))
            if ad not in dirs:
                dirs.append(ad)
    for d in dirs:
        url_file = os.path.join(d, "reverse_proxy.url")
        try:
            with open(url_file, encoding="utf-8") as fh:
                val = fh.read().strip().rstrip("/")
            if val:
                candidates.append(val)
        except OSError:
            continue
    for cand in candidates:
        low = cand.lower()
        if low.startswith(("http://127.0.0.1:", "http://[::1]:", "http://localhost:")):
            return cand
    return ""


def _is_reverse_node(node_ip: str, url: str = "") -> bool:
    if str(url or "").strip().lower().startswith("reverse://"):
        return True
    rec = agents_load().get(node_ip)
    if isinstance(rec, dict):
        if str(rec.get("transport") or "").strip().lower() == "reverse_ws":
            return True
        if str(rec.get("agent_url") or "").strip().lower().startswith("reverse://"):
            return True
    return False


def _reverse_proxy_post(
    node_ip: str,
    op: str,
    body: dict[str, Any] | None = None,
    timeout: float = 45.0,
) -> Any:
    validate_ip(node_ip)
    proxy_url = _resolve_reverse_proxy_url()
    if not proxy_url:
        raise RuntimeError(
            f"reverse agent {node_ip} is not connected in-process and KORE_REVERSE_PROXY_URL / "
            f"reverse_proxy.url is unavailable"
        )
    return _http_pool().post_json(
        proxy_url,
        f"/_internal/reverse-agent/{node_ip}/{op}",
        body or {},
        token=KORE_AGENT_TOKEN,
        timeout=timeout,
    )


def _sh_http(node_ip: str, cmd: str, timeout: int = 30) -> dict[str, Any]:
    """Remote node command: prefers ReverseAgentHub, else loopback reverse proxy, else pooled HTTP/HTTPS /exec."""
    validate_ip(node_ip)
    if is_node_suspended(node_ip):
        raise RuntimeError(f"node {node_ip} is explicitly suspended")
    hub = _get_reverse_hub()
    if hub is not None and hub.get(node_ip) is not None:
        r = hub.rpc(node_ip, "exec", {"cmd": cmd, "timeout": timeout}, timeout=timeout + 15)
        if not isinstance(r, dict):
            raise RuntimeError(f"reverse agent {node_ip} /exec returned non-JSON-object: {r!r:.120}")
        return {"stdout": r.get("stdout", ""), "stderr": r.get("stderr", ""),
                "rc": int(r.get("rc", 0))}
    url = resolve_agent_url(node_ip)
    if _is_reverse_node(node_ip, url):
        r = _reverse_proxy_post(node_ip, "exec", {"cmd": cmd, "timeout": timeout}, timeout + 15)
        if not isinstance(r, dict):
            raise RuntimeError(f"reverse proxy {node_ip} /exec returned non-JSON-object: {r!r:.120}")
        return {"stdout": r.get("stdout", ""), "stderr": r.get("stderr", ""),
                "rc": int(r.get("rc", 0))}
    r = _agent_post(url, "/exec", {"cmd": cmd, "timeout": timeout}, timeout + 15)
    if not isinstance(r, dict):
        raise RuntimeError(f"agent {url} /exec returned non-JSON-object: {r!r:.120}")
    return {"stdout": r.get("stdout", ""), "stderr": r.get("stderr", ""),
            "rc": int(r.get("rc", 0))}


def _load_node_runtime():
    pkg_parent = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    if pkg_parent not in sys.path:
        sys.path.insert(0, pkg_parent)
    from kore import node_runtime as _nr  # noqa: PLC0415
    return _nr


def _load_router():
    pkg_parent = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    if pkg_parent not in sys.path:
        sys.path.insert(0, pkg_parent)
    from kore.backends.router import default_router  # noqa: PLC0415
    return default_router


def _load_multihost():
    pkg_parent = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    if pkg_parent not in sys.path:
        sys.path.insert(0, pkg_parent)
    from kore import multihost as _mh  # noqa: PLC0415
    return _mh


def _get_reverse_hub():
    try:
        return _load_multihost().get_reverse_hub()
    except Exception:  # noqa: BLE001
        return None


_host_reg_lock = threading.Lock()
_host_reg_instance = None
_host_reg_path = ""


def host_registry():
    """Host-local multi-endpoint & explicit-suspend registry (REX-26)."""
    global _host_reg_instance, _host_reg_path
    with _host_reg_lock:
        if _host_reg_instance is None or _host_reg_path != KORE_HOSTS_FILE:
            mh = _load_multihost()
            _host_reg_instance = mh.HostRegistry(KORE_HOSTS_FILE)
            _host_reg_path = KORE_HOSTS_FILE
        return _host_reg_instance


def suspend_node(node_ip: str) -> bool:
    """Persistently suspend/disconnect a remote node without deleting its config (REX-26)."""
    return bool(host_registry().suspend_host(node_ip))


def resume_node(node_ip: str) -> bool:
    """Re-enable a previously suspended remote node (REX-26)."""
    return bool(host_registry().resume_host(node_ip))


def is_node_suspended(node_ip: str) -> bool:
    try:
        return bool(host_registry().is_suspended(node_ip))
    except Exception:  # noqa: BLE001
        return False


def _load_chat_registry():
    pkg_parent = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    if pkg_parent not in sys.path:
        sys.path.insert(0, pkg_parent)
    from kore.chat import registry as _reg  # noqa: PLC0415
    return _reg


def _load_chat_binding():
    pkg_parent = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    if pkg_parent not in sys.path:
        sys.path.insert(0, pkg_parent)
    from kore.chat import binding as _bnd  # noqa: PLC0415
    return _bnd


_OLD_AGENT_RUNTIME_ERROR = (
    "该节点 kore-agent 版本较旧，不支持原生对话/交接；请在总览页点击该机器的「升级并重启」完成升级。"
)


def _is_http_404(exc: Exception) -> bool:
    import urllib.error  # noqa: PLC0415

    if isinstance(exc, urllib.error.HTTPError) and exc.code == 404:
        return True
    if getattr(exc, "code", None) == 404 or getattr(exc, "status", None) == 404:
        return True
    msg = str(exc)
    return "HTTP Error 404" in msg or "404: Not Found" in msg


def node_runtime_call(
    node_ip: str,
    op: str,
    params: dict[str, Any] | None = None,
    timeout: int = 30,
) -> dict[str, Any]:
    """Invoke a per-node runtime op (chat/structured/native-pty/ports/upload) locally,
    over ReverseAgentHub, via loopback reverse proxy, or via pooled HTTP/HTTPS /runtime."""
    validate_ip(node_ip)
    if node_ip == _local_node_ip():
        return _load_node_runtime().dispatch(op, params or {})
    if is_node_suspended(node_ip):
        return {"ok": False, "error": f"node {node_ip} is explicitly suspended"}
    hub = _get_reverse_hub()
    if hub is not None and hub.get(node_ip) is not None:
        r = hub.rpc(node_ip, "runtime", {"op": op, "params": params or {}}, timeout=timeout + 15)
        if not isinstance(r, dict):
            return {"ok": False, "error": f"reverse agent {node_ip} /runtime returned non-JSON-object"}
        return r
    url = resolve_agent_url(node_ip)
    if _is_reverse_node(node_ip, url):
        r = _reverse_proxy_post(node_ip, "runtime", {"op": op, "params": params or {}}, timeout + 15)
        if not isinstance(r, dict):
            return {"ok": False, "error": f"reverse proxy {node_ip} /runtime returned non-JSON-object"}
        return r
    r = _agent_post(url, "/runtime", {"op": op, "params": params or {}}, timeout + 15)
    if not isinstance(r, dict):
        return {"ok": False, "error": f"agent {url} /runtime returned non-JSON-object"}
    return r


def node_ping(node_ip: str, timeout: float = 10.0) -> dict[str, Any]:
    """Ping a node locally, over ReverseAgentHub, via loopback reverse proxy, or via HTTP /ping."""
    validate_ip(node_ip)
    if node_ip == _local_node_ip():
        return {"ok": True, "node_ip": node_ip, "self": True}
    if is_node_suspended(node_ip):
        return {"ok": False, "error": f"node {node_ip} is explicitly suspended"}
    hub = _get_reverse_hub()
    if hub is not None and hub.get(node_ip) is not None:
        conn = hub.get(node_ip)
        return {"ok": True, "node_ip": node_ip, "transport": "reverse_ws",
                **(conn.metadata() if conn is not None else {})}
    url = resolve_agent_url(node_ip)
    if _is_reverse_node(node_ip, url):
        r = _reverse_proxy_post(node_ip, "ping", {}, timeout=timeout)
        return r if isinstance(r, dict) else {"ok": False, "error": "invalid ping response"}
    hdrs = {"Authorization": "Bearer " + KORE_AGENT_TOKEN} if KORE_AGENT_TOKEN else {}
    status, _, data = _http_pool().request(url, "/ping", method="GET", headers=hdrs, timeout=timeout)
    if status < 200 or status >= 300:
        raise _load_multihost().AgentHttpError(status, "Error", data)
    return json.loads(data.decode("utf-8"))


def node_ports(node_ip: str, timeout: float = 15.0) -> dict[str, Any]:
    """List listening ports on a node locally, over ReverseAgentHub, via reverse proxy, or HTTP /ports."""
    validate_ip(node_ip)
    if node_ip == _local_node_ip():
        return _load_node_runtime().dispatch("ports_list", {})
    if is_node_suspended(node_ip):
        return {"ok": False, "error": f"node {node_ip} is explicitly suspended", "ports": []}
    hub = _get_reverse_hub()
    if hub is not None and hub.get(node_ip) is not None:
        r = hub.rpc(node_ip, "ports", {}, timeout=timeout)
        return r if isinstance(r, dict) else {"ok": False, "error": "invalid ports response", "ports": []}
    url = resolve_agent_url(node_ip)
    if _is_reverse_node(node_ip, url):
        r = _reverse_proxy_post(node_ip, "ports", {}, timeout=timeout)
        return r if isinstance(r, dict) else {"ok": False, "error": "invalid ports response", "ports": []}
    hdrs = {"Authorization": "Bearer " + KORE_AGENT_TOKEN} if KORE_AGENT_TOKEN else {}
    status, _, data = _http_pool().request(url, "/ports", method="GET", headers=hdrs, timeout=timeout)
    if status < 200 or status >= 300:
        raise _load_multihost().AgentHttpError(status, "Error", data)
    return json.loads(data.decode("utf-8"))


# ----------------------------------------------------------------- HTTP transport (REX-24)
#
# Thread-safe stdlib http.client.HTTPConnection/HTTPSConnection keep-alive pool replacing
# unpooled urllib.request.urlopen(). Supports optional TLS/mTLS and retries once on a
# stale keep-alive socket.

_agent_pool = None
_agent_pool_lock = threading.Lock()


def _http_pool():
    global _agent_pool
    if _agent_pool is not None:
        return _agent_pool
    with _agent_pool_lock:
        if _agent_pool is None:
            _agent_pool = _load_multihost().AgentHttpPool(max_per_host=8)
        return _agent_pool


def _agent_request(url: str, path: str, *, data: bytes | None = None,
                   query: dict[str, Any] | None = None, timeout: float = 45.0):
    """Open a streaming GET or raw request to an agent via AgentHttpPool (TLS-aware, no proxy)."""
    if data is None:
        return _http_pool().open_stream(
            url, path, query=query, token=KORE_AGENT_TOKEN, timeout=timeout
        )
    import io  # noqa: PLC0415

    hdrs = {"Content-Type": "application/json"}
    if KORE_AGENT_TOKEN:
        hdrs["Authorization"] = "Bearer " + KORE_AGENT_TOKEN
    status, _, raw = _http_pool().request(
        url, path, method="POST", body=data, headers=hdrs, query=query, timeout=timeout
    )
    if status < 200 or status >= 300:
        mh = _load_multihost()
        raise mh.AgentHttpError(status, "Error", raw)
    return io.BytesIO(raw)


def _agent_post(url: str, path: str, body: dict[str, Any], timeout: float = 45.0) -> Any:
    """POST a JSON body to an agent over the keep-alive pool (or reverse hub/proxy for reverse://)."""
    if str(url or "").strip().lower().startswith("reverse://"):
        ip = str(url).strip()[len("reverse://"):].split("/", 1)[0]
        op = path.lstrip("/").split("/", 1)[0] or "exec"
        hub = _get_reverse_hub()
        if hub is not None and hub.get(ip) is not None:
            return hub.rpc(ip, op, body, timeout=timeout)
        return _reverse_proxy_post(ip, op, body, timeout=timeout)
    return _http_pool().post_json(
        url, path, body, token=KORE_AGENT_TOKEN, timeout=timeout
    )


def _agent_stream(url: str, path: str, query: dict[str, Any], timeout: float = 6.0):
    """Open a dedicated streaming GET and hand back the raw HTTPResponse for line iteration."""
    return _http_pool().open_stream(
        url, path, query=query, token=KORE_AGENT_TOKEN, timeout=timeout
    )


# ------------------------------------------------------------------ pane helpers


def clean(text: str) -> str:
    text = ANSI_RE.sub("", text or "")
    lines = [ln.rstrip() for ln in text.splitlines()]
    while lines and not lines[-1]:
        lines.pop()
    out = "\n".join(lines)
    if len(out) > MAX_OUTPUT_CHARS:
        keep = MAX_OUTPUT_CHARS - 80
        out = f"...[clipped {len(out) - keep} earlier chars]...\n" + out[-keep:]
    return out


# --- session state detection -------------------------------------------------------------
# States: "busy" (Claude is working / retrying), "waiting" (Claude is blocked on a user
# choice: permission prompt, AskUserQuestion menu), "idle" (finished, prompt is free).
# Only the bottom of the pane counts: a stale spinner or marker far up the scrollback
# must never make a finished session look busy.
STATE_TAIL_LINES = 15
_SPIN = r"[✻✽✢✶✳✺✹✷✸*·•+✦◆]"
# Live spinner: "✻ Working… (27s · ↓ 1.5k tokens)", "* Cogitating… (12s · esc to interrupt)".
# The verb is random, so match the shape: glyph, words, ellipsis, "(" with a duration or
# the interrupt hint.
_ACTIVE_RE = re.compile(
    _SPIN + r"\s+\S[^\n]*?(?:…|\.\.\.)\s*\((?=[^)\n]*(?:\b\d+\s*[hms]\b|esc to interrupt))"
)
_RETRY_RE = re.compile(r"Waiting for API response|will retry in\b|Retrying in\b", re.I)
# Finished: "✻ Churned for 2m 13s · done 7:13 PM", "Baked for 40s".
_PAST_RE = re.compile(r"^\s*(?:" + _SPIN + r"\s+)?[A-Z][a-z-]+ed for \d+\s*[hms]\b|·\s*done\b")
# Choice menus: "❯ 1. Yes", "│ ❯ 1. Yes", plus the prompt captions around them.
_OPTION_CUR_RE = re.compile(r"^[\s│|]*❯\s*\d+[.)]\s+\S")
_OPTION_RE = re.compile(r"^[\s│|]*(?:❯\s*)?\d+[.)]\s+\S")
_ASK_RE = re.compile(
    r"Do you want to|Would you like to|Enter to select|↑/↓ to navigate|"
    r"Esc to cancel|Tab to amend|don't ask again", re.I)
# The empty input box Claude Code shows when it accepts free text ("❯ " on its own).
_EMPTY_PROMPT_RE = re.compile(r"^[\s│|]*[❯>]\s*$")
_RULE_RE = re.compile(r"^[\s─━╭╰│]*[─━]{8,}")


def _tail_lines(pane: str) -> list[str]:
    """Last STATE_TAIL_LINES non-empty lines of the pane, ANSI-stripped.

    The window is anchored on the input box when one is visible, so a long footer under
    it (subagent list, status lines) cannot push the spinner line out of the window."""
    lines = [ln.rstrip() for ln in ANSI_RE.sub("", pane or "").splitlines() if ln.strip()]
    end = len(lines)
    for i in range(len(lines) - 1, max(-1, len(lines) - 40), -1):
        if _EMPTY_PROMPT_RE.match(lines[i]) and i > 0 and _RULE_RE.match(lines[i - 1]):
            end = i + 1  # include the box itself; lines below are footer chrome
            break
    tail = lines[max(0, end - STATE_TAIL_LINES):end]
    return tail + lines[end:]


def pane_state(pane: str) -> str:
    """Classify a Claude Code pane as "busy", "waiting" or "idle" (see the block comment)."""
    tail = _tail_lines(pane)
    # waiting: a numbered choice menu with its cursor, and no free input box under it.
    for i in range(len(tail) - 1, -1, -1):
        ln = tail[i]
        if _EMPTY_PROMPT_RE.match(ln):
            break  # an empty input box below anything else means Claude takes free text
        if _OPTION_CUR_RE.match(ln):
            opts = sum(1 for x in tail if _OPTION_RE.match(x))
            if opts >= 2 or any(_ASK_RE.search(x) for x in tail):
                return "waiting"
    # busy / idle: the bottom-most status line decides.
    for ln in reversed(tail):
        if _RETRY_RE.search(ln) or _ACTIVE_RE.search(ln):
            return "busy"
        if _PAST_RE.search(ln):
            return "idle"
    # Legacy markers as a fallback signal, but only inside the tail window.
    if any(m in ln for ln in tail for m in BUSY_MARKERS):
        return "busy"
    return "idle"


def is_busy(pane: str) -> bool:
    return pane_state(pane) == "busy"


# --- hook-driven state (preferred over the scraper above) --------------------------------
# kore-agent's Claude Code hooks drop a per-session file on the node; the node is the agent's
# own host, so we fetch these over the same sh()/`/exec` path we use for everything else. A
# session with a usable hook record takes that state; anything else (adopted/pre-hook
# sessions, or a node where hooks aren't installed) falls back to pane_state() scraping.
#
# The dir is host-LOCAL (kore-agent's AGENT_STATE_DIR, under the runtime dir): hooks write it
# on every Claude turn, so it must never sit on an NFS home. Resolved ON THE NODE, in shell:
# the node's own runtime dir if its agent has made one, else the pre-0.5.7 ~/.kore location —
# so a client still running an older agent keeps reporting until it is upgraded.
_HOOK_STATE_DIR = ('d="${KORE_RUNTIME_DIR:-/tmp/kore-$(id -u)}/agent-state"; '
                   '[ -d "$d" ] || d="$HOME/.kore/agent-state"; ')
_HOOK_STATE_WRITE_DIR = 'd="${KORE_RUNTIME_DIR:-/tmp/kore-$(id -u)}/agent-state"; '


def node_hook_states(node_ip: str) -> dict[str, dict]:
    """All of a node's hook state records, {session_name: record}, in one round-trip."""
    cmd = (_HOOK_STATE_DIR + 'for f in "$d"/*.json; do [ -e "$f" ] || continue; '
           'printf "%s\\t" "$(basename "$f" .json)"; tr -d "\\n" < "$f"; printf "\\n"; done')
    out: dict[str, dict] = {}
    try:
        r = sh(node_ip, cmd, 20)
    except Exception:  # noqa: BLE001 - never let a missing/odd state dir break the roster
        return out
    for line in (r.get("stdout") or "").splitlines():
        if "\t" not in line:
            continue
        name, js = line.split("\t", 1)
        try:
            rec = json.loads(js)
            if isinstance(rec, dict):
                out[name] = rec
        except (json.JSONDecodeError, ValueError):
            pass
    return out


# System metrics for the overview dashboard: load / cpu / mem / disk / gpu, collected in ONE
# round trip per node (same shape as node_hook_states). Everything is best-effort — a missing
# file or tool just omits that field, never fails the call. $HOME picks the disk the user's
# sessions actually live on. nvidia-smi is optional (no GPU / not installed -> empty list).
_SYS_METRICS_CMD = (
    'echo "LOAD $(cat /proc/loadavg 2>/dev/null)"; '
    'echo "CPUS $(nproc 2>/dev/null || echo 0)"; '
    'echo "MEM $(awk \'/^MemTotal:/{t=$2} /^MemAvailable:/{a=$2} END{print t, a}\' /proc/meminfo 2>/dev/null)"; '
    'echo "DISK $(df -P -k "$HOME" 2>/dev/null | awk \'NR==2{print $3, $2}\')"; '
    'echo "KVER $(kore --version 2>/dev/null | awk \'{print $NF}\')"; ')
# GPU is opt-in (dashboard setting `sysinfo_gpu`): on a host whose NVIDIA driver is wedged (e.g.
# kernel module / userland version mismatch) nvidia-smi blocks in uninterruptible sleep — it
# can't be killed, so every poll strands another process and the whole sweep waits out the
# timeout, losing load/mem/disk with it.
_SYS_METRICS_GPU_CMD = (
    'echo GPU_START; '
    'nvidia-smi --query-gpu=utilization.gpu,memory.used,memory.total '
    '--format=csv,noheader,nounits 2>/dev/null; echo GPU_END')


def node_system_metrics(node_ip: str, gpu: bool = False) -> dict:
    """One node's {load1/5/15, cpus, mem_used_kb, mem_total_kb, disk_used_kb, disk_total_kb,
    gpus:[{util,mem_used,mem_total}]} in a single sh(). {} (not an error) when unreachable.
    `gpus` is only queried when `gpu` is set (see _SYS_METRICS_GPU_CMD); otherwise it's []."""
    try:
        r = sh(node_ip, _SYS_METRICS_CMD + (_SYS_METRICS_GPU_CMD if gpu else ""), 15)
    except Exception:  # noqa: BLE001 - a slow/absent node must not break the whole sweep
        return {}
    out: dict = {}
    gpus: list[dict] = []
    in_gpu = False
    for line in (r.get("stdout") or "").splitlines():
        line = line.strip()
        if line == "GPU_START":
            in_gpu = True
            continue
        if line == "GPU_END":
            in_gpu = False
            continue
        if in_gpu:
            parts = [p.strip() for p in line.split(",")]
            if len(parts) == 3:
                try:
                    gpus.append({"util": int(float(parts[0])), "mem_used": int(float(parts[1])),
                                 "mem_total": int(float(parts[2]))})
                except ValueError:
                    pass
            continue
        tag, _, rest = line.partition(" ")
        f = rest.split()
        try:
            if tag == "LOAD" and len(f) >= 3:
                out["load1"], out["load5"], out["load15"] = (float(f[0]), float(f[1]), float(f[2]))
            elif tag == "CPUS" and f:
                out["cpus"] = int(f[0])
            elif tag == "MEM" and len(f) >= 2:
                out["mem_total_kb"], out["mem_avail_kb"] = int(f[0]), int(f[1])
            elif tag == "DISK" and len(f) >= 2:
                out["disk_used_kb"], out["disk_total_kb"] = int(f[0]), int(f[1])
            elif tag == "KVER" and f:
                out["kore_version"] = f[0]
        except ValueError:
            pass
    out["gpus"] = gpus
    return out


def _read_hook_state(node_ip: str, name: str) -> dict | None:
    try:
        r = sh(node_ip, _HOOK_STATE_DIR + f'cat "$d/{name}.json" 2>/dev/null || true', 15)
    except Exception:  # noqa: BLE001
        return None
    txt = (r.get("stdout") or "").strip()
    if not txt:
        return None
    try:
        rec = json.loads(txt)
        return rec if isinstance(rec, dict) else None
    except (json.JSONDecodeError, ValueError):
        return None


def session_state(node_ip: str, name: str, pane: str,
                  states: dict[str, dict] | None = None) -> str:
    """kore state for a session: the hook record if it has one, else the pane scraper.

    Pass `states` (from node_hook_states) to classify a whole roster with one round-trip;
    omit it to fetch this one session's record on demand (the wait loop / single reads)."""
    rec = states.get(name) if states is not None else _read_hook_state(node_ip, name)
    st = rec.get("state") if rec else None
    if st in ("busy", "waiting", "idle"):
        ps = pane_state(pane)
        # Hooks fire only on transitions, so a missed one freezes the record. The scraper can
        # correct it in the two directions it provably gets right:
        #   idle/busy -> waiting: a choice/permission menu (AskUserQuestion) is up. The hook may
        #     still read busy (an in-turn question) or idle (a Stop fired with the menu left up).
        if st != "waiting" and ps == "waiting":
            return "waiting"
        #   idle -> busy: a live spinner is running, so Claude is plainly working even though the
        #     last hook we saw was idle — e.g. a long turn whose UserPromptSubmit/Stop hook never
        #     fired, or an adopted / pre-hook session frozen at SessionStart. A finished prompt
        #     scrapes as idle (past-tense marker, no live spinner), so this never makes a done
        #     session look busy.
        if st == "idle" and ps == "busy":
            return "busy"
        return st
    return pane_state(pane)   # ended / missing / unparsable -> fall back to scraping


def mark_busy(node_ip: str, name: str) -> None:
    """Optimistically flip a session to busy the instant we deliver input (cmux's
    afterExplicitInput), preserving any existing transcript_path/pane metadata in the
    hook file so Chat View never loses its transcript binding mid-turn."""
    try:
        sh(node_ip,
           _HOOK_STATE_WRITE_DIR + f'''python3 -I -c '
import json, os, sys, time
p = os.path.join(sys.argv[1], sys.argv[2] + ".json")
os.makedirs(sys.argv[1], mode=0o700, exist_ok=True)
rec = {{}}
try:
    with open(p) as f:
        d = json.load(f)
    if isinstance(d, dict):
        rec = d
except Exception:
    pass
now = round(time.time(), 3)
rec.update({{"state": "busy", "since": now, "event": "kore-input", "ts": now}})
tmp = p + ".tmp." + str(os.getpid())
with open(tmp, "w") as f:
    json.dump(rec, f)
os.replace(tmp, p)
' "$d" {shlex.quote(name)} 2>/dev/null || true''',
           15)
    except Exception:  # noqa: BLE001 - best-effort; the real hooks are authoritative
        pass


def has_session(node_ip: str, name: str) -> bool:
    # `=` forces an EXACT match. Without it tmux treats the target as a PREFIX, so
    # `has-session -t kore-test` matches an existing `kore-test-hook` — which both falsely
    # reports "already exists" on start and would let send/stop act on the WRONG session.
    # `name` is norm_name'd (SESSION_NAME_RE: letters/digits/-/_), so it needs no quoting.
    r = sh(node_ip, f"tmux has-session -t ={name} 2>/dev/null && echo YES || echo NO", 20)
    return "YES" in r["stdout"]


def capture(node_ip: str, name: str, lines: int = 120) -> str:
    return sh(node_ip, f"tmux capture-pane -t ={name}: -p -S -{int(lines)}", 20)["stdout"]


def send_keys(node_ip: str, name: str, literal: str | None = None, key: str | None = None) -> None:
    if key:
        r = sh(node_ip, f"tmux send-keys -t ={name}: {validate_key(key)}", 20)
    else:
        r = sh(node_ip, f"tmux send-keys -t ={name}: -l -- {shlex.quote(literal or '')}", 20)
    if int(r.get("rc") or 0) != 0:
        err = (r.get("stderr") or r.get("stdout") or f"tmux send-keys failed (rc={r.get('rc')})").strip()
        raise RuntimeError(err)


def summarize(node_ip: str, name: str) -> str:
    """Last few substantive lines, skipping Claude Code's UI chrome — the roster's 'what is it doing'."""
    try:
        lines = clean(capture(node_ip, name, 80)).splitlines()
        picked: list[str] = []
        for line in reversed(lines):
            s = line.strip()
            if not s or s in ("❯", ">", "$"):
                continue
            if any(m in s for m in CHROME_MARKERS):
                continue
            picked.append(s)
            if len(picked) >= 3:
                break
        picked.reverse()
        return "\n".join(picked) if picked else "(empty session)"
    except Exception:  # noqa: BLE001 - a roster entry must never break the listing
        return ""


# ---------------------------------------------------------------- registry (disk)


def _read_registry_file() -> dict[str, Any]:
    """Direct read. Only for the write path (register/unregister); readers use
    load_registry(), which never blocks the caller on the file."""
    try:
        with open(REGISTRY_FILE) as f:
            d = json.load(f)
        return d if isinstance(d, dict) else {}
    except (OSError, json.JSONDecodeError):
        return {}


# REGISTRY_FILE lives in KORE_STATE_HOME (~/.kore), which can be on NFS/GPFS, and
# kore_list() reads it on every roster poll. An open() that stalls there wedged the
# resident read agent past its deadline and got it SIGKILLed, so the board showed
# sessions dropping out. So readers get an in-memory copy. A background thread
# re-checks the file (stat, then re-read only if mtime/size changed) at most every
# REGISTRY_RECHECK_S, and a caller waits for that check only briefly. A stalled
# mount makes the copy stale; it never makes the caller wait. The writer is another
# process (the write agent), so the re-check is still needed. Stale data costs
# little: the roster takes the session list from tmux, and the registry only adds
# role/cwd.
REGISTRY_RECHECK_S = 2.0
REGISTRY_WAIT_S = 0.5          # wait for a re-check when a copy already exists
REGISTRY_FIRST_WAIT_S = 10.0   # wait for the first load (no copy yet)
REGISTRY_STUCK_S = 30.0        # a refresh older than this is presumed wedged on a dead mount
_reg_mu = threading.Lock()
_reg_cache: dict[str, Any] = {"data": None, "sig": None, "checked": 0.0, "thread": None,
                              "started": 0.0, "gen": 0}


def _registry_refresh(start_gen: int | None = None) -> None:
    try:
        if start_gen is None:
            with _reg_mu:
                start_gen = int(_reg_cache.get("gen", 0))
        try:
            st = os.stat(REGISTRY_FILE)
            sig: Any = (st.st_mtime_ns, st.st_size)
        except FileNotFoundError:
            sig = "missing"
        except OSError:
            return                              # keep the copy we have; retry later
        with _reg_mu:
            if sig == _reg_cache["sig"] and _reg_cache["data"] is not None:
                return
        if sig == "missing":
            data: dict[str, Any] | None = {}
        else:
            try:
                with open(REGISTRY_FILE) as f:
                    d = json.load(f)
                data = d if isinstance(d, dict) else {}
            except (OSError, json.JSONDecodeError):
                data = None                     # torn/unreadable: keep the old copy
        if data is not None:
            with _reg_mu:
                if (
                    _reg_cache["thread"] is threading.current_thread()
                    and int(_reg_cache.get("gen", 0)) == start_gen
                ):
                    _reg_cache["data"], _reg_cache["sig"] = data, sig
    finally:
        with _reg_mu:
            # Only the refresh that is still the current one clears the slot: a wedged
            # thread that finally returns must not wipe out its replacement.
            if _reg_cache["thread"] is threading.current_thread():
                _reg_cache["thread"] = None


def load_registry() -> dict[str, Any]:
    """name -> {node_ip, cwd, role, created_at}, as a copy. Never blocks on the file for
    longer than REGISTRY_WAIT_S once a first copy exists."""
    with _reg_mu:
        have = _reg_cache["data"] is not None
        fresh = have and time.monotonic() - _reg_cache["checked"] < REGISTRY_RECHECK_S
        t = _reg_cache["thread"]
        # A refresh stuck in open() on a dead mount never returns; without this the slot
        # stays taken forever and the copy never updates again, even after the mount heals.
        # Abandon it (it is a daemon thread) and start a fresh one.
        if t is not None and time.monotonic() - _reg_cache["started"] > REGISTRY_STUCK_S:
            t = None
        if not fresh and t is None:
            _reg_cache["checked"] = _reg_cache["started"] = time.monotonic()
            gen_snap = int(_reg_cache.get("gen", 0))
            t = threading.Thread(target=_registry_refresh, args=(gen_snap,), daemon=True, name="kore-registry")
            _reg_cache["thread"] = t
            t.start()
    if not fresh and t is not None:
        t.join(REGISTRY_WAIT_S if have else REGISTRY_FIRST_WAIT_S)
    with _reg_mu:
        data = _reg_cache["data"] or {}
        return {k: dict(v) if isinstance(v, dict) else v for k, v in data.items()}


_reg_write_mu = threading.Lock()


def _write_registry_locked(reg: dict[str, Any]) -> None:
    parent = os.path.dirname(os.path.abspath(REGISTRY_FILE))
    os.makedirs(parent, exist_ok=True)
    tmp = f"{REGISTRY_FILE}.tmp.{os.getpid()}.{threading.get_ident()}"
    try:
        with open(tmp, "w", encoding="utf-8") as f:
            json.dump(reg, f, ensure_ascii=False, indent=2)
            f.flush()
        os.replace(tmp, REGISTRY_FILE)
    finally:
        if os.path.exists(tmp):
            try:
                os.unlink(tmp)
            except OSError:
                pass
    with _reg_mu:
        # This process sees its own write at once. sig=None makes the next re-check
        # read the file again, which also picks up the new mtime.
        _reg_cache["gen"] = int(_reg_cache.get("gen", 0)) + 1
        _reg_cache["data"], _reg_cache["sig"] = dict(reg), None


def _with_registry_lock(fn):
    import fcntl  # noqa: PLC0415

    parent = os.path.dirname(os.path.abspath(REGISTRY_FILE))
    os.makedirs(parent, exist_ok=True)
    lock_path = f"{REGISTRY_FILE}.lock"
    with _reg_write_mu:
        with open(lock_path, "a+", encoding="utf-8") as lf:
            fcntl.flock(lf.fileno(), fcntl.LOCK_EX)
            try:
                return fn()
            finally:
                fcntl.flock(lf.fileno(), fcntl.LOCK_UN)


def save_registry(reg: dict[str, Any]) -> None:
    _with_registry_lock(lambda: _write_registry_locked(reg))


def register(
    name: str,
    node_ip: str,
    cwd: str,
    role: str,
    *,
    provider: str = "",
    runtime: str = "",
    view: str = "",
) -> None:
    def _do_register() -> None:
        reg = _read_registry_file()
        entry: dict[str, Any] = {
            "node_ip": node_ip,
            "cwd": cwd,
            "role": role,
            "created_at": time.strftime("%Y-%m-%dT%H:%M:%S"),
        }
        if provider:
            entry["provider"] = provider
        if runtime:
            entry["runtime"] = runtime
        if view:
            entry["default_view"] = view
        reg[name] = entry
        _write_registry_locked(reg)

    _with_registry_lock(_do_register)


def unregister(name: str) -> None:
    def _do_unregister() -> None:
        reg = _read_registry_file()
        if reg.pop(name, None) is not None:
            _write_registry_locked(reg)

    _with_registry_lock(_do_unregister)


# ------------------------------------------------------- agent registry (node->url)
#
# node_ip -> {agent_url, last_seen, started_at, pid, sessions:[...]}. A client's kore-agent
# POSTs its own record to the server's register door, which writes one key per agent under
# a file lock; the engine is a pure reader. Discovery is push-based: a client heartbeats
# itself into the roster, so the server never has to pull a node list from anywhere.


def agents_load() -> dict[str, Any]:
    """Tolerant read, exactly like load_registry: a missing or half-written file is an
    empty registry, never an exception — a torn write during an agent's RMW must not
    take the roster down."""
    try:
        with open(KORE_AGENTS_FILE) as f:
            d = json.load(f)
        return d if isinstance(d, dict) else {}
    except (OSError, json.JSONDecodeError):
        return {}


def agents_prune(agents: dict[str, Any] | None = None) -> dict[str, Any]:
    """Drop entries not seen within KORE_AGENT_TTL. Does NOT write — pruning is a read-time
    filter so a brief flap is survivable; only the owning agent ever removes its key."""
    agents = agents_load() if agents is None else agents
    now = time.time()
    return {
        ip: rec for ip, rec in agents.items()
        if isinstance(rec, dict) and now - float(rec.get("last_seen", 0) or 0) <= KORE_AGENT_TTL
    }


def resolve_agent_url(node_ip: str, *, probe_fn=None) -> str:
    """The agent URL for node_ip (with multi-endpoint failover when configured), or a clean refusal."""
    validate_ip(node_ip)
    if is_node_suspended(node_ip):
        raise RuntimeError(f"kore-agent for node {node_ip} is explicitly suspended")
    rec = agents_load().get(node_ip)
    if not isinstance(rec, dict) or (not rec.get("agent_url") and not rec.get("endpoints")):
        raise RuntimeError(f"no kore-agent registered for node {node_ip} "
                           f"(unknown node — has a client joined from there?)")
    age = time.time() - float(rec.get("last_seen", 0) or 0)
    if age > KORE_AGENT_TTL:
        raise RuntimeError(f"kore-agent for node {node_ip} is stale "
                           f"(last heartbeat {int(age)}s ago, TTL {int(KORE_AGENT_TTL)}s)")
    endpoints = rec.get("endpoints")
    if isinstance(endpoints, list) and len(endpoints) > 1:
        mh = _load_multihost()
        best, _ = mh.resolve_best_endpoint([str(e) for e in endpoints], probe_fn=probe_fn)
        if best:
            return best
    if rec.get("agent_url"):
        return str(rec["agent_url"])
    if isinstance(endpoints, list) and endpoints:
        return str(endpoints[0])
    raise RuntimeError(f"no reachable endpoint for node {node_ip}")


def agents_live() -> list[str]:
    """Every node_ip the engine can route to: self first, then fresh HTTP clients and
    reverse-connected WS clients, deduplicated by `server_id` and excluding suspended nodes."""
    self_ip = _local_node_ip()
    seen_server_ids: set[str] = set()
    ips: list[str] = [self_ip]

    pruned = agents_prune()
    hub = _get_reverse_hub()
    rev_nodes = hub.list_nodes() if hub is not None else []

    candidates: list[tuple[str, str]] = []
    for rec in rev_nodes:
        ip = str(rec.get("node_ip") or "").strip()
        sid = str(rec.get("server_id") or "").strip()
        if ip:
            candidates.append((ip, sid))
    for ip, rec in pruned.items():
        sid = str(rec.get("server_id") or "").strip() if isinstance(rec, dict) else ""
        candidates.append((ip, sid))

    for ip, sid in candidates:
        if not IP_RE.match(ip) or ip == self_ip:
            continue
        if is_node_suspended(ip):
            continue
        if sid:
            if sid in seen_server_ids:
                continue
            seen_server_ids.add(sid)
        if ip not in ips:
            ips.append(ip)
    return ips


_local_ip_cache: str = ""


def _local_node_ip() -> str:
    """This host's egress IP — the server's own node, which `sh()` routes locally.

    KORE_NODE_IP wins; else the UDP-connect trick (no packet is sent — connect() on a
    datagram socket just picks the egress interface); else loopback. Mirrors the agent's
    own detection so the node_ip the UI shows is the one writes validate against.
    Memoized: it is a property of the host, not of the moment, and `sh()` asks on every
    command."""
    global _local_ip_cache
    if _local_ip_cache:
        return _local_ip_cache
    if KORE_NODE_IP and IP_RE.match(KORE_NODE_IP):
        _local_ip_cache = KORE_NODE_IP
        return _local_ip_cache
    import socket  # noqa: PLC0415

    ip = "127.0.0.1"
    try:
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        try:
            s.connect(("10.255.255.255", 1))
            cand = s.getsockname()[0]
        finally:
            s.close()
        if IP_RE.match(cand):
            ip = cand
    except OSError:
        pass
    if ip == "127.0.0.1":
        try:
            cand = socket.gethostbyname(socket.gethostname())
            if IP_RE.match(cand):
                ip = cand
        except OSError:
            pass
    _local_ip_cache = ip
    return ip


# --------------------------------------------------------------- cluster node facts


def job_map(force: bool = False) -> dict[str, dict[str, Any]]:
    """node_ip -> node facts, one row per routable node (self + live clients).

    There is no scheduler to ask: a node is a bare host reachable either locally (self)
    or through its agent (a client). The columns kept for the UI's benefit (job_name /
    user / gpus / status) are therefore empty — index.html already tolerates blanks.
    `status` is "" on purpose: koreops.node_live treats an empty status as LIVE, so a node
    with a fresh agent is writable. `alive: True` satisfies node_live's first test;
    without it every node would read as dead.
    """
    import socket  # noqa: PLC0415

    out: dict[str, dict[str, Any]] = {}
    self_ip = _local_node_ip()
    reg = agents_load()
    hub = _get_reverse_hub()
    rev_map = {str(n.get("node_ip") or ""): n for n in (hub.list_nodes() if hub is not None else [])}
    for ip in agents_live():
        if not IP_RE.match(ip):
            continue
        is_self = ip == self_ip
        rec = rev_map.get(ip) or reg.get(ip) or {}
        host = (socket.gethostname() if is_self
                else str(rec.get("hostname") or ""))
        is_rev = (
            ip in rev_map
            or str(rec.get("transport") or "").strip().lower() == "reverse_ws"
            or str(rec.get("agent_url") or "").strip().lower().startswith("reverse://")
        )
        out[ip] = {"job_name": "", "job_id": "", "user": "", "gpus": 0, "nnode": 0,
                   "status": "", "alive": True, "cpus": 0,
                   "self": is_self, "hostname": host,
                   "transport": "local" if is_self else ("reverse_ws" if is_rev else "http"),
                   "server_id": str(rec.get("server_id") or ""),
                   "suspended": False,
                   "agent_started": rec.get("started_at") or rec.get("connected_at"),
                   "pid": rec.get("pid")}
    return out


def alive_ips() -> list[str]:
    """Nodes the engine may route to: self + every client with a fresh agent."""
    return agents_live()


# ---------------------------------------------------------------------- the verbs


def kore_cluster() -> dict[str, Any]:
    jm = job_map()
    nodes = [{"node_ip": ip, **facts} for ip, facts in sorted(jm.items())]
    return {"ok": True, "node_count": len(nodes), "nodes": nodes}


_entity_reg_lock = threading.Lock()
_entity_reg_instance = None
_entity_reg_path = ""


def _stamp_session_entity(row: dict[str, Any], node_ip: str, full_name: str, runtime: str) -> None:
    """Stamp canonical `entity_id` and `block_type` on cluster roster rows (REX-01)."""
    global _entity_reg_instance, _entity_reg_path
    bt_default = "chat" if runtime == "structured" else "terminal"
    bt = str(row.get("block_type") or bt_default).strip().lower() or bt_default
    try:
        pkg_parent = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        if pkg_parent not in sys.path:
            sys.path.insert(0, pkg_parent)
        from kore.protocols.entity_ids import (  # noqa: PLC0415
            DEFAULT_BLOCK_REGISTRY,
            EntityRegistry,
            default_local_entity_registry_path,
            normalize_node_ip,
        )
        spec = DEFAULT_BLOCK_REGISTRY.get(bt)
        row["block_type"] = spec.type_id if spec is not None else bt
        if not row.get("entity_id"):
            path = default_local_entity_registry_path()
            with _entity_reg_lock:
                if _entity_reg_instance is None or _entity_reg_path != path:
                    _entity_reg_instance = EntityRegistry(path)
                    _entity_reg_path = path
                reg_inst = _entity_reg_instance
            norm_ip = normalize_node_ip(node_ip)
            row["entity_id"] = reg_inst.ensure("session", f"{norm_ip}/{full_name}", block_type=row["block_type"])
    except Exception:  # noqa: BLE001
        row.setdefault("block_type", bt)


def _load_session_binder_mod():
    pkg_parent = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    if pkg_parent not in sys.path:
        sys.path.insert(0, pkg_parent)
    from kore.providers import session_binder as sb_mod  # noqa: PLC0415
    return sb_mod


def _load_provider_registry():
    pkg_parent = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    if pkg_parent not in sys.path:
        sys.path.insert(0, pkg_parent)
    from kore.providers.drivers import get_default_registry  # noqa: PLC0415
    return get_default_registry()


def kore_list(node_ip: str | None = None, with_summary: bool = True) -> dict[str, Any]:
    targets = [validate_ip(node_ip)] if node_ip else None
    reg = load_registry()
    if targets is None:
        reg_ips = {
            str(v.get("node_ip") or "")
            for v in reg.values()
            if isinstance(v, dict) and IP_RE.match(str(v.get("node_ip") or ""))
        }
        targets = sorted(set(alive_ips()) | reg_ips)

    jm = job_map()
    sessions: list[dict[str, Any]] = []
    unreachable: list[str] = []

    try:
        sb_mod = _load_session_binder_mod()
    except Exception:  # noqa: BLE001
        sb_mod = None
    try:
        prov_reg = _load_provider_registry()
    except Exception:  # noqa: BLE001
        prov_reg = None

    # One formatted list-sessions per node yields names AND the active-pane facts we surface on
    # the cards (window/pane counts, current command, live cwd, pane_id, pane_pid, pane title)
    # — same `-F` pattern as list_unmanaged. Tab-separated; pane_title is last so a stray tab in
    # it can't shift the earlier fields. The active-pane context is what tmux evaluates `#{...}` against here.
    _LIST_FMT = ("#{session_name}\t#{session_windows}\t#{window_panes}\t"
                 "#{pane_current_command}\t#{pane_current_path}\t"
                 "#{pane_id}\t#{pane_pid}\t#{pane_title}")
    for ip in targets:
        try:
            r = sh(ip, f"tmux list-sessions -F '{_LIST_FMT}' 2>/dev/null || true", 20)
        except Exception as exc:  # noqa: BLE001 - one bad node must not hide the rest
            unreachable.append(ip)
            log(f"list: {ip} unreachable: {exc!r}")
            continue
        is_local_ip = ip == _local_node_ip()
        raw_out = (r.get("stdout") or "").strip()
        raw_lines = [
            ln for ln in raw_out.splitlines()
            if ln.strip() and ln.split("\t", 1)[0].strip().startswith(TMUX_PREFIX)
        ] if raw_out and raw_out != "NONE" else []
        if raw_lines:
            facts = jm.get(ip, {})
            states = node_hook_states(ip)   # one round-trip; hook records for all this node's sessions
            parsed_tmux: list[dict[str, Any]] = []
            for line in raw_lines:
                parts = line.split("\t")
                name = parts[0].strip()
                if not name:
                    continue
                windows = int(parts[1]) if len(parts) > 1 and parts[1].isdigit() else 0
                panes = int(parts[2]) if len(parts) > 2 and parts[2].isdigit() else 0
                command = parts[3] if len(parts) > 3 else ""
                live_cwd = parts[4] if len(parts) > 4 else ""
                if len(parts) > 6 and parts[5].startswith("%") and parts[6].isdigit():
                    pane_id = parts[5].strip()
                    pane_pid = int(parts[6])
                    title = "\t".join(parts[7:]) if len(parts) > 7 else ""
                else:
                    pane_id = ""
                    pane_pid = 0
                    title = "\t".join(parts[5:]) if len(parts) > 5 else ""

                pane_cap = ""
                try:
                    pane_cap = capture(ip, name, 40)
                except Exception:  # noqa: BLE001
                    pass
                reg_rec = reg.get(name) or {}
                rec = None
                if pane_id:
                    clean_p = re.sub(r"[^A-Za-z0-9_-]", "", pane_id.lstrip("%"))
                    if clean_p and isinstance(states.get(f"{name}__p{clean_p}"), dict):
                        rec = states[f"{name}__p{clean_p}"]
                if rec is None:
                    base_rec = states.get(name)
                    if isinstance(base_rec, dict):
                        panes_map = base_rec.get("panes")
                        if pane_id and isinstance(panes_map, dict) and isinstance(panes_map.get(pane_id), dict):
                            rec = panes_map[pane_id]
                        else:
                            rec = base_rec
                parsed_tmux.append({
                    "name": name,
                    "windows": windows,
                    "panes": panes,
                    "command": command,
                    "live_cwd": live_cwd,
                    "pane_id": pane_id,
                    "pane_pid": pane_pid,
                    "title": title,
                    "pane_cap": pane_cap,
                    "reg_rec": reg_rec,
                    "rec": rec,
                })

            chat_binding = None
            try:
                chat_binding = _load_chat_binding()
            except Exception:  # noqa: BLE001
                chat_binding = None

            # Run ONE unified full-universe SessionBinder pass (tmux + native-pty + structured
            # external_claimed) on the target node (local OR remote!) via `list_bound_terminals`.
            bound_by_name: dict[str, dict[str, Any]] = {}
            screens_batch: dict[str, str] = {}
            for item in parsed_tmux:
                if item["pane_cap"]:
                    screens_batch[item["name"]] = item["pane_cap"]
                    screens_batch[f"tmux:{item['name']}"] = item["pane_cap"]
            try:
                bound_res = node_runtime_call(
                    ip,
                    "list_bound_terminals",
                    {
                        "include_tmux": True,
                        "include_pty": True,
                        "prefix": TMUX_PREFIX,
                        **({"screen_texts": screens_batch} if screens_batch else {}),
                    },
                    timeout=8,
                )
                if isinstance(bound_res, dict) and bound_res.get("ok") and isinstance(bound_res.get("tmux"), dict):
                    bound_by_name = bound_res["tmux"]
            except Exception:  # noqa: BLE001 - older client agents without list_bound_terminals
                bound_by_name = {}

            for item in parsed_tmux:
                name = item["name"]
                windows = item["windows"]
                panes = item["panes"]
                command = item["command"]
                live_cwd = item["live_cwd"]
                pane_id = item["pane_id"]
                pane_pid = item["pane_pid"]
                title = item["title"]
                pane = item["pane_cap"]
                reg_rec = item["reg_rec"]
                rec = item["rec"]

                b = bound_by_name.get(name)
                if isinstance(b, dict):
                    detected_provider = str(b.get("detected_provider") or "shell")
                    has_transcript = bool(b.get("has_transcript"))
                    resolved_sid = str(b.get("bound_session_id") or "")
                    resolved_tpath = str(b.get("bound_transcript_path") or "")
                    resolved_pane_id = str(b.get("pane_id") or pane_id)
                    binding_confidence = str(b.get("binding_confidence") or "none")
                    binding_source = str(b.get("binding_source") or "unbound")
                    binding_verified = bool(b.get("binding_verified", False))
                    fg_process = str(b.get("fg_process") or os.path.basename(command.strip()).lstrip("-").lower() or detected_provider)
                    fg_pid = b.get("fg_pid")
                    first_prompt = str(b.get("first_prompt") or "")
                    generated_title = str(b.get("generated_title") or "")
                    title_source = str(b.get("title_source") or "cwd")
                    eff_live_cwd = str(b.get("live_cwd") or live_cwd)
                else:
                    # Graceful fallback when remote client predates `list_bound_terminals`.
                    hook_tpath = str(rec.get("transcript_path") or "") if isinstance(rec, dict) else ""
                    hook_tpath_low = hook_tpath.replace("\\", "/").lower()
                    hook_state = str(rec.get("state") or "").lower() if isinstance(rec, dict) else ""
                    hook_pane = str(rec.get("pane_id") or "").strip() if isinstance(rec, dict) else ""
                    hook_ok = (
                        isinstance(rec, dict)
                        and hook_state != "ended"
                        and (not pane_id or not hook_pane or hook_pane == pane_id)
                    )
                    hook_prov = (
                        chat_binding._infer_hook_provider(rec)
                        if (chat_binding is not None and isinstance(rec, dict))
                        else (
                            "agy" if "antigravity-cli/brain/" in hook_tpath_low
                            else str(rec.get("agent") or "") if isinstance(rec, dict)
                            else ""
                        )
                    )
                    cmd_base = os.path.basename(command.strip()).lstrip("-").lower()
                    fg_process = cmd_base or "shell"
                    fg_pid = pane_pid or None
                    eff_live_cwd = live_cwd
                    resolved_pane_id = pane_id
                    if re.match(r"^(bash|zsh|sh|fish|dash)$", cmd_base):
                        detected_provider = "shell"
                        has_transcript = False
                        resolved_sid = ""
                        resolved_tpath = ""
                        binding_confidence = "none"
                        binding_source = "proc_shell"
                        binding_verified = True
                    else:
                        cmd_det = (
                            prov_reg.detect_from_command(command)
                            if prov_reg is not None
                            else "shell"
                        )
                        if cmd_det != "shell":
                            detected_provider = cmd_det
                        elif hook_ok and hook_prov:
                            detected_provider = hook_prov
                        else:
                            detected_provider = (
                                str(reg_rec.get("provider") or "")
                                or (prov_reg.detect_from_command(title) if prov_reg is not None else "shell")
                                or "shell"
                            )
                        if hook_ok and (not hook_prov or hook_prov == detected_provider) and hook_tpath:
                            has_transcript = True
                            resolved_tpath = hook_tpath
                            if detected_provider == "agy" and chat_binding is not None:
                                resolved_sid = chat_binding.extract_agy_conversation_id(hook_tpath)
                            else:
                                resolved_sid = str(rec.get("provider_session_id") or "")
                            binding_confidence = "hook"
                            binding_source = "hook_pane"
                            binding_verified = True
                        else:
                            has_transcript = False
                            resolved_sid = ""
                            resolved_tpath = ""
                            binding_confidence = "none"
                            binding_source = "proc_shell" if detected_provider == "shell" else "unbound"
                            binding_verified = detected_provider == "shell"
                    if not resolved_pane_id and hook_ok and hook_pane:
                        resolved_pane_id = hook_pane
                    first_prompt = ""
                    if sb_mod is not None:
                        generated_title, title_source = sb_mod.resolve_display_title(
                            cwd=eff_live_cwd or str(reg_rec.get("cwd") or ""),
                            session_name=name,
                        )
                    else:
                        generated_title = os.path.basename((eff_live_cwd or "").rstrip("/")) or name
                        title_source = "cwd"

                entry = {
                    "name": name,
                    "node_ip": ip,
                    "job_name": facts.get("job_name", ""),
                    "gpus": facts.get("gpus", 0),
                    "role": reg_rec.get("role", ""),
                    "cwd": reg_rec.get("cwd", ""),
                    "state": "idle" if detected_provider == "shell" else session_state(ip, name, pane, states),
                    # live tmux facts for the overview cards (active pane of the active window)
                    "windows": windows,
                    "panes": panes,
                    "command": command,
                    "live_cwd": eff_live_cwd,
                    "title": title,
                    "provider": detected_provider,
                    "detected_provider": detected_provider,
                    "fg_process": fg_process,
                    "fg_pid": fg_pid,
                    "bound_session_id": resolved_sid,
                    "bound_transcript_path": resolved_tpath,
                    "binding_confidence": binding_confidence,
                    "binding_source": binding_source,
                    "binding_verified": binding_verified,
                    "first_prompt": first_prompt,
                    "generated_title": generated_title,
                    "title_source": title_source,
                    "runtime": "tmux",
                    "default_view": str(reg_rec.get("default_view") or "terminal"),
                    "has_transcript": has_transcript,
                    "chat_capable": has_transcript or detected_provider in ("claude", "agy", "codex", "acp"),
                }
                # Surface the hook record's idle-stretch identity so the board can show a one-shot
                # "刚干完，去看看" indicator that clears once the user opens the session. `since`
                # marks when this idle/busy stretch began (stable across idle-prompt nudges).
                if isinstance(rec, dict) and detected_provider != "shell":
                    if rec.get("since") is not None:
                        entry["state_since"] = rec["since"]
                    if rec.get("detail"):
                        entry["state_detail"] = rec["detail"]
                if resolved_sid:
                    entry["provider_session_id"] = resolved_sid
                if resolved_pane_id:
                    entry["pane_id"] = resolved_pane_id
                if with_summary:
                    entry["summary"] = summarize(ip, name)
                _stamp_session_entity(entry, ip, name, "tmux")
                sessions.append(entry)

        # Merge node-local Structured (ACP / Claude stream-json) and Native PTY sessions
        try:
            extra = node_runtime_call(ip, "list_extra_sessions", {}, timeout=10)
        except Exception:  # noqa: BLE001 - older client agents without /runtime
            extra = {}
        if isinstance(extra, dict) and extra.get("ok"):
            facts = jm.get(ip, {})
            seen_names = {s["name"] for s in sessions if s["node_ip"] == ip}
            structured_names_on_node: set[str] = set()
            for sr in extra.get("structured") or []:
                sname = str(sr.get("name") or "").strip()
                if not sname or str(sr.get("state") or "").strip().lower() == "ended":
                    continue
                full = sname if sname.startswith(TMUX_PREFIX) else TMUX_PREFIX + sname
                if full in seen_names:
                    continue
                seen_names.add(full)
                structured_names_on_node.add(full)
                reg_rec = reg.get(full) or {}
                s_prov = str(sr.get("detected_provider") or sr.get("provider") or "agy")
                s_sid = str(sr.get("bound_session_id") or sr.get("provider_session_id") or "")
                s_cwd = str(sr.get("live_cwd") or sr.get("cwd") or reg_rec.get("cwd") or "")
                s_fp = str(sr.get("first_prompt") or "")
                s_gen_title = str(sr.get("generated_title") or "")
                s_title_src = str(sr.get("title_source") or "cwd")
                if not s_gen_title and sb_mod is not None:
                    s_gen_title, s_title_src = sb_mod.resolve_display_title(
                        native_title=str(sr.get("title") or ""),
                        first_prompt=s_fp,
                        cwd=s_cwd,
                        session_name=full,
                    )
                s_row: dict[str, Any] = {
                    "name": full,
                    "node_ip": ip,
                    "job_name": facts.get("job_name", ""),
                    "gpus": facts.get("gpus", 0),
                    "role": str(sr.get("role") or reg_rec.get("role") or ""),
                    "cwd": str(sr.get("cwd") or reg_rec.get("cwd") or ""),
                    "state": str(sr.get("state") or "idle"),
                    "windows": 1,
                    "panes": 1,
                    "command": f"{s_prov} (structured)",
                    "live_cwd": s_cwd,
                    "title": str(sr.get("title") or s_gen_title or f"{s_prov} chat"),
                    "provider": s_prov,
                    "detected_provider": s_prov,
                    "fg_process": str(sr.get("fg_process") or s_prov),
                    "fg_pid": sr.get("fg_pid"),
                    "runtime": "structured",
                    "default_view": "chat",
                    "provider_session_id": s_sid,
                    "bound_session_id": s_sid,
                    "bound_transcript_path": str(sr.get("bound_transcript_path") or ""),
                    "binding_confidence": str(sr.get("binding_confidence") or "hook"),
                    "binding_source": str(sr.get("binding_source") or "structured"),
                    "binding_verified": bool(sr.get("binding_verified", True)),
                    "first_prompt": s_fp,
                    "generated_title": s_gen_title,
                    "title_source": s_title_src,
                    "has_transcript": True,
                    "chat_capable": True,
                }
                if sr.get("entity_id"):
                    s_row["entity_id"] = str(sr["entity_id"])
                if sr.get("block_type"):
                    s_row["block_type"] = str(sr["block_type"])
                _stamp_session_entity(s_row, ip, full, "structured")
                sessions.append(s_row)
            pty_names_on_node: set[str] = set()
            for pr in extra.get("native_pty") or []:
                pname = str(pr.get("name") or "").strip()
                if not pname:
                    continue
                full = pname if pname.startswith(TMUX_PREFIX) else TMUX_PREFIX + pname
                if full in seen_names:
                    continue
                pty_names_on_node.add(full)
                seen_names.add(full)
                reg_rec = reg.get(full) or {}
                detected_prov = str(
                    pr.get("detected_provider") or pr.get("provider") or reg_rec.get("provider") or "shell"
                )
                fg_proc = str(pr.get("fg_process") or detected_prov)
                fg_pid = pr.get("fg_pid")
                pstatus = str(pr.get("status") or "running")
                is_ephemeral = bool(pr.get("ephemeral", False))
                resolved_cwd = str(
                    pr.get("live_cwd") or pr.get("resolved_cwd") or pr.get("cwd") or reg_rec.get("cwd") or ""
                )
                bound_sid = str(pr.get("bound_session_id") or pr.get("provider_session_id") or "")
                bound_tp = str(pr.get("bound_transcript_path") or "")
                binding_conf = str(pr.get("binding_confidence") or "none")
                binding_src = str(
                    pr.get("binding_source")
                    or ("proc_shell" if detected_prov == "shell" else "unbound")
                )
                binding_ver = bool(
                    pr.get("binding_verified")
                    if "binding_verified" in pr
                    else (detected_prov == "shell")
                )
                has_tp = bool(pr.get("has_transcript", bool(bound_tp)))
                chat_cap = bool(
                    pr.get("chat_capable")
                    or has_tp
                    or detected_prov in ("claude", "agy", "codex", "acp")
                )
                first_prompt = str(pr.get("first_prompt") or "")
                gen_title = str(pr.get("generated_title") or "")
                title_src = str(pr.get("title_source") or "cwd")
                if not gen_title and sb_mod is not None:
                    gen_title, title_src = sb_mod.resolve_display_title(
                        first_prompt=first_prompt,
                        cwd=resolved_cwd,
                        session_name=full,
                    )
                pty_state = (
                    "dormant"
                    if (pstatus == "dormant" or bool(pr.get("dormant")))
                    else ("dead" if pstatus != "running" else str(pr.get("state") or ("idle" if detected_prov == "shell" else "idle")))
                )
                pty_title = str(pr.get("title") or gen_title or f"{detected_prov} pty")
                summary_text = ""
                if with_summary and not is_ephemeral and pstatus == "running":
                    try:
                        rd = node_runtime_call(ip, "pty_read", {"session": full, "lines": 20, "ansi": False}, timeout=3)
                        if isinstance(rd, dict) and rd.get("ok"):
                            tail_lines = [ln.strip() for ln in str(rd.get("text") or "").splitlines() if ln.strip()]
                            summary_text = "\n".join(tail_lines[-4:])[:360]
                    except Exception:  # noqa: BLE001
                        pass
                row_obj: dict[str, Any] = {
                    "name": full,
                    "node_ip": ip,
                    "job_name": facts.get("job_name", ""),
                    "gpus": facts.get("gpus", 0),
                    "role": str(pr.get("role") or reg_rec.get("role") or ""),
                    "cwd": str(pr.get("cwd") or reg_rec.get("cwd") or ""),
                    "state": pty_state,
                    "windows": 1,
                    "panes": 1,
                    "command": fg_proc or f"{detected_prov} (pty)",
                    "live_cwd": resolved_cwd,
                    "title": pty_title,
                    "provider": detected_prov,
                    "detected_provider": detected_prov,
                    "fg_process": fg_proc,
                    "fg_pid": fg_pid,
                    "bound_session_id": bound_sid,
                    "bound_transcript_path": bound_tp,
                    "binding_confidence": binding_conf,
                    "binding_source": binding_src,
                    "binding_verified": binding_ver,
                    "first_prompt": first_prompt,
                    "generated_title": gen_title,
                    "title_source": title_src,
                    "runtime": "native-pty",
                    "default_view": str(pr.get("default_view") or reg_rec.get("default_view") or "terminal"),
                    "has_transcript": has_tp,
                    "chat_capable": chat_cap,
                    "ephemeral": is_ephemeral,
                }
                if pty_state == "dormant":
                    row_obj["dormant"] = True
                    row_obj["status"] = "dormant"
                    row_obj["alive"] = False
                    if pr.get("bound_transcript_path"):
                        row_obj["bound_transcript_path"] = str(pr.get("bound_transcript_path"))
                    if pr.get("resume_binary"):
                        row_obj["resume_binary"] = str(pr.get("resume_binary"))
                if bound_sid:
                    row_obj["provider_session_id"] = bound_sid
                if pr.get("state_since") is not None:
                    row_obj["state_since"] = pr["state_since"]
                if pr.get("state_detail"):
                    row_obj["state_detail"] = pr["state_detail"]
                if pr.get("entity_id"):
                    row_obj["entity_id"] = str(pr["entity_id"])
                if pr.get("block_type"):
                    row_obj["block_type"] = str(pr["block_type"])
                _stamp_session_entity(row_obj, ip, full, "native-pty")
                if summary_text:
                    row_obj["summary"] = summary_text
                sessions.append(row_obj)
            try:
                _load_router().cache.seed_node(ip, pty_names_on_node, structured_names_on_node)
            except Exception:  # noqa: BLE001
                pass

    result: dict[str, Any] = {"ok": True, "session_count": len(sessions), "sessions": sessions}
    if unreachable:
        result["unreachable_nodes"] = unreachable
    return result


def list_windows(node_ip: str, name: str) -> dict[str, Any]:
    """The tmux windows of one session (for the dashboard's window switcher). Read-only."""
    ip = validate_ip(node_ip)
    full = norm_name(name)
    fmt = "#{window_index}\t#{window_name}\t#{window_active}\t#{window_panes}"
    r = sh(ip, f"tmux list-windows -t ={full} -F '{fmt}' 2>/dev/null", 20)
    out = (r.get("stdout") or "").strip()
    wins: list[dict[str, Any]] = []
    if int(r.get("rc") or 0) == 0 and out and out != "NONE":
        for line in out.splitlines():
            p = line.split("\t")
            if len(p) < 4 or not p[0].isdigit():
                continue
            wins.append({"index": int(p[0]), "name": p[1], "active": p[2] == "1",
                         "panes": int(p[3]) if p[3].isdigit() else 1})
    return {"ok": True, "node_ip": ip, "name": full, "windows": wins}


def list_panes(node_ip: str, name: str, window: int) -> dict[str, Any]:
    """The panes of one tmux window, with geometry, for the pane switcher AND the composite
    split view. Read-only. `window` is an int. Geometry is in cells, relative to the window;
    `win_cols`/`win_rows` let the dashboard lay the panes out proportionally."""
    ip = validate_ip(node_ip)
    full = norm_name(name)
    w = int(window)
    # command/title last-but-geometry: put the free-text title LAST so a stray tab can't shift
    # the numeric geometry fields.
    fmt = ("#{pane_index}\t#{pane_active}\t#{pane_left}\t#{pane_top}\t#{pane_width}\t"
           "#{pane_height}\t#{window_width}\t#{window_height}\t#{pane_current_command}\t#{pane_title}")
    r = sh(ip, f"tmux list-panes -t ={full}:{w:d} -F '{fmt}' 2>/dev/null", 20)
    out = (r.get("stdout") or "").strip()
    panes: list[dict[str, Any]] = []
    win_cols = win_rows = 0
    def _int(s: str) -> int:
        return int(s) if s.lstrip("-").isdigit() else 0
    if int(r.get("rc") or 0) == 0 and out and out != "NONE":
        for line in out.splitlines():
            p = line.split("\t")
            if len(p) < 8 or not p[0].isdigit():
                continue
            win_cols, win_rows = _int(p[6]), _int(p[7])
            panes.append({"index": int(p[0]), "active": p[1] == "1",
                          "left": _int(p[2]), "top": _int(p[3]), "width": _int(p[4]), "height": _int(p[5]),
                          "command": p[8] if len(p) > 8 else "",
                          "title": "\t".join(p[9:]) if len(p) > 9 else ""})
    return {"ok": True, "node_ip": ip, "name": full, "window": w,
            "win_cols": win_cols, "win_rows": win_rows, "panes": panes}


_WIN_NAME_RE = re.compile(r"^[A-Za-z0-9_.\- ]{1,40}\Z")


def tmux_manage(node_ip: str, name: str, action: str, window: int | None = None,
                pane: int | None = None, title: str = "", direction: str = "h",
                cols: int | None = None, rows: int | None = None) -> dict[str, Any]:
    """Run ONE allowlisted tmux window/pane management command. Targets are built from the
    NAME-checked session plus integer window/pane (via %d), and a window name is char-checked
    and shell-quoted — nothing caller-supplied reaches the shell unquoted or unchecked."""
    ip = validate_ip(node_ip)
    full = norm_name(name)
    wt = f"={full}:{int(window)}" if window is not None else f"={full}:"
    pt = f"={full}:{int(window)}.{int(pane)}" if (window is not None and pane is not None) else wt
    if action == "new-window":
        cmd = f"tmux new-window -t ={full}"
        if title:
            if not isinstance(title, str) or "\n" in title or "\r" in title or not _WIN_NAME_RE.match(title):
                return {"ok": False, "error": f"bad window name {title!r}"}
            cmd += f" -n {shlex.quote(title)}"
    elif action == "kill-window":
        cmd = f"tmux kill-window -t {wt}"
    elif action == "rename-window":
        if not isinstance(title, str) or "\n" in title or "\r" in title or not _WIN_NAME_RE.match(title):
            return {"ok": False, "error": f"bad window name {title!r}"}
        cmd = f"tmux rename-window -t {wt} -- {shlex.quote(title)}"
    elif action == "split-window":
        flag = "-v" if direction == "v" else "-h"
        cmd = f"tmux split-window {flag} -t {pt}"
    elif action == "kill-pane":
        cmd = f"tmux kill-pane -t {pt}"
    elif action == "resize-pane":
        parts = []
        if cols is not None:
            parts.append(f"-x {int(cols):d}")
        if rows is not None:
            parts.append(f"-y {int(rows):d}")
        if not parts:
            return {"ok": False, "error": "resize-pane needs cols and/or rows"}
        cmd = f"tmux resize-pane -t {pt} {' '.join(parts)}"
    else:
        return {"ok": False, "error": f"bad action {action!r}"}
    r = sh(ip, cmd + " 2>&1", 20)
    rc = int(r.get("rc") or 0)
    return {"ok": rc == 0, "action": action,
            "error": "" if rc == 0 else (r.get("stdout") or "").strip()[:200]}


def _resolve_node_label_for_spawn(node_ip: str) -> str:
    """Resolve a friendly node label for *node_ip* (labels.json > agent hostname > local hostname)."""
    import socket  # noqa: PLC0415

    # Check KORE_LABELS_FILE or host-local / ~/.kore labels if present without blocking
    labels_path = os.environ.get("KORE_LABELS_FILE", "").strip()
    if labels_path:
        try:
            with open(os.path.expanduser(labels_path), "r", encoding="utf-8") as fh:
                data = json.load(fh)
            if isinstance(data, dict):
                val = str(data.get(node_ip) or "").strip()
                if val:
                    return val
        except (OSError, ValueError):
            pass
    try:
        rec = agents_load().get(node_ip)
        if isinstance(rec, dict):
            lbl = str(rec.get("label") or rec.get("hostname") or "").strip()
            if lbl:
                return lbl.split(".")[0]
    except Exception:  # noqa: BLE001
        pass
    if node_ip == _local_node_ip():
        env_lbl = os.environ.get("KORE_NODE_LABEL", "").strip()
        if env_lbl:
            return env_lbl
        return (socket.gethostname() or "host").split(".")[0]
    return node_ip


def _read_local_server_runfile() -> dict[str, str]:
    """Read local kore server runfile (`server-<host>.run`) from runtime_dir / state_home."""
    import socket  # noqa: PLC0415

    host_short = (socket.gethostname() or "host").split(".")[0]
    env_rt = os.environ.get("KORE_RUNTIME_DIR", "").strip()
    env_sh = os.environ.get("KORE_STATE_HOME", "").strip()
    candidates: list[str] = []
    if env_rt:
        candidates.append(
            os.path.join(os.path.abspath(os.path.expanduser(env_rt)), f"server-{host_short}.run")
        )
    else:
        candidates.append(
            os.path.join(tempfile.gettempdir(), f"kore-{os.getuid()}", f"server-{host_short}.run")
        )
    if env_sh:
        candidates.append(
            os.path.join(os.path.abspath(os.path.expanduser(env_sh)), f"server-{host_short}.run")
        )
    elif not env_rt:
        candidates.append(
            os.path.join(os.path.expanduser("~/.kore"), f"server-{host_short}.run")
        )
    for path in candidates:
        try:
            cfg: dict[str, str] = {}
            with open(path, encoding="utf-8") as fh:
                for line in fh:
                    line = line.strip()
                    if "=" in line:
                        k, v = line.split("=", 1)
                        cfg[k.strip()] = v.strip()
            if cfg:
                return cfg
        except OSError:
            continue
    return {}


def _build_propagated_cluster_env(node_ip: str, clean_env: dict[str, str]) -> dict[str, str]:
    """Propagate KORE_SERVER_URL, KORE_WB_TOKEN, KORE_NODE, KORE_NODE_LABEL for local & remote spawns."""
    out = dict(clean_env)
    local_ip = _local_node_ip()
    is_local = node_ip == local_ip
    server_url = (
        str(out.get("KORE_SERVER_URL") or "").strip()
        or str(out.get("KORE_SERVER") or "").strip()
        or os.environ.get("KORE_SERVER_URL", "").strip()
        or os.environ.get("KORE_SERVER", "").strip()
        or os.environ.get("KORE_BRIDGE_URL", "").strip()
    )
    run_cfg: dict[str, str] | None = None
    env_rt = os.environ.get("KORE_RUNTIME_DIR", "").strip()
    if not server_url and is_local:
        server_url = os.environ.get("KORE_REVERSE_PROXY_URL", "").strip()
        if not server_url and env_rt:
            rp_file = os.path.join(os.path.abspath(os.path.expanduser(env_rt)), "reverse_proxy.url")
            try:
                with open(rp_file, encoding="utf-8") as fh:
                    val = fh.read().strip().rstrip("/")
                if val.lower().startswith(("http://127.0.0.1:", "http://[::1]:", "http://localhost:")):
                    server_url = val
            except OSError:
                pass
    if not server_url:
        run_cfg = _read_local_server_runfile()
        rf_port = (run_cfg.get("port") or "").strip()
        rf_host = (run_cfg.get("host") or "").strip()
        if rf_port:
            if rf_host in ("", "0.0.0.0", "::", "*"):
                eff_host = "127.0.0.1" if is_local else local_ip
            elif not is_local and rf_host in ("127.0.0.1", "localhost", "::1"):
                eff_host = local_ip
            else:
                eff_host = rf_host
            server_url = f"http://{eff_host}:{rf_port}"
    if not server_url:
        server_url = os.environ.get("KORE_REVERSE_PROXY_URL", "").strip()
        if not server_url and not env_rt:
            server_url = _resolve_reverse_proxy_url()
    if server_url:
        server_url = server_url.rstrip("/")
        out.setdefault("KORE_SERVER_URL", server_url)
        out.setdefault("KORE_SERVER", server_url)
    wb_token = (
        str(out.get("KORE_WB_TOKEN") or "").strip()
        or os.environ.get("KORE_WB_TOKEN", "").strip()
        or os.environ.get("WB_TOKEN", "").strip()
    )
    if not wb_token:
        tok_candidates: list[str] = []
        env_tf = os.environ.get("WB_TOKEN_FILE", "").strip()
        if env_tf:
            tok_candidates.append(os.path.expanduser(env_tf))
        if run_cfg is None:
            run_cfg = _read_local_server_runfile()
        rf_tf = (run_cfg.get("token_file") or "").strip()
        if rf_tf:
            tok_candidates.append(os.path.expanduser(rf_tf))
        for tf in tok_candidates:
            try:
                with open(tf, encoding="utf-8") as fh:
                    tok = fh.read().strip()
                if tok and "\n" not in tok and "\r" not in tok and "\x00" not in tok:
                    wb_token = tok
                    break
            except OSError:
                continue
    if wb_token:
        out.setdefault("KORE_WB_TOKEN", wb_token)
    out.setdefault("KORE_NODE", node_ip)
    out.setdefault("KORE_NODE_IP", node_ip)
    node_label = str(out.get("KORE_NODE_LABEL") or "").strip() or _resolve_node_label_for_spawn(node_ip)
    if node_label:
        out.setdefault("KORE_NODE_LABEL", node_label)
    return out


def _ensure_tmux_entity_ids(node_ip: str, full_name: str, block_type: str = "terminal") -> tuple[str, str]:
    """Mint or retrieve persistent session & block EntityRegistry IDs for a tmux spawn."""
    global _entity_reg_instance, _entity_reg_path
    try:
        pkg_parent = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        if pkg_parent not in sys.path:
            sys.path.insert(0, pkg_parent)
        from kore.protocols.entity_ids import (  # noqa: PLC0415
            EntityRegistry,
            default_local_entity_registry_path,
            normalize_node_ip,
        )

        path = default_local_entity_registry_path()
        with _entity_reg_lock:
            if _entity_reg_instance is None or _entity_reg_path != path:
                _entity_reg_instance = EntityRegistry(path)
                _entity_reg_path = path
            reg_inst = _entity_reg_instance
        norm_ip = normalize_node_ip(node_ip)
        sid = reg_inst.ensure("session", f"{norm_ip}/{full_name}", label=full_name, block_type=block_type)
        bid = reg_inst.ensure("block", f"{norm_ip}/{full_name}/0", label=full_name, block_type=block_type)
        return sid, bid
    except Exception:  # noqa: BLE001
        return "", ""


def _driver_start_command(
    *,
    provider: str,
    target: str,
    env_prefix: str,
    binary: str,
    resume_id: str,
    extra_args: list[str],
    model: str,
    permission_mode: str,
    command: str | list[str] | None,
    effort: str = "",
    runtime_mode: str = "",
    interaction_mode: str = "",
    service_tier: str = "",
    sandbox: str = "",
    profile_id: str = "",
) -> str:
    """Build the tmux launch inner command via the unified ProviderDriver when available.

    Falls back to ``""`` (caller keeps its legacy per-provider builder) when Slice-1
    ``build_resume_argv`` is not present or raises.
    """
    if provider not in ("claude", "agy", "codex", "acp"):
        return ""
    try:
        pkg_parent = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        if pkg_parent not in sys.path:
            sys.path.insert(0, pkg_parent)
        from kore.providers.drivers import get_default_registry  # noqa: PLC0415
        driver = get_default_registry().get(provider)
        fn = getattr(driver, "build_resume_argv", None)
        if not callable(fn):
            return ""
        eff_perm = runtime_mode or permission_mode
        all_kwargs: dict[str, Any] = {
            "session_id": resume_id,
            "binary": binary,
            "extra_args": list(extra_args or []),
            "model": model,
            "permission_mode": eff_perm,
            "effort": effort,
            "runtime_mode": runtime_mode,
            "interaction_mode": interaction_mode,
            "service_tier": service_tier,
            "sandbox": sandbox,
            "profile_id": profile_id,
        }
        try:
            sig = inspect.signature(fn)
            has_varkw = any(
                p.kind == inspect.Parameter.VAR_KEYWORD for p in sig.parameters.values()
            )
            call_kwargs = (
                all_kwargs
                if has_varkw
                else {k: v for k, v in all_kwargs.items() if k in sig.parameters}
            )
            argv = fn(**call_kwargs)
        except TypeError:
            argv = fn(session_id=resume_id)
        argv = [str(a) for a in (argv or []) if str(a)]
        if not argv:
            return ""
        return f"cd {quote_path(target)} && {env_prefix}" + " ".join(shlex.quote(a) for a in argv)
    except ValueError:
        # Unsafe/invalid resume session IDs or launch arguments MUST abort the launch rather
        # than silently falling back to the legacy per-provider command builder.
        raise
    except Exception:  # noqa: BLE001
        return ""


def kore_start(
    node_ip: str,
    name: str,
    cwd: str = "~",
    role: str = "",
    claude_path: str = "",
    *,
    provider: str = "claude",
    runtime: str = "tmux",
    view: str = "terminal",
    resume_id: str = "",
    ephemeral: bool = False,
    binary: str = "",
    extra_args: list[str] | None = None,
    env: dict[str, str] | None = None,
    model: str = "",
    effort: str = "",
    permission_mode: str = "",
    runtime_mode: str = "",
    interaction_mode: str = "",
    service_tier: str = "",
    sandbox: str = "",
    profile_id: str = "",
    command: str | list[str] | None = None,
) -> dict[str, Any]:
    validate_ip(node_ip)
    name = norm_name(name)
    provider = (provider or "claude").strip().lower()
    runtime = (runtime or "tmux").strip().lower()
    view = (view or ("chat" if runtime == "structured" else "terminal")).strip().lower()
    raw_cwd = (cwd or "~").strip() or "~"
    target = raw_cwd if raw_cwd == "~" or raw_cwd.startswith(("/", "~/")) else f"~/{raw_cwd}"
    clean_binary = str(binary or "").strip()
    clean_args = [str(a) for a in (extra_args or []) if str(a)]
    clean_env = validate_env_map(env)
    propagated_env = validate_env_map(_build_propagated_cluster_env(node_ip, clean_env))
    clean_model = str(model or "").strip()
    clean_effort = str(effort or "").strip()
    clean_perm = str(permission_mode or "").strip()
    clean_rt_mode = str(runtime_mode or "").strip()
    clean_inter_mode = str(interaction_mode or "").strip()
    clean_tier = str(service_tier or "").strip()
    clean_sandbox = str(sandbox or "").strip()
    clean_profile = str(profile_id or "").strip()
    if resume_id:
        pkg_parent = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        if pkg_parent not in sys.path:
            sys.path.insert(0, pkg_parent)
        from kore.providers.base import validate_resume_session_id  # noqa: PLC0415

        resume_id = validate_resume_session_id(resume_id)

    with session_lock(node_ip, name):
        if runtime == "structured":
            if provider == "shell":
                raise ValueError("structured runtime is not supported for shell; use native-pty or tmux")
            if provider not in ("agy", "claude", "codex", "acp"):
                raise ValueError(
                    f"structured runtime is not supported for provider {provider!r}; use native-pty or tmux"
                )
            struct_prov = provider
            try:
                res = node_runtime_call(node_ip, "chat_create", {
                    "name": name,
                    "provider": struct_prov,
                    "cwd": target,
                    "role": role,
                    "resume_id": resume_id,
                    "binary": clean_binary,
                    "extra_args": clean_args,
                    "env": propagated_env,
                    "model": clean_model,
                    "effort": clean_effort,
                    "permission_mode": clean_perm,
                    "runtime_mode": clean_rt_mode,
                    "interaction_mode": clean_inter_mode,
                    "service_tier": clean_tier,
                    "sandbox": clean_sandbox,
                    "profile_id": clean_profile,
                }, timeout=60)
            except Exception as exc:  # noqa: BLE001
                if _is_http_404(exc):
                    return {"ok": False, "error": _OLD_AGENT_RUNTIME_ERROR, "name": name}
                raise
            if not res.get("ok"):
                return {"ok": False, "error": str(res.get("error") or "structured session create failed"), "name": name}
            register(name, node_ip, cwd, role, provider=struct_prov, runtime="structured", view="chat")
            try:
                _load_router().remember(node_ip, name, "structured")
            except Exception:  # noqa: BLE001
                pass
            struct_out: dict[str, Any] = {
                "ok": True,
                "name": name,
                "node_ip": node_ip,
                "cwd": cwd,
                "role": role,
                "provider": struct_prov,
                "runtime": "structured",
                "default_view": "chat",
                "state": "created",
                "session": res.get("session"),
            }
            if clean_profile:
                struct_out["profile_id"] = clean_profile
            return struct_out

        if runtime == "native-pty":
            pty_params: dict[str, Any] = {
                "name": name,
                "provider": provider,
                "cwd": target,
                "role": role,
                "view": view,
                "resume_id": resume_id,
                "ephemeral": bool(ephemeral),
                "binary": clean_binary,
                "extra_args": clean_args,
                "env": propagated_env,
                "model": clean_model,
                "effort": clean_effort,
                "permission_mode": clean_perm,
                "runtime_mode": clean_rt_mode,
                "interaction_mode": clean_inter_mode,
                "service_tier": clean_tier,
                "sandbox": clean_sandbox,
                "profile_id": clean_profile,
                "node_ip": node_ip,
                "node_label": propagated_env.get("KORE_NODE_LABEL", ""),
                "server_url": propagated_env.get("KORE_SERVER_URL", ""),
                "wb_token": propagated_env.get("KORE_WB_TOKEN", ""),
            }
            if command:
                pty_params["command"] = command
            try:
                res = node_runtime_call(node_ip, "pty_create", pty_params, timeout=30)
            except Exception as exc:  # noqa: BLE001
                if _is_http_404(exc):
                    if provider == "shell":
                        # Graceful fallback for legacy remote kore-agent nodes without /runtime
                        runtime = "tmux"
                        res = None
                    else:
                        return {"ok": False, "error": _OLD_AGENT_RUNTIME_ERROR, "name": name}
                else:
                    raise
            if runtime == "native-pty":
                if not res or not res.get("ok"):
                    return {"ok": False, "error": str((res or {}).get("error") or "native-pty create failed"), "name": name}
                if not ephemeral:
                    register(name, node_ip, cwd, role, provider=provider, runtime="native-pty", view=view)
                try:
                    _load_router().remember(node_ip, name, "native-pty")
                except Exception:  # noqa: BLE001
                    pass
                pty_out: dict[str, Any] = {
                    "ok": True,
                    "name": name,
                    "node_ip": node_ip,
                    "cwd": cwd,
                    "role": role,
                    "provider": provider,
                    "runtime": "native-pty",
                    "default_view": view,
                    "ephemeral": bool(ephemeral),
                    "state": "created",
                    "session": res.get("session"),
                }
                if clean_profile:
                    pty_out["profile_id"] = clean_profile
                return pty_out

        if has_session(node_ip, name):
            return {"ok": False, "error": f"session {name!r} already exists on {node_ip}", "name": name}

        # Mint persistent session & block entity IDs and build convergent KORE_* env for tmux.
        entity_id, block_id = _ensure_tmux_entity_ids(node_ip, name, block_type="terminal")
        tmux_term_env: dict[str, str] = {}
        build_tmux_cmd_fn = None
        try:
            pkg_parent = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
            if pkg_parent not in sys.path:
                sys.path.insert(0, pkg_parent)
            from kore.backends.base import build_kore_terminal_env  # noqa: PLC0415
            from kore.backends.tmux import build_tmux_new_session_cmd  # noqa: PLC0415
            from kore.protocols.osc7577 import generate_osc7577_token  # noqa: PLC0415

            osc7577_token = generate_osc7577_token()
            tmux_term_env = build_kore_terminal_env(
                session_name=name,
                block_id=block_id or name,
                entity_id=entity_id or name,
                backend="tmux",
                node_ip=node_ip,
                node_label=propagated_env.get("KORE_NODE_LABEL", ""),
                server_url=propagated_env.get("KORE_SERVER_URL", ""),
                wb_token=propagated_env.get("KORE_WB_TOKEN", ""),
                osc7577_token=osc7577_token,
                provider=provider,
                base_env=os.environ,
                extra_env=propagated_env,
                include_base=False,
                strip_tmux=False,
            )
            build_tmux_cmd_fn = build_tmux_new_session_cmd
        except Exception:  # noqa: BLE001
            tmux_term_env = dict(propagated_env)

        # All validated caller env vars (and secrets) travel cleanly via tmux `-e` / `set-environment`;
        # NEVER echo caller env vars into pane scrollback via `send-keys`.
        if provider == "claude":
            tmux_term_env.setdefault("IS_SANDBOX", "1")
        env_prefix = "IS_SANDBOX=1 " if provider == "claude" else ""
        args_suffix = (" " + " ".join(shlex.quote(a) for a in clean_args)) if clean_args else ""

        inner = _driver_start_command(
            provider=provider,
            target=target,
            env_prefix=env_prefix,
            binary=clean_binary or (claude_path if provider == "claude" else ""),
            resume_id=resume_id,
            extra_args=clean_args,
            model=clean_model,
            permission_mode=(clean_rt_mode or clean_perm),
            command=command,
            effort=clean_effort,
            runtime_mode=clean_rt_mode,
            interaction_mode=clean_inter_mode,
            service_tier=clean_tier,
            sandbox=clean_sandbox,
            profile_id=clean_profile,
        )
        if not inner and provider == "claude":
            bin_cmd = clean_binary or claude_path or "claude"
            eff_pm = clean_rt_mode or clean_perm
            pm_low = eff_pm.lower().replace("_", "-")
            if not eff_pm or pm_low in ("full-access", "bypasspermissions", "bypass", "yolo", "full-auto"):
                pm_flag = "--dangerously-skip-permissions"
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
                pm_flag = f"--permission-mode {shlex.quote(pm_map.get(pm_low, eff_pm))}"
            inner = f"cd {quote_path(target)} && {env_prefix}{shlex.quote(bin_cmd)} {pm_flag}"
            if clean_model:
                inner += f" --model {shlex.quote(clean_model)}"
            if resume_id:
                inner += f" --resume {shlex.quote(resume_id)}"
            inner += args_suffix
        elif not inner and provider == "agy":
            bin_cmd = clean_binary or "agy"
            inner = f"cd {quote_path(target)} && {env_prefix}{shlex.quote(bin_cmd)}"
            if clean_model:
                inner += f" --model {shlex.quote(clean_model)}"
            if resume_id:
                inner += f" --resume {shlex.quote(resume_id)}"
            inner += args_suffix
        elif not inner and provider == "codex":
            bin_cmd = clean_binary or "codex"
            inner = f"cd {quote_path(target)} && {env_prefix}{shlex.quote(bin_cmd)}"
            if resume_id:
                inner += f" resume {shlex.quote(resume_id)}"
            if clean_model:
                inner += f" --model {shlex.quote(clean_model)}"
            if clean_sandbox:
                inner += f" --sandbox {shlex.quote(clean_sandbox)}"
            inner += args_suffix
        elif not inner and provider == "acp":
            if clean_binary:
                inner = f"cd {quote_path(target)} && {env_prefix}{shlex.quote(clean_binary)}{args_suffix}"
            elif clean_args:
                inner = f"cd {quote_path(target)} && {env_prefix}" + " ".join(shlex.quote(a) for a in clean_args)
            else:
                inner = f"cd {quote_path(target)} && {env_prefix}acp"
        elif not inner and command:
            if isinstance(command, (list, tuple)):
                cmd_str = " ".join(shlex.quote(str(x)) for x in command if str(x))
            else:
                cmd_str = str(command).strip()
            if cmd_str:
                inner = f"cd {quote_path(target)} && {env_prefix}{cmd_str}"
        elif not inner and clean_binary:
            # Custom shell / CLI command
            inner = f"cd {quote_path(target)} && {env_prefix}{shlex.quote(clean_binary)}{args_suffix}"

        should_auto_enter = bool(inner) and (
            provider != "shell" or bool(command) or bool(clean_binary)
        )
        if build_tmux_cmd_fn is not None:
            # Execute agent/explicit launch commands cleanly (auto_enter=True) while keeping
            # pure interactive `provider == "shell"` sessions with no command untouched.
            cmd = build_tmux_cmd_fn(
                name,
                target,
                tmux_term_env,
                inner=inner,
                auto_enter=should_auto_enter,
            )
        elif inner:
            enter_part = f" && tmux send-keys -t ={name}: Enter" if should_auto_enter else ""
            cmd = (
                f"tmux new-session -d -s {name} -c {quote_path(target)} && "
                f"tmux send-keys -t ={name}: -l -- {shlex.quote(inner)}{enter_part} && echo OK"
            )
        else:
            cmd = f"tmux new-session -d -s {name} -c {quote_path(target)} && echo OK"
        r = sh(node_ip, cmd, 30)
        if "OK" not in r["stdout"]:
            return {"ok": False, "error": (r["stderr"] or r["stdout"] or "tmux new-session failed").strip()}

        register(name, node_ip, cwd, role, provider=provider, runtime="tmux", view=view)
        try:
            _load_router().remember(node_ip, name, "tmux")
        except Exception:  # noqa: BLE001
            pass
        out_res: dict[str, Any] = {
            "ok": True,
            "name": name,
            "node_ip": node_ip,
            "cwd": cwd,
            "role": role,
            "provider": provider,
            "runtime": "tmux",
            "default_view": view,
            "state": "created",
            "note": (
                "会话已创建并启动"
                if (inner and should_auto_enter)
                else ("启动命令已输入 tmux 会话但未回车；在终端里按 Enter 即可启动" if inner else "Shell 会话已创建")
            ),
        }
        if clean_profile:
            out_res["profile_id"] = clean_profile
        if entity_id:
            out_res["entity_id"] = entity_id
        if block_id:
            out_res["block_id"] = block_id
        return out_res


_TMUX_KEY_TO_BYTES: dict[str, bytes] = {
    "Enter": b"\r",
    "Escape": b"\x1b",
    "Tab": b"\t",
    "BTab": b"\x1b[Z",
    "Space": b" ",
    "BSpace": b"\x7f",
    "Up": b"\x1b[A",
    "Down": b"\x1b[B",
    "Right": b"\x1b[C",
    "Left": b"\x1b[D",
    "Home": b"\x1b[H",
    "End": b"\x1b[F",
    "DC": b"\x1b[3~",
    "IC": b"\x1b[2~",
    "PageUp": b"\x1b[5~",
    "PPage": b"\x1b[5~",
    "PageDown": b"\x1b[6~",
    "NPage": b"\x1b[6~",
    "F1": b"\x1bOP",
    "F2": b"\x1bOQ",
    "F3": b"\x1bOR",
    "F4": b"\x1bOS",
    "F5": b"\x1b[15~",
    "F6": b"\x1b[17~",
    "F7": b"\x1b[18~",
    "F8": b"\x1b[19~",
    "F9": b"\x1b[20~",
    "F10": b"\x1b[21~",
    "F11": b"\x1b[23~",
    "F12": b"\x1b[24~",
}


def _key_name_to_pty_bytes(key: str) -> bytes:
    k = validate_key(key)
    if k in _TMUX_KEY_TO_BYTES:
        return _TMUX_KEY_TO_BYTES[k]
    if len(k) == 3 and k.startswith("C-") and k[2].isalpha():
        return bytes([ord(k[2].lower()) - ord("a") + 1])
    if len(k) == 3 and k.startswith("M-") and k[2].isascii():
        return b"\x1b" + k[2].encode("ascii")
    if len(k) == 1 and k.isascii():
        return k.encode("ascii")
    raise ValueError(f"unsupported pty key name: {key!r}")


def kore_send(node_ip: str, name: str, message: str, wait: bool = True, timeout: int = 600) -> dict[str, Any]:
    validate_ip(node_ip)
    name = norm_name(name)

    # Route native-pty sessions cleanly through BackendRouter BEFORE taking tmux session_lock
    # (write_pty_input acquires session_lock internally).
    pty_write_res: dict[str, Any] | None = None
    br = _self_bridge_handle()
    router = None
    try:
        router = _load_router()
        raw = (message or "").encode("utf-8")
        pty_write_res = router.write_pty_input(
            br,
            node_ip,
            name,
            raw,
            len(message or ""),
            submit=True,
        )
    except Exception:  # noqa: BLE001
        pty_write_res = None

    if pty_write_res is not None:
        if not pty_write_res.get("ok"):
            return {"ok": False, "error": str(pty_write_res.get("error") or f"pty write failed for {name!r}")}
        mark_busy(node_ip, name)

        def _pty_capture(lines: int) -> tuple[bool, str]:
            pr = router.read_pty(br, node_ip, name, lines=lines, ansi=False) if router is not None else None
            if pr is None or not pr.get("ok"):
                return False, ""
            return True, str(pr.get("text") or "")

        if not wait:
            time.sleep(3)
            _, cap_out = _pty_capture(120)
            return {
                "ok": True,
                "name": name,
                "runtime": "native-pty",
                "state": "sent",
                "output": clean(cap_out),
            }

        deadline = time.time() + timeout
        idle_streak = 0
        last = ""
        time.sleep(2)
        while time.time() < deadline:
            ok_read, pane = _pty_capture(200)
            if not ok_read:
                # Transient read_pty failure must never look like an idle pane.
                time.sleep(2)
                continue
            last = pane
            st = session_state(node_ip, name, pane)
            if st == "busy":
                idle_streak = 0
            elif st == "waiting":
                return {"ok": True, "name": name, "runtime": "native-pty", "state": "waiting", "output": clean(pane)}
            else:
                idle_streak += 1
                if idle_streak >= 2:
                    return {"ok": True, "name": name, "runtime": "native-pty", "state": "idle", "output": clean(pane)}
            time.sleep(2)

        return {
            "ok": True,
            "name": name,
            "runtime": "native-pty",
            "state": "timeout",
            "note": f"still busy after {timeout}s; output is partial and work continues",
            "output": clean(last),
        }

    with session_lock(node_ip, name):
        if not has_session(node_ip, name):
            return {"ok": False, "error": f"session {name!r} not found on {node_ip}"}

        try:
            if message:
                send_keys(node_ip, name, literal=message)
                time.sleep(0.3)
            send_keys(node_ip, name, key="Enter")
        except RuntimeError as exc:
            return {"ok": False, "error": str(exc)}
        mark_busy(node_ip, name)   # optimistic: the turn is starting (UserPromptSubmit confirms)

    if not wait:
        time.sleep(3)
        return {"ok": True, "name": name, "state": "sent", "output": clean(capture(node_ip, name, 120))}

    deadline = time.time() + timeout
    idle_streak = 0
    last = ""
    time.sleep(2)  # let Claude Code register the input before the first busy check
    while time.time() < deadline:
        pane = capture(node_ip, name, 200)
        last = pane
        st = session_state(node_ip, name, pane)
        if st == "busy":
            idle_streak = 0
        elif st == "waiting":
            # Claude stopped on a permission / choice prompt: nothing settles until
            # someone answers, so hand back now instead of burning the timeout.
            return {"ok": True, "name": name, "state": "waiting", "output": clean(pane)}
        else:
            idle_streak += 1
            # Two consecutive idle reads: Claude Code pauses between tool calls, so a
            # single quiet sample is not settlement.
            if idle_streak >= 2:
                return {"ok": True, "name": name, "state": "idle", "output": clean(pane)}
        time.sleep(2)

    return {"ok": True, "name": name, "state": "timeout",
            "note": f"still busy after {timeout}s; output is partial and work continues",
            "output": clean(last)}


def _self_bridge_handle():
    """Return a module/object handle for `default_router` even if `__name__` is absent from `sys.modules`."""
    mod = sys.modules.get(__name__)
    if mod is not None:
        return mod
    return types.SimpleNamespace(
        node_runtime_call=node_runtime_call,
        sh=sh,
        has_session=has_session,
        capture=capture,
        send_keys=send_keys,
        norm_name=norm_name,
        session_lock=session_lock,
    )


def kore_read(node_ip: str, name: str, lines: int = 120) -> dict[str, Any]:
    validate_ip(node_ip)
    name = norm_name(name)
    try:
        pty_res = _load_router().read_pty(_self_bridge_handle(), node_ip, name, lines=lines, ansi=False)
        if pty_res is not None:
            if not pty_res.get("ok"):
                return {
                    "ok": False,
                    "name": name,
                    "runtime": "native-pty",
                    "error": str(pty_res.get("error") or f"pty read failed for {name!r}"),
                }
            raw_text = str(pty_res.get("text") or "")
            p_status = str(pty_res.get("status") or "").strip().lower()
            if p_status == "dormant":
                st = "dormant"
            elif p_status == "running":
                st = session_state(node_ip, name, raw_text)
            else:
                st = "dead"
            return {
                "ok": True,
                "name": name,
                "runtime": "native-pty",
                "state": st,
                "output": clean(raw_text),
            }
    except Exception:  # noqa: BLE001
        pass
    if not has_session(node_ip, name):
        return {"ok": False, "error": f"session {name!r} not found on {node_ip}"}
    pane = capture(node_ip, name, lines)
    return {"ok": True, "name": name, "state": session_state(node_ip, name, pane),
            "output": clean(pane)}


def kore_keys(node_ip: str, name: str, key: str) -> dict[str, Any]:
    validate_ip(node_ip)
    name = norm_name(name)
    validate_key(key)

    pty_write_res: dict[str, Any] | None = None
    br = _self_bridge_handle()
    router = None
    try:
        router = _load_router()
        if router.is_native_pty(br, node_ip, name):
            raw = _key_name_to_pty_bytes(key)
            pty_write_res = router.write_pty_input(br, node_ip, name, raw, len(key))
    except ValueError as exc:
        return {"ok": False, "error": str(exc)}
    except Exception:  # noqa: BLE001
        pty_write_res = None

    if pty_write_res is not None:
        if not pty_write_res.get("ok"):
            return {"ok": False, "error": str(pty_write_res.get("error") or f"pty key write failed for {name!r}")}
        time.sleep(1.5)
        pr = router.read_pty(br, node_ip, name, lines=60, ansi=False) if router is not None else None
        out = clean(str((pr or {}).get("text") or "")) if (pr and pr.get("ok")) else ""
        return {"ok": True, "name": name, "runtime": "native-pty", "sent_key": key, "output": out}

    with session_lock(node_ip, name):
        if not has_session(node_ip, name):
            return {"ok": False, "error": f"session {name!r} not found on {node_ip}"}
        try:
            send_keys(node_ip, name, key=key)
        except RuntimeError as exc:
            return {"ok": False, "error": str(exc)}
        time.sleep(1.5)
        return {"ok": True, "name": name, "sent_key": key, "output": clean(capture(node_ip, name, 60))}


def kore_status(node_ip: str, name: str) -> dict[str, Any]:
    validate_ip(node_ip)
    name = norm_name(name)
    if not has_session(node_ip, name):
        try:
            extra = node_runtime_call(node_ip, "list_extra_sessions", {}, timeout=10)
            if isinstance(extra, dict) and extra.get("ok"):
                for sr in extra.get("structured") or []:
                    sn = str(sr.get("name") or "")
                    if sn == name or (TMUX_PREFIX + sn) == name:
                        return {"ok": True, "name": name, "tmux": False, "runtime": "structured",
                                "provider": sr.get("provider", "agy"), "claude": sr.get("provider") == "claude",
                                "state": str(sr.get("state") or "idle")}
                for pr in extra.get("native_pty") or []:
                    pn = str(pr.get("name") or "")
                    if pn == name or (TMUX_PREFIX + pn) == name:
                        alive = bool(pr.get("alive")) if "alive" in pr else (pr.get("status") == "running")
                        prov = str(pr.get("detected_provider") or pr.get("provider") or "shell")
                        is_dormant = (
                            str(pr.get("status") or "").strip().lower() == "dormant"
                            or bool(pr.get("dormant"))
                        )
                        if is_dormant:
                            alive = False
                            st = "dormant"
                        elif not alive:
                            st = "dead"
                        else:
                            reported_st = str(pr.get("state") or "").strip().lower()
                            pane_text = ""
                            if prov != "shell":
                                try:
                                    rd = node_runtime_call(
                                        node_ip, "pty_read", {"session": name, "lines": 40, "ansi": False}, timeout=5
                                    )
                                    if isinstance(rd, dict) and rd.get("ok"):
                                        pane_text = str(rd.get("text") or "")
                                except Exception:  # noqa: BLE001
                                    pane_text = ""
                                st = session_state(node_ip, name, pane_text)
                                if st == "idle" and reported_st in ("busy", "waiting"):
                                    st = reported_st
                            else:
                                st = reported_st if reported_st in ("busy", "waiting", "idle") else "idle"
                        st_row = {
                            "ok": True,
                            "name": name,
                            "tmux": False,
                            "runtime": "native-pty",
                            "provider": prov,
                            "claude": prov == "claude",
                            "alive": alive,
                            "exit_code": pr.get("exit_code"),
                            "state": st,
                        }
                        if is_dormant:
                            st_row.update({
                                "dormant": True,
                                "status": "dormant",
                                "bound_session_id": str(pr.get("bound_session_id") or ""),
                                "bound_transcript_path": str(pr.get("bound_transcript_path") or ""),
                                "cwd": str(pr.get("cwd") or pr.get("live_cwd") or ""),
                                "first_prompt": str(pr.get("first_prompt") or ""),
                                "generated_title": str(pr.get("generated_title") or ""),
                            })
                        return st_row
        except Exception:  # noqa: BLE001
            pass
        return {"ok": True, "name": name, "tmux": False, "claude": False, "state": "dead"}
    r = sh(
        node_ip,
        f"tmux list-panes -t ={name}: -F '#{{pane_pid}}\t#{{pane_current_command}}' | head -1 | "
        f"while IFS=$(printf '\\t') read -r pid cmd; do "
        f"echo \"CMD:$cmd\"; "
        f"pgrep -P \"$pid\" -a 2>/dev/null || true; "
        f"done",
        25,
    )
    out_text = (r.get("stdout") or "").lower()
    reg_rec = load_registry().get(name) or {}
    reg_prov = str(reg_rec.get("provider") or "").strip().lower()
    claude_alive = "claude" in out_text
    if claude_alive:
        detected_prov = "claude"
        agent_alive = True
    elif any(tok in out_text for tok in ("agy", "antigravity")):
        detected_prov = "agy"
        agent_alive = True
    elif any(tok in out_text for tok in ("codex", "ducx")):
        detected_prov = "codex"
        agent_alive = True
    elif any(tok in out_text for tok in ("opencode", "kiro", "acp")):
        detected_prov = "acp"
        agent_alive = True
    elif reg_prov == "shell":
        detected_prov = "shell"
        agent_alive = False
    else:
        detected_prov = reg_prov or "shell"
        # Non-shell registered provider with a running child process counts as alive.
        child_lines = [ln for ln in (r.get("stdout") or "").splitlines() if ln.strip() and not ln.startswith("CMD:")]
        agent_alive = bool(reg_prov and reg_prov != "shell" and child_lines)
    pane = capture(node_ip, name, 40)
    if detected_prov == "shell" and not agent_alive:
        state = "idle" if reg_prov == "shell" else "tmux_only"
    else:
        state = session_state(node_ip, name, pane) if agent_alive else "tmux_only"
    return {
        "ok": True,
        "name": name,
        "tmux": True,
        "provider": detected_prov,
        "claude": claude_alive,
        "agent_alive": agent_alive,
        "state": state,
        "summary": summarize(node_ip, name),
    }


def list_unmanaged(node_ip: str) -> list[dict[str, Any]]:
    """tmux sessions on node_ip that do NOT carry the prefix — candidates for kore_adopt.

    `adoptable` is false (with `why`) when the name cannot be adopted as-is: characters a
    session name may not have, a prefixed name that would be too long for the write door
    (48), or a `<prefix><name>` session that already exists."""
    validate_ip(node_ip)
    r = sh(node_ip, "tmux list-sessions -F "
                    "'#{session_name}\t#{session_windows}\t#{session_attached}\t#{pane_current_path}'"
                    " 2>/dev/null || true", 20)
    rows = [ln.split("\t") for ln in r["stdout"].splitlines() if ln.strip()]
    names = {row[0] for row in rows}
    out: list[dict[str, Any]] = []
    for row in rows:
        name = row[0]
        if name.startswith(TMUX_PREFIX):
            continue
        full = TMUX_PREFIX + name
        why = ""
        if not SESSION_NAME_RE.match(name):
            why = "名字只能含字母、数字、- 和 _"
        elif len(full) > 48:
            why = f"加上前缀后超过 48 个字符（{full}）"
        elif full in names:
            why = f"已经有一个叫 {full} 的 session"
        out.append({"name": name, "full_name": full,
                    "windows": int(row[1]) if len(row) > 1 and row[1].isdigit() else 0,
                    "attached": len(row) > 2 and row[2] not in ("", "0"),
                    "cwd": row[3] if len(row) > 3 else "",
                    "adoptable": not why, "why": why})
    return out


def kore_adopt(node_ip: str, name: str) -> dict[str, Any]:
    """Bring an existing tmux session under kore by renaming it into the prefix
    (`work` -> `kore-work`). Nothing inside the session is touched: the programs keep
    running and attached clients stay attached. `-t =name` matches the name exactly, so a
    session called `work` can never be confused with `work2`."""
    validate_ip(node_ip)
    if (
        not isinstance(name, str)
        or "\n" in name
        or "\r" in name
        or not SESSION_NAME_RE.match(name)
        or name.startswith(TMUX_PREFIX)
    ):
        return {"ok": False, "error": f"cannot adopt {name!r}: needs an unprefixed name "
                                      f"of letters, digits, - and _"}
    full = TMUX_PREFIX + name
    if not SESSION_NAME_RE.match(full) or len(full) > 48:
        return {"ok": False, "error": f"cannot adopt {name!r}: prefixed name {full!r} exceeds 48 chars"}
    with session_lock(node_ip, full):
        r = sh(node_ip,
               f"if ! tmux has-session -t ={name} 2>/dev/null; then echo NOSUCH; "
               f"elif tmux has-session -t ={full} 2>/dev/null; then echo EXISTS; "
               f"else tmux rename-session -t ={name} -- {full} && echo OK; fi", 20)
    out = r["stdout"]
    if "OK" in out:
        try:
            register(full, node_ip, "", "", runtime="tmux", view="terminal")
        except Exception:  # noqa: BLE001
            pass
        try:
            _load_router().remember(node_ip, full, "tmux")
        except Exception:  # noqa: BLE001
            pass
        return {"ok": True, "name": full, "from": name, "action": "adopted"}
    if "NOSUCH" in out:
        return {"ok": False, "error": f"no tmux session named {name!r} on {node_ip}"}
    if "EXISTS" in out:
        return {"ok": False, "error": f"a session named {full!r} already exists on {node_ip}"}
    return {"ok": False, "error": (r["stderr"] or out or "tmux rename-session failed").strip()}


def kore_stop(node_ip: str, name: str) -> dict[str, Any]:
    validate_ip(node_ip)
    name = norm_name(name)
    def _forget() -> None:
        try:
            _load_router().forget(node_ip, name)
        except Exception:  # noqa: BLE001
            pass
    with session_lock(node_ip, name):
        if has_session(node_ip, name):
            r = sh(node_ip, f"tmux kill-session -t ={name} 2>&1 && echo OK || echo FAIL", 20)
            if "OK" in r["stdout"]:
                unregister(name)
                _forget()
                return {"ok": True, "name": name, "action": "stopped"}
            return {"ok": False, "error": (r["stdout"] or "kill-session failed").strip()}
        # Try stopping structured or native-pty session if not in tmux
        sr = node_runtime_call(node_ip, "chat_stop", {"session": name, "remove": True}, timeout=15)
        if sr.get("ok"):
            unregister(name)
            _forget()
            return {"ok": True, "name": name, "action": "stopped", "runtime": "structured"}
        pr = node_runtime_call(node_ip, "pty_kill", {"session": name}, timeout=15)
        if pr.get("ok"):
            unregister(name)
            _forget()
            return {"ok": True, "name": name, "action": "stopped", "runtime": "native-pty"}
        _forget()
        return {"ok": False, "error": f"session {name!r} not found on {node_ip}"}


def node_run(node_ip: str, command: str, timeout: int = 120) -> dict[str, Any]:
    validate_ip(node_ip)
    r = sh(node_ip, command, timeout)
    return {"ok": r["rc"] == 0, "exit_code": r["rc"],
            "stdout": clean(r["stdout"]), "stderr": clean(r["stderr"])}


def node_read(node_ip: str, path: str, tail: int = 0) -> dict[str, Any]:
    validate_ip(node_ip)
    quoted = shlex.quote(str(path or ""))
    n_tail = max(0, int(tail or 0))
    cmd = f"tail -n {n_tail} -- {quoted}" if n_tail else f"cat -- {quoted}"
    r = sh(node_ip, cmd, 60)
    if r["rc"] != 0:
        return {"ok": False, "error": clean(r["stderr"]) or f"could not read {path}"}
    return {"ok": True, "path": path, "content": clean(r["stdout"])}


# ------------------------------------------------------------------- MCP surface

TOOLS: list[dict[str, Any]] = [
    {
        "name": "kore_cluster",
        "description": (
            "List every node the engine can reach — the server's own host plus any clients that have "
            "joined — by IP. Call this first to learn which nodes exist before placing or addressing "
            "any kore session. Fast (~1-3s)."
        ),
        "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False},
    },
    {
        "name": "kore_list",
        "description": (
            "List kore sessions (Claude Code teammates) with node, job name, role, busy/waiting/idle state and a "
            "short summary of what each is doing. This is the roster view: call it to see the whole team "
            "at once. Omit node_ip to scan registered nodes, or all alive nodes when none are registered."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "node_ip": {"type": "string", "description": "Restrict to one node IP."},
                "with_summary": {
                    "type": "boolean",
                    "description": "Include a 3-line activity summary per session. Default true.",
                },
            },
            "additionalProperties": False,
        },
    },
    {
        "name": "kore_start",
        "description": (
            "Start a new Claude Code teammate: a tmux session running the interactive Claude Code CLI on one "
            "worker node. Use one session per role (data production, training, evaluation) and set "
            "'role' so the roster explains itself. Takes ~10-25s while Claude Code boots. Fails if the name exists."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "node_ip": {"type": "string", "description": "Worker node IP from kore_cluster."},
                "name": {"type": "string", "description": "Session name; the session prefix (default 'kore-') is added if absent."},
                "cwd": {"type": "string", "description": "Working directory on that node. Default '~'."},
                "role": {
                    "type": "string",
                    "description": "What this teammate owns, e.g. 'data-production', 'training', 'eval'.",
                },
                "claude_path": {"type": "string", "description": "Absolute path to the claude binary if not on PATH."},
            },
            "required": ["node_ip", "name"],
            "additionalProperties": False,
        },
    },
    {
        "name": "kore_send",
        "description": (
            "Give one instruction to a kore teammate and, by default, wait until it goes idle before "
            "returning its screen. This is how real work is delegated. State the deliverable and where to "
            "write it; the session keeps its own history, so later instructions may reference earlier turns. "
            "A 'timeout' state means the work continues — poll later with kore_read instead of resending."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "node_ip": {"type": "string"},
                "session_name": {"type": "string"},
                "message": {"type": "string", "description": "The instruction to type into Claude Code."},
                "wait": {"type": "boolean", "description": "Wait until Claude Code is idle. Default true."},
                "timeout_seconds": {"type": "integer", "description": "Max wait. Default 600."},
            },
            "required": ["node_ip", "session_name", "message"],
            "additionalProperties": False,
        },
    },
    {
        "name": "kore_read",
        "description": (
            "Read a kore teammate's current screen without sending anything. Use to check on long-running "
            "work after a kore_send returned 'timeout'."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "node_ip": {"type": "string"},
                "session_name": {"type": "string"},
                "lines": {"type": "integer", "description": "Pane lines to capture. Default 120."},
            },
            "required": ["node_ip", "session_name"],
            "additionalProperties": False,
        },
    },
    {
        "name": "kore_keys",
        "description": (
            "Send one raw key to a kore teammate for menus and interrupts: Enter, Escape, Up, Down, Y, N, C-c. "
            "Escape interrupts Claude Code's current work; C-c would kill the process, so prefer Escape."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "node_ip": {"type": "string"},
                "session_name": {"type": "string"},
                "key": {"type": "string", "description": "tmux key token, e.g. Enter / Escape / Up / Y."},
            },
            "required": ["node_ip", "session_name", "key"],
            "additionalProperties": False,
        },
    },
    {
        "name": "kore_status",
        "description": (
            "Health-check one kore teammate: tmux alive, the claude process alive, busy/waiting/idle (waiting = blocked on a permission/choice prompt), plus an "
            "activity summary. 'tmux_only' means Claude Code crashed and the session needs restarting."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {"node_ip": {"type": "string"}, "session_name": {"type": "string"}},
            "required": ["node_ip", "session_name"],
            "additionalProperties": False,
        },
    },
    {
        "name": "kore_stop",
        "description": "Kill a kore teammate's tmux session and drop it from the roster. Unsaved Claude Code state is lost.",
        "inputSchema": {
            "type": "object",
            "properties": {"node_ip": {"type": "string"}, "session_name": {"type": "string"}},
            "required": ["node_ip", "session_name"],
            "additionalProperties": False,
        },
    },
    {
        "name": "node_run",
        "description": (
            "Run one shell command on a node and return stdout/stderr/exit code. Prefer this over asking a "
            "kore teammate to describe state: a command's output is evidence, a session's summary is a claim. "
            "Use for checking artifacts, nvidia-smi, tailing logs."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "node_ip": {"type": "string"},
                "command": {"type": "string"},
                "timeout_seconds": {"type": "integer", "description": "Default 120."},
            },
            "required": ["node_ip", "command"],
            "additionalProperties": False,
        },
    },
    {
        "name": "node_read",
        "description": "Read a file from a node — configs, metrics, logs, produced artifacts.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "node_ip": {"type": "string"},
                "path": {"type": "string", "description": "Absolute path on that node."},
                "tail": {"type": "integer", "description": "Only the last N lines; 0 reads the whole file."},
            },
            "required": ["node_ip", "path"],
            "additionalProperties": False,
        },
    },
]


def call_tool(name: str, a: dict[str, Any]) -> dict[str, Any]:
    if name == "kore_cluster":
        return kore_cluster()
    if name == "kore_list":
        return kore_list(a.get("node_ip") or None, bool(a.get("with_summary", True)))
    if name == "kore_start":
        return kore_start(
            str(a["node_ip"]), str(a["name"]),
            str(a.get("cwd") or "~"), str(a.get("role") or ""), str(a.get("claude_path") or ""),
        )
    if name == "kore_send":
        return kore_send(
            str(a["node_ip"]), str(a["session_name"]), str(a["message"]),
            bool(a.get("wait", True)), int(a.get("timeout_seconds") or 600),
        )
    if name == "kore_read":
        return kore_read(str(a["node_ip"]), str(a["session_name"]), int(a.get("lines") or 120))
    if name == "kore_keys":
        return kore_keys(str(a["node_ip"]), str(a["session_name"]), str(a["key"]))
    if name == "kore_status":
        return kore_status(str(a["node_ip"]), str(a["session_name"]))
    if name == "kore_stop":
        return kore_stop(str(a["node_ip"]), str(a["session_name"]))
    if name == "node_run":
        return node_run(str(a["node_ip"]), str(a["command"]), int(a.get("timeout_seconds") or 120))
    if name == "node_read":
        return node_read(str(a["node_ip"]), str(a["path"]), int(a.get("tail") or 0))
    return {"ok": False, "error": f"unknown tool {name!r}"}


def send(obj: dict[str, Any]) -> None:
    with _stdout_lock:
        sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
        sys.stdout.flush()


def handle(msg: dict[str, Any]) -> None:
    method, rid, params = msg.get("method"), msg.get("id"), msg.get("params") or {}

    if method == "initialize":
        send({"jsonrpc": "2.0", "id": rid, "result": {
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {"tools": {}},
            "serverInfo": {"name": SERVER_NAME, "version": SERVER_VERSION},
        }})
        return
    if method in ("notifications/initialized", "initialized"):
        return
    if method == "ping":
        send({"jsonrpc": "2.0", "id": rid, "result": {}})
        return
    if method == "tools/list":
        send({"jsonrpc": "2.0", "id": rid, "result": {"tools": TOOLS}})
        return
    if method == "tools/call":
        tool = str(params.get("name"))
        args = params.get("arguments") or {}
        if not isinstance(args, dict):
            send({"jsonrpc": "2.0", "id": rid,
                  "error": {"code": -32602, "message": "arguments must be an object"}})
            return
        log(f"call {tool} {json.dumps(args, ensure_ascii=False)[:200]}")
        t0 = time.time()
        try:
            result = call_tool(tool, args)
        except KeyError as exc:
            result = {"ok": False, "error": f"missing required argument: {exc}"}
        except Exception as exc:  # noqa: BLE001 - a tool fault must not kill the server
            result = {"ok": False, "error": f"{type(exc).__name__}: {exc}"}
        result.setdefault("elapsed_seconds", round(time.time() - t0, 1))
        send({"jsonrpc": "2.0", "id": rid, "result": {
            "content": [{"type": "text", "text": json.dumps(result, ensure_ascii=False, indent=2)}],
            "isError": not result.get("ok", False),
        }})
        return
    if rid is not None:
        send({"jsonrpc": "2.0", "id": rid,
              "error": {"code": -32601, "message": f"method not found: {method}"}})


def main() -> None:
    if not KORE_AGENT_TOKEN:
        log("WARNING: KORE_AGENT_TOKEN is empty — a client agent's /exec is unauthenticated "
            "RCE; set it (same value on the server and every client) before any cross-node use")
    log(f"ready (self node={_local_node_ip()} agents={KORE_AGENTS_FILE} "
        f"ttl={int(KORE_AGENT_TTL)}s prefix={TMUX_PREFIX} registry={REGISTRY_FILE})")
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            log(f"ignoring non-JSON input: {line[:120]}")
            continue
        if not isinstance(msg, dict):
            send({"jsonrpc": "2.0", "id": None,
                  "error": {"code": -32600, "message": "Invalid Request: expected JSON object"}})
            continue
        try:
            handle(msg)
        except Exception as exc:  # noqa: BLE001 - keep serving after any fault
            log(f"handler error: {exc!r}")
            if isinstance(msg, dict) and msg.get("id") is not None:
                send({"jsonrpc": "2.0", "id": msg["id"],
                      "error": {"code": -32603, "message": f"internal error: {exc}"}})


if __name__ == "__main__":
    main()
