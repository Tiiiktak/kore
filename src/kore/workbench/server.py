#!/usr/bin/env python3
"""kore web server — dashboard + kore session control.

Standalone workbench: the RSI loop/verdict/gate surface has been removed, leaving
only Claude Code session management and the live terminal.

Endpoints:
  GET  /                    the dashboard
  GET  /api/state           lean kore-only view (write policy + roster + liveness)
  GET  /api/health          liveness (open, so `service.sh status` needs no secret)
  GET  /api/kore/policy       the effective kore write policy (allowlist, protections)
  GET  /api/kore/roster       kore sessions; ?scan=cluster sweeps every live node
  GET  /api/kore/read         capture one pane
  GET  /api/kore/stream       the same capture as a live SSE feed (diff frames, ~1s)
  GET  /api/kore/bytes        the same pane as a BYTE stream (tmux control mode, no tick)
  GET  /ws                    one read-only WebSocket multiplexing every pane's byte stream
                              (each frame tagged by a client-chosen stream id)
  GET  /api/kore/streams      how many SSE feeds are open right now, and the cap
  GET  /api/kore/status       tmux/claude liveness for one session
  GET  /api/kore/jobs         recent write jobs
  GET  /api/kore/job?id=      one write job
  GET  /api/agents          the HTTP-agent registry the bridge routes to (TTL-pruned)
  GET  /api/kore/unmanaged    tmux sessions on a node that do not carry the prefix yet
  GET  /api/kore/fs/{roots,list,read}   read-only file browser (roots = session cwds + $HOME + $KORE_FS_ROOTS)
  POST /api/kore/{start,stop,send,keys,input,resize,adopt}   drive a kore session; returns a job id
  POST /api/agents/register an agent pushes its {node_ip,agent_url,sessions}; fenced by
                            KORE_AGENT_TOKEN (a different trust domain from the WB token)

SECURITY: shared-token auth (2026-09-23). Every endpoint except /api/health needs
the token from $WB_TOKEN_FILE (default workbench/.token, mode 0600, auto-generated
on first start).
  * GET  accepts `Authorization: Bearer <tok>` or `?token=<tok>`.
  * POST accepts the Bearer header ONLY. A write token in a URL ends up in browser
    history, referrers and reverse-proxy logs; reads already leaked that way and
    that is bad enough without letting it start remote processes.
Every POST also has to echo `confirm: "<verb>:<node_ip>:<session>"`, so a blind or
cross-site post cannot act without naming what it is acting on.

Writes never execute inline: koreops.py returns a job id and the work runs on a
background thread. `kore_send(wait=True)` can block for minutes, and a handler that
waited would freeze the dashboard for every other viewer.

/api/kore/stream is the first handler that deliberately occupies its thread for as long
as the client stays connected, which looks like the exact thing the paragraph above
forbids. It is allowed for three reasons, and all three are load-bearing:
  * it is a READ. The rule exists because a write holds the bridge's per-session lock;
    a capture takes no lock, so a slow one blocks nobody but its own viewer.
  * the server is ThreadingMixIn with daemon_threads, so one thread per open pane is
    the cost, and it is capped (MAX_STREAMS) with a 503 before a single byte of stream
    is written — never an unbounded thread pool.
  * it has no write counterpart that could be reached this way: do_POST only ever
    takes a verb from the /api/kore/ prefix and demands `verb in koreops.WRITE_VERBS`, and
    neither "stream" nor "streams" is in that set, so POSTing either is a 404. The SSE
    code path calls koreops.read_verb() and nothing else.
"""

from __future__ import annotations

import base64
import concurrent.futures
import fcntl
import gzip
import hashlib
import hmac
import http.server
import importlib.util
import inspect
import json
import os
import queue
import re
import secrets
import select
import shlex
import socket
import socketserver
import struct
import subprocess
import sys
import tempfile
import threading
import time
import traceback
from urllib.parse import parse_qs, urlsplit

HOST = os.environ.get("WB_HOST", "127.0.0.1")
PORT = int(os.environ.get("WB_PORT", "8198"))
# 2026-10-12: 一个进程，两个门牌号。原来是两个 server.py 各占一个口（8197 给人看，8198 给
# 自检脚本），而「两个进程」意味着可以是两份代码 —— 真出过一次：8197 跑着几小时前的旧进
# 程、页面却是从磁盘读的新代码，于是 /api/kore/bytes 全 404，每个 pane 都静默降级回 1 秒一拍
# 的抓屏流，没人立刻发现。一个进程就不可能再分叉。
# 8198 不能直接丢：m45/m46 的收尾是 check("live board on 8198 still healthy")，m46 是别人
# 的文件不许改；ref/ 下还有二十来个自检脚本把 8198 写死了，它们得能原样复算。
# 同一个 Handler 多开一个监听口：同一份代码、同一份 state、同一批常驻 agent、同一个
# /api/kore/streams 槽位池。鉴权没有任何松动 —— 从哪个口进来都走 _validate。
ALSO = [int(p) for p in (os.environ.get("WB_PORT_ALSO") or "").replace(",", " ").split()]
HERE = os.path.dirname(os.path.abspath(__file__))
_SRC_ROOT = os.path.dirname(os.path.dirname(HERE))
if _SRC_ROOT not in sys.path:
    sys.path.insert(0, _SRC_ROOT)

from kore.chat import event_store as event_store_mod  # noqa: E402
from kore.chat.event_store import EventStore  # noqa: E402
from kore.contracts.schema import PROTOCOL_VERSION  # noqa: E402
from kore.orchestration import Orchestrator, ProjectionBroker  # noqa: E402
from kore.providers import create_default_registry  # noqa: E402

TOKEN_FILE = os.environ.get("WB_TOKEN_FILE", os.path.join(HERE, ".token"))
KORE_OPS_PATH = os.environ.get("KORE_OPS_PATH", os.path.join(os.path.dirname(HERE), "koreops.py"))
MAX_BODY = 16 * 1024 * 1024
WVIEW_MAX = 12 * 1024 * 1024   # browser-window reverse proxy: cap one fetched response
WVIEW_TTL = 12 * 3600          # a wview ticket's lifetime (seconds)
# The dashboard page itself: only kore may frame it (a proxied page must never frame the
# board to click-jack it), and the ?token= in its URL must never ride out in a Referer.
PAGE_HEADERS = {"Content-Security-Policy": "frame-ancestors 'self'",
                "Referrer-Policy": "no-referrer", "X-Content-Type-Options": "nosniff"}
# Every proxied response. `sandbox` WITHOUT allow-same-origin makes the proxied document an
# opaque origin even though it is served from kore's host:port — so it can never read the
# dashboard's localStorage / window.TOKEN or call /api/kore/* as the board (2026-10-24 audit
# P0-1: same-origin + allow-scripts + allow-same-origin was a full board takeover).
WVIEW_HEADERS = {
    "Content-Security-Policy": "sandbox allow-scripts allow-forms allow-popups "
                               "allow-popups-to-escape-sandbox allow-modals allow-downloads",
    "Referrer-Policy": "no-referrer", "X-Content-Type-Options": "nosniff",
    # the opaque-origin page's own fetch()es back through the proxy are cross-origin now;
    # no credentials ride on them (the ticket is in the path), so `*` grants nothing new.
    "Access-Control-Allow-Origin": "*"}


def _list_local_listening_ports() -> list[dict]:
    """Read-only discovery of TCP ports currently listening on the board host (Linux /proc).

    Stdlib only, no subprocesses. Returns sorted list of {port, host, process} for dev-server
    quick-launch in BrowserView. Silently returns [] on non-Linux or restricted procfs."""
    entries: dict[int, dict] = {}
    inodes: dict[str, list[int]] = {}
    for proc_file, is_v6 in (("/proc/net/tcp", False), ("/proc/net/tcp6", True)):
        try:
            with open(proc_file, encoding="ascii", errors="ignore") as fh:
                lines = fh.readlines()[1:]
        except OSError:
            continue
        for ln in lines:
            parts = ln.split()
            if len(parts) < 10 or parts[3] != "0A":  # 0A == TCP_LISTEN
                continue
            local = parts[1]
            try:
                addr_hex, port_hex = local.split(":", 1)
                port = int(port_hex, 16)
            except ValueError:
                continue
            if port <= 0 or (port < 1024 and port not in (80, 443)):
                continue
            if is_v6:
                is_loop = addr_hex.endswith("00000001") or addr_hex == "00000000000000000000000001000000"
                host = "localhost" if is_loop else "0.0.0.0"
            else:
                host = "localhost" if addr_hex.endswith("7F") else "0.0.0.0"
            inode = parts[9]
            if port not in entries or entries[port]["host"] == "localhost":
                entries[port] = {"port": port, "host": host, "process": ""}
            if inode and inode != "0":
                inodes.setdefault(inode, []).append(port)

    if inodes:
        try:
            for pid in os.listdir("/proc"):
                if not pid.isdigit():
                    continue
                fd_dir = f"/proc/{pid}/fd"
                try:
                    fds = os.listdir(fd_dir)
                except OSError:
                    continue
                matched_ports: list[int] = []
                for fd in fds:
                    try:
                        target = os.readlink(f"{fd_dir}/{fd}")
                    except OSError:
                        continue
                    if target.startswith("socket:[") and target.endswith("]"):
                        ino = target[8:-1]
                        if ino in inodes:
                            matched_ports.extend(inodes[ino])
                if not matched_ports:
                    continue
                proc_name = ""
                try:
                    with open(f"/proc/{pid}/comm", encoding="utf-8", errors="ignore") as cf:
                        proc_name = cf.read().strip()
                except OSError:
                    pass
                if proc_name:
                    for p in matched_ports:
                        if p in entries and not entries[p]["process"]:
                            entries[p]["process"] = proc_name
        except OSError:
            pass

    _WEB_PROCS = (
        "node", "python", "uvicorn", "gunicorn", "vite", "next", "bun", "deno",
        "nginx", "caddy", "httpd", "go", "kore", "t3", "code", "ruby", "java",
    )

    def _port_rank(item: dict) -> tuple[int, int]:
        port = item["port"]
        proc = (item.get("process") or "").lower()
        is_web_proc = any(w in proc for w in _WEB_PROCS)
        is_dev_port = (
            port in (80, 443, 3000, 3001, 4173, 5173, 5174, 8000, 8080, 8198, 8427, 8888)
            or (3000 <= port <= 3999)
            or (5170 <= port <= 5185)
            or (8000 <= port <= 8999)
        )
        if is_web_proc and is_dev_port:
            return (0, port)
        if is_dev_port:
            return (1, port)
        if is_web_proc:
            return (2, port)
        if proc:
            return (3, port)
        return (4, port)

    return sorted(entries.values(), key=_port_rank)


def _wview_ticket(exp: int | None = None) -> str:
    """A wview-ONLY credential: proves "the board issued this" and expires. A proxied page
    can read its own URL, so the ticket must not be the board token (which drives panes)."""
    exp = int(exp or time.time() + WVIEW_TTL)
    mac = hmac.new(TOKEN.encode(), f"wview|{exp}".encode(), hashlib.sha256).hexdigest()[:32]
    return f"wv1.{exp}.{mac}"


def _wview_ticket_ok(t: str) -> bool:
    try:
        ver, exp, _ = t.split(".", 2)
        return ver == "wv1" and int(exp) > time.time() and hmac.compare_digest(t, _wview_ticket(int(exp)))
    except (ValueError, TypeError):
        return False


def _wview_host_ok(host: str) -> str:
    """'' when the proxy may connect to `host`, else the refusal reason. Resolves first and
    judges every address (decimal / v4-mapped / DNS names all land here as real IPs), so
    string tricks can't reach the cloud metadata service. Intranet and loopback stay
    allowed on purpose: previewing the user's own dev servers is the feature."""
    import ipaddress  # noqa: PLC0415
    try:
        infos = socket.getaddrinfo(host, None)
    except OSError as e:
        return f"dns: {e}"
    for info in infos:
        try:
            ip = ipaddress.ip_address(info[4][0].split("%", 1)[0])
        except ValueError:
            return "bad address"
        ip = getattr(ip, "ipv4_mapped", None) or ip
        if ip.is_link_local or ip.is_multicast or ip.is_unspecified or ip.is_reserved:
            return f"blocked address {ip}"
    return ""

# Installed version, surfaced to the dashboard via /api/state so the titlebar can show it.
# Read from the package's __init__.py BY PATH: this file runs as a script, so the `kore`
# package is importable only when it happens to be installed into site-packages (uv tool),
# not from a clone or an install.sh install.
def _read_version() -> str:
    try:
        with open(os.path.join(os.path.dirname(HERE), "__init__.py"), encoding="utf-8") as f:
            m = re.search(r'^__version__\s*=\s*["\']([^"\']+)["\']', f.read(), re.M)
        if m:
            return m.group(1)
    except OSError:
        pass
    try:
        from kore import __version__
        return __version__
    except Exception:    # a missing version is non-critical
        return "?"


KORE_VERSION = _read_version()

# The client-agent registry, and the token that fences the register-push door. This is a
# SEPARATE trust domain from the WB token above: KORE_AGENT_TOKEN is the server<->client
# agent secret, carried by client agents, never by browsers. Every client reaches the
# roster through this ONE door: its agent POSTs {node_ip,agent_url,sessions} here each
# heartbeat and the server writes it into KORE_AGENTS_FILE. The server's own node needs no
# agent and no registry entry — the engine routes it locally. See kore-agent.py /
# kore-bridge.py for the readers.
KORE_AGENT_TOKEN = os.environ.get("KORE_AGENT_TOKEN", "")
# The one-line installer, shown in the dashboard's "add a machine" panel (same default and
# override as `kore` itself, see cli.INSTALL_URL).
INSTALL_URL = os.environ.get(
    "KORE_INSTALL_URL",
    f"https://raw.githubusercontent.com/{os.environ.get('KORE_REPO', 'Tiiiktak/kore')}/main/install.sh")
# Host-local by default — see kore-bridge.py's KORE_AGENTS_FILE (keep the two in sync).
KORE_AGENTS_FILE = os.path.expanduser(os.environ.get("KORE_AGENTS_FILE") or os.path.join(
    os.environ.get("KORE_RUNTIME_DIR") or os.path.join(tempfile.gettempdir(), f"kore-{os.getuid()}"),
    "agents.json"))
_IP_RE = re.compile(r"^\d{1,3}(?:\.\d{1,3}){3}$")
_WS_NAME_RE = re.compile(r"^[A-Za-z0-9_-]{1,64}$")   # tmux session name on a ws subscription


# Display labels: a nickname and/or an icon per node (key = node_ip) and per session
# (key = "<node_ip>/<session>"). Kept server-side so every device shows the same names.
# Icons are drawn by the dashboard; here an icon is only an id ("cat", "apple", …).
_STATE_HOME = os.path.expanduser(os.environ.get("KORE_STATE_HOME") or "~/.kore")
LABELS_FILE = os.path.join(_STATE_HOME, "labels.json")
# Platform config the user edits from the dashboard (not the write POLICY in
# dispatch-allowlist.json). The upgrade proxy — github.com is usually blocked on an intranet
# node, so the user points the latest-check + `kore upgrade` at a proxy here — and
# `sysinfo_gpu` ("1" = also run nvidia-smi in the overview metrics; default off).
# Local + 0600: it may carry proxy credentials, so it is never committed and never logged.
CONFIG_FILE = os.path.join(_STATE_HOME, "config.json")
_CONFIG_KEYS = ("upgrade_proxy", "no_proxy", "sysinfo_gpu")
_config_mu = threading.Lock()


# In-memory copy, same reasoning as labels: this board is the only writer, and the config is
# read on the sysinfo poll — so never re-open the (NFS) file per request.
_config_cache: dict | None = None


def _config_load() -> dict:
    """The platform config, as a fresh copy."""
    global _config_cache
    if _config_cache is None:
        _config_cache = _config_read()
    return dict(_config_cache)


def _sanitize_agent_profiles(raw: object) -> list[dict]:
    """Validate & normalize T3-style user-configured agent profiles."""
    if not isinstance(raw, list):
        return []
    out: list[dict] = []
    seen: set[str] = set()
    for item in raw[:32]:
        if not isinstance(item, dict):
            continue
        pid = re.sub(r"[^A-Za-z0-9_-]", "", str(item.get("id") or "").strip())[:48]
        if not pid or pid in seen:
            continue
        seen.add(pid)
        driver = str(item.get("driver") or "claude").strip().lower()
        if driver not in ("claude", "agy", "codex", "acp", "shell"):
            driver = "claude"
        name = str(item.get("name") or pid).strip()[:48] or pid
        binary = str(item.get("binary") or "").strip()[:256]
        if any(c in binary for c in "\x00\r\n;|&$`<>"):
            binary = ""
        raw_args = item.get("args")
        args: list[str] = []
        if isinstance(raw_args, list):
            for a in raw_args[:32]:
                s = str(a).strip()[:256]
                if s and not any(c in s for c in "\x00\r\n"):
                    args.append(s)
        raw_env = item.get("env")
        env: dict[str, str] = {}
        if isinstance(raw_env, dict):
            for k, v in list(raw_env.items())[:32]:
                ks = str(k).strip()
                vs = str(v)
                if re.match(r"^[A-Za-z_][A-Za-z0-9_]{0,63}$", ks) and len(vs) <= 1024 and not any(
                    c in vs for c in "\x00\r\n"
                ):
                    env[ks] = vs
        rt = str(item.get("default_runtime") or ("native-pty" if driver == "shell" else "tmux")).strip().lower()
        if rt not in ("tmux", "structured", "native-pty"):
            rt = "native-pty" if driver == "shell" else "tmux"
        vw = str(item.get("default_view") or ("terminal" if rt == "native-pty" or driver == "shell" else "chat")).strip().lower()
        if vw not in ("chat", "terminal"):
            vw = "terminal" if driver == "shell" else "chat"
        out.append({
            "id": pid,
            "name": name,
            "driver": driver,
            "binary": binary,
            "args": args,
            "env": env,
            "default_runtime": rt,
            "default_view": vw,
            "enabled": bool(item.get("enabled", True)),
            "builtin": bool(item.get("builtin", False)),
        })
    return out


def _config_read() -> dict:
    try:
        with open(CONFIG_FILE, encoding="utf-8") as f:
            d = json.load(f)
    except (OSError, ValueError):
        d = {}
    if not isinstance(d, dict):
        d = {}
    out = {k: str(d.get(k) or "") for k in _CONFIG_KEYS}
    if "agent_profiles" in d and isinstance(d["agent_profiles"], list):
        out["agent_profiles"] = _sanitize_agent_profiles(d["agent_profiles"])
    if "notifications" in d and isinstance(d["notifications"], dict):
        out["notifications"] = notifier_mod.sanitize_notification_config(d["notifications"])
    else:
        out["notifications"] = notifier_mod.default_notification_config()
    if "remote_access" in d and isinstance(d["remote_access"], dict):
        out["remote_access"] = tunnel_mod.sanitize_remote_config(d["remote_access"])
    else:
        out["remote_access"] = tunnel_mod.default_remote_config()
    return out


def _config_set(updates: dict) -> dict:
    global _config_cache
    with _config_mu:
        cfg = _config_load()
        for k in _CONFIG_KEYS:
            if k in updates:
                cfg[k] = str(updates[k] or "").strip()
        if "agent_profiles" in updates:
            cfg["agent_profiles"] = _sanitize_agent_profiles(updates["agent_profiles"])
        if "notifications" in updates:
            cfg["notifications"] = notifier_mod.sanitize_notification_config(updates["notifications"])
        if "remote_access" in updates:
            cfg["remote_access"] = tunnel_mod.sanitize_remote_config(updates["remote_access"])
        os.makedirs(_STATE_HOME, exist_ok=True)
        tmp = f"{CONFIG_FILE}.tmp.{os.getpid()}"
        with open(tmp, "w", encoding="utf-8") as f:
            json.dump(cfg, f)
        os.chmod(tmp, 0o600)        # may hold proxy credentials
        os.replace(tmp, CONFIG_FILE)
        _config_cache = dict(cfg)
    if "sysinfo_gpu" in updates:
        with _sysinfo_lock:
            _sysinfo_cache["data"] = None   # next poll reflects the toggle at once
    if "agent_profiles" in updates:
        try:
            BROKER.publish_capabilities(_capabilities_manifest())
        except Exception:  # noqa: BLE001
            pass
    return cfg


def _apply_upgrade_proxy() -> None:
    """Point cli.py's GitHub calls (latest-check) at the configured proxy, if any. cli reads
    its proxy from the live `_ORIG_PROXY` dict, so overwriting it here is the injection seam —
    no env mutation of this long-running process."""
    cfg = _config_load()
    px = cfg.get("upgrade_proxy") or ""
    if not px:
        return
    npx = cfg.get("no_proxy") or ""
    _cli._ORIG_PROXY = {"http_proxy": px, "https_proxy": px, "HTTP_PROXY": px,
                        "HTTPS_PROXY": px, "no_proxy": npx, "NO_PROXY": npx}


def _proxy_cmd_prefix() -> str:
    """`https_proxy=… http_proxy=… no_proxy=… ` for a `kore upgrade` run on a node, or '' when
    no proxy is configured. shlex-quoted; the node's upgrade then reaches GitHub through it."""
    cfg = _config_load()
    px = cfg.get("upgrade_proxy") or ""
    if not px:
        return ""
    npx = cfg.get("no_proxy") or ""
    return (f"https_proxy={shlex.quote(px)} http_proxy={shlex.quote(px)} "
            f"no_proxy={shlex.quote(npx)} ")
_LABEL_KEY_RE = {
    "node": re.compile(r"^\d{1,3}(?:\.\d{1,3}){3}$"),
    "session": re.compile(r"^\d{1,3}(?:\.\d{1,3}){3}/[A-Za-z0-9_-]{1,64}$"),
}
_LABEL_ICON_RE = re.compile(r"^[a-z]{1,16}$")
_labels_mu = threading.Lock()
# In-memory copy. This board is the only writer, so after the first read memory IS the
# truth — and every roster poll returns labels, so reading the file each time put an NFS
# open() (which can stall for minutes on a shared home) on the dashboard's hottest path.
_labels_cache: dict | None = None


def _labels_load() -> dict:
    """All labels, as a fresh copy (callers may mutate it)."""
    global _labels_cache
    if _labels_cache is None:
        _labels_cache = _labels_read()
    return json.loads(json.dumps(_labels_cache))


def _labels_read() -> dict:
    try:
        with open(LABELS_FILE, encoding="utf-8") as f:
            d = json.load(f)
    except (OSError, ValueError):
        d = {}
    if not isinstance(d, dict):
        d = {}
    return {"nodes": d.get("nodes") if isinstance(d.get("nodes"), dict) else {},
            "sessions": d.get("sessions") if isinstance(d.get("sessions"), dict) else {}}


def _labels_set(kind: str, key: str, name: str, icon: str) -> dict:
    """Set (or, with an empty name and icon, clear) one label. Returns all labels."""
    if kind not in _LABEL_KEY_RE or not _LABEL_KEY_RE[kind].match(key):
        raise ValueError("need kind node|session and a matching key")
    name = name.strip()
    if len(name) > 40 or any(ord(c) < 32 for c in name):
        raise ValueError("name: at most 40 characters, no control characters")
    if icon and not _LABEL_ICON_RE.match(icon):
        raise ValueError("icon: a short lowercase id")
    global _labels_cache
    with _labels_mu:
        labels = _labels_load()
        table = labels["nodes" if kind == "node" else "sessions"]
        if name or icon:
            table[key] = {k: v for k, v in (("name", name), ("icon", icon)) if v}
        else:
            table.pop(key, None)
        os.makedirs(os.path.dirname(LABELS_FILE) or ".", exist_ok=True)
        tmp = f"{LABELS_FILE}.tmp.{os.getpid()}"
        with open(tmp, "w", encoding="utf-8") as f:
            json.dump(labels, f, ensure_ascii=False, indent=1)
        os.replace(tmp, LABELS_FILE)
        _labels_cache = labels
    return json.loads(json.dumps(labels))


# Server -> client reachability, probed when a client registers. Registration only proves
# client -> server; the engine also needs server -> client (POST /exec, GET /tap on the
# agent port), and that direction is the one a firewall usually blocks. Only SUCCESS is
# cached (per node + agent instance), so a heartbeat every ~15s is not a probe every ~15s,
# while a failure is re-checked on every beat and clears as soon as the path is fixed.
_REACH_TTL_S = 60.0
_reach_cache: dict = {}            # node_ip -> (agent_key, checked_at)
_reach_mu = threading.Lock()


def _probe_agent(node_ip: str, agent_url: str, instance: str = "") -> tuple:
    """(reachable, error) for a client agent. A success is cached for _REACH_TTL_S per
    (node, url, agent instance); a failure is never cached."""
    import urllib.request  # noqa: PLC0415
    now = time.time()
    key = f"{agent_url}|{instance}"
    with _reach_mu:
        hit = _reach_cache.get(node_ip)
        if hit and hit[0] == key and now - hit[1] < _REACH_TTL_S:
            return True, ""
    ok, err = False, ""
    try:
        req = urllib.request.Request(agent_url.rstrip("/") + "/ping",
                                     headers={"Authorization": "Bearer " + KORE_AGENT_TOKEN})
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        with opener.open(req, timeout=3) as r:
            ok = r.status == 200
            if not ok:
                err = f"HTTP {r.status}"
    except Exception as exc:  # noqa: BLE001 - reported to the client verbatim
        err = f"{type(exc).__name__}: {exc}"
    with _reach_mu:
        if ok:
            _reach_cache[node_ip] = (key, now)
        else:
            _reach_cache.pop(node_ip, None)
    return ok, err


def _agents_register(node_ip: str, agent_url: str, sessions: list,
                     extra: dict | None = None) -> dict:
    """Merge ONE client's record into KORE_AGENTS_FILE under flock + atomic replace.

    The exclusive lock serializes concurrent registers from different clients, and we
    touch only this node's key, so
    atomic-replace cannot drop another agent's entry. `last_seen` is stamped with the
    BRIDGE clock — on the register path the node clock is untrusted, and TTL pruning
    (done by the readers against their own `now`) only works if the stamp shares that
    clock. Stale entries are never deleted here; readers prune by TTL, which is flap-safe.
    """
    os.makedirs(os.path.dirname(KORE_AGENTS_FILE) or ".", mode=0o700, exist_ok=True)
    rec = {"agent_url": agent_url, "last_seen": time.time(),
           "sessions": [s for s in sessions if isinstance(s, str)], **(extra or {})}
    with open(KORE_AGENTS_FILE + ".lock", "w") as lf:
        fcntl.flock(lf, fcntl.LOCK_EX)
        try:
            data: dict = {}
            try:
                with open(KORE_AGENTS_FILE, encoding="utf-8") as f:
                    data = json.load(f)
                if not isinstance(data, dict):
                    data = {}
            except (OSError, ValueError):
                data = {}
            old = data.get(node_ip)
            # Trust the started_at the agent sent (it knows its own process start, constant
            # within a process and CHANGED on restart — which is how the dashboard confirms a
            # restart). Fall back to the last stored value only if this register omitted it
            # (an older agent that doesn't report it), so the field never regresses to null.
            if rec.get("started_at") is None and isinstance(old, dict) and old.get("started_at") is not None:
                rec["started_at"] = old["started_at"]
            data[node_ip] = rec
            tmp = f"{KORE_AGENTS_FILE}.tmp.{os.getpid()}"
            with open(tmp, "w", encoding="utf-8") as f:
                json.dump(data, f)
                f.flush()
                os.fsync(f.fileno())
            os.replace(tmp, KORE_AGENTS_FILE)
        finally:
            fcntl.flock(lf, fcntl.LOCK_UN)
    return rec

# ROUND7-FIX-3 / C: SSE pane feeds. One open pane = one connection = one handler
# thread that polls on its own; there is no shared fan-out registry, so there is also
# nothing that can outlive a connection and leak. The cap is the whole admission
# control, and it is checked before any stream header goes out so an over-limit client
# gets an ordinary JSON 503 instead of half a stream.
MAX_STREAMS = int(os.environ.get("WB_MAX_STREAMS", "32"))
STREAM_TICK_S = 1.0          # target cadence of one capture
# ROUND9 方案 C②：有人正在往这个 pane 里打字的时候，把这条流的节奏临时提到 ~0.13s。
# 为什么要：1.0s 是「对面自己冒出来的输出」看得见的上界 —— 敲完回车、命令 300ms 后才打印
# 的那几行，要等下一拍才上屏。键本身不靠它（input 的 200 就带着打完之后的那一屏回来），
# 但本地回显猜错/对面自己动起来的那部分要靠它。
# 为什么敢：这条流推的是**行 diff**（ROUND8 阶段1 择的那个口径），一拍没变化就是 0 字节，
# 所以提频的代价是 tmux capture 的次数，不是带宽。停手 3s 之后自己落回 1.0s。
# 怎么知道「正在打字」：复用 _baselines —— 那张表是 input 的回执挂上去的，写路径一个字
# 没动，这里只读。
STREAM_TICK_FAST_S = float(os.environ.get("WB_STREAM_TICK_FAST", "0.13"))
STREAM_FAST_WINDOW_S = float(os.environ.get("WB_STREAM_FAST_WINDOW", "3.0"))
STREAM_PING_S = 15.0         # comment frame so dead connections surface
# A send deadline on the pane-feed socket. Without it, a reader whose receive
# window is full (slow/dead client that never sent FIN/RST) parks wfile.write in
# the kernel forever — _sse_peer_gone can't see it, so the handler thread, its
# queue, and the tap child all hang. Must sit above STREAM_PING_S so a healthy
# slow link is never cut; a tripped write raises socket.timeout (an OSError), which
# the stream loop already catches and turns into normal teardown.
STREAM_WRITE_TIMEOUT_S = float(os.environ.get("WB_STREAM_WRITE_TIMEOUT", "30.0"))
_stream_mu = threading.Lock()
_streams_open = 0


def _log_tap_end(node_ip: str, name: str, reason: str) -> None:
    """A tap ended on its own (not because the viewer let go). The browser gets the
    reason in an `err` frame; this puts it in the board log too, with a time, so a
    terminal that "keeps disconnecting" can be traced after the fact."""
    sys.stderr.write(f"[workbench] {time.strftime('%Y-%m-%d %H:%M:%S')} tap ended "
                     f"{node_ip}/{name}: {reason}\n")
    sys.stderr.flush()


# ============================================================ WebSocket (RFC 6455)
#
# One multiplexed, READ-ONLY output transport for the dashboard. A browser showing N
# terminals at once would otherwise hold N SSE connections, and HTTP/1.1 caps a browser at
# ~6 connections per origin — the 6th tile would starve keystroke POSTs and the page would
# appear to freeze (the server's own WB_MAX_STREAMS cap never even comes into play). One
# WebSocket carries every terminal's byte stream, each frame tagged with a client-chosen
# stream id, so any number of tiles costs ONE connection.
#
# It is READ-ONLY by construction: the only thing a client can ask for is a subscription,
# which spawns a `koreops.py tap` child (`tmux -C attach -r`) — the same read door as
# /api/kore/bytes. Keystrokes, resize and adopt still go through the gated POST path
# (Bearer header + confirm + koreops._validate + audit); nothing on the socket can reach a
# far side. Auth is the WB token in the query string, exactly as on the SSE read feeds (and
# checked in do_GET BEFORE the upgrade). stdlib only: the handshake and framing are
# implemented here rather than adding a dependency.

_WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
WS_MAX_MSG = 1 << 20            # 1 MiB cap on one inbound client message (control JSON is tiny)
# data opcodes: 0x0 continuation, 0x1 text, 0x2 binary; control: 0x8 close, 0x9 ping, 0xA pong
_WS_PING_S = 15.0


def _ws_accept(key: str) -> str:
    """The Sec-WebSocket-Accept value for a client's Sec-WebSocket-Key (RFC 6455 §4.2.2)."""
    return base64.b64encode(hashlib.sha1((key + _WS_GUID).encode()).digest()).decode()


def _ws_build(opcode: int, payload: bytes) -> bytes:
    """One unfragmented server→client frame (never masked, FIN set)."""
    n = len(payload)
    if n < 126:
        head = bytes((0x80 | opcode, n))
    elif n < (1 << 16):
        head = bytes((0x80 | opcode, 126)) + n.to_bytes(2, "big")
    else:
        head = bytes((0x80 | opcode, 127)) + n.to_bytes(8, "big")
    return head + payload


def _ws_read_frame(rfile):
    """Read one RFC 6455 frame from a client. Returns (fin, opcode, payload: bytes), or
    None at EOF / on any protocol violation (the caller then closes).

    Client→server frames MUST be masked (§5.1); an unmasked frame, an over-long frame, or a
    short read all return None rather than risk desyncing the frame stream."""
    h = rfile.read(2)
    if len(h) < 2:
        return None
    b0, b1 = h[0], h[1]
    if b0 & 0x70:                               # RSV1-3 set, no extension negotiated (§5.2)
        return None
    opcode = b0 & 0x0f
    masked = bool(b1 & 0x80)
    ln = b1 & 0x7f
    if not masked:                              # clients must mask; refuse if they don't
        return None
    if opcode >= 0x8 and (not (b0 & 0x80) or ln > 125):
        return None                             # control frames must be FIN=1 and <=125B (§5.5)
    if ln == 126:
        ext = rfile.read(2)
        if len(ext) < 2:
            return None
        ln = int.from_bytes(ext, "big")
    elif ln == 127:
        ext = rfile.read(8)
        if len(ext) < 8:
            return None
        ln = int.from_bytes(ext, "big")
    if ln > WS_MAX_MSG:
        return None
    mask = rfile.read(4)
    if len(mask) < 4:
        return None
    data = rfile.read(ln) if ln else b""
    if len(data) < ln:
        return None
    unmasked = bytes(data[i] ^ mask[i & 3] for i in range(ln))
    return (bool(b0 & 0x80), opcode, unmasked)

# ROUND8: the vendored xterm.js, served from an EXACT-FILENAME map.
#
# Nothing here is a path the caller composes: the request's last segment is looked up as
# a dict key, and the file is opened from `HERE/vendor/xterm/<that key>`. So `..`,
# absolute paths, symlink games and URL-encoded separators all land on the same answer as
# any other unknown name — 404 — without a single normalization rule to get right.
#
# These files are NOT exempt from the token the way /api/health is. A `<script src>` tag
# cannot send an Authorization header, which is the usual reason static assets end up
# open; the page gets around that by injecting the tag with `?token=` at pane-open time
# (see index.html's shell zone), so the board keeps one rule — every GET except liveness
# needs the token — instead of growing an exception.
VENDOR_DIR = os.path.join(HERE, "vendor", "xterm")
VENDOR_FILES = {
    "xterm.js": "text/javascript; charset=utf-8",
    "xterm.css": "text/css; charset=utf-8",
    "addon-fit.js": "text/javascript; charset=utf-8",
    "addon-webgl.js": "text/javascript; charset=utf-8",
    "VENDOR.md": "text/markdown; charset=utf-8",
    "LICENSE-xterm.txt": "text/plain; charset=utf-8",
    "LICENSE-addon-fit.txt": "text/plain; charset=utf-8",
    "LICENSE-addon-webgl.txt": "text/plain; charset=utf-8",
}

# 2026-10-12: 静态文件的进程内缓存 + gzip。之前每个 GET / 都现 open+read 一次 index.html
# （166KB），每个 vendor GET 现读一次 xterm.js（289KB），而且全都带 Cache-Control: no-store
# —— 侧边栏每刷一次就是 456KB 不压缩的明文 + 289KB 的 JS 重新解析，一个字节都不许缓存。
# 缓存按 (mtime, size) 失效，所以「index.html 是每次请求从磁盘读的」这条性质没被改掉：改完
# 文件下一个请求就是新的，不用重启板子（改页面一直靠这条）。
_STATIC_LOCK = threading.Lock()
_STATIC: dict = {}


def _static(path: str):
    """返回 (body, gzip 过的或 b"", etag)。按 mtime+size 失效，整个进程共用一份。"""
    try:
        st = os.stat(path)
    except OSError:
        return None
    key = (st.st_mtime, st.st_size)
    with _STATIC_LOCK:
        hit = _STATIC.get(path)
        if hit and hit[0] == key:
            return hit[1], hit[2], hit[3]
    with open(path, "rb") as f:
        body = f.read()
    # level 6：166KB 的页面压到 ~35KB，花 2-3ms，而且每个文件版本只花这一次。
    gz = gzip.compress(body, 6) if len(body) >= 1400 else b""
    if gz and len(gz) >= len(body):
        gz = b""
    etag = '"%s"' % hashlib.sha256(body).hexdigest()[:32]
    with _STATIC_LOCK:
        _STATIC[path] = (key, body, gz, etag)
    return body, gz, etag


def load_token() -> str:
    """Read the shared token, creating it on first start (0600, owner only)."""
    try:
        with open(TOKEN_FILE, encoding="utf-8") as f:
            tok = f.read().strip()
        if tok:
            return tok
    except FileNotFoundError:
        pass
    tok = secrets.token_urlsafe(32)
    fd = os.open(TOKEN_FILE, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as f:
        f.write(tok + "\n")
    return tok


TOKEN = load_token()


def _ct_eq(a: str, b: str) -> bool:
    """Constant-time compare that tolerates non-ASCII input instead of raising.

    hmac.compare_digest raises TypeError when either str has non-ASCII chars
    (e.g. a mangled ?token= value). Encode to utf-8 bytes first so a bad token
    is simply 'not equal' rather than a 500."""
    try:
        return hmac.compare_digest(a.encode("utf-8"), b.encode("utf-8"))
    except Exception:
        return False


def _load(name: str, path: str):
    spec = importlib.util.spec_from_file_location(name, path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


_TOKEN_IN_URL = re.compile(r"([?&]token=)[^&\s]+")
# Share links carry their token in the PATH (/s/<tok>, /api/share/<tok>/...): same rule.
_SHARE_IN_URL = re.compile(r"(/s/|/api/share/)[A-Za-z0-9_-]+")


def _redact(s: str) -> str:
    """把访问日志里的 `?token=…` 脱敏。

    只读 GET/SSE 合法地把口令放在查询串里（EventSource 设不了请求头，vendor 资源也是
    `<script src>`），于是**每次页面加载、每次 xterm 资源抓取**都会让 BaseHTTPRequestHandler
    把完整口令原样写进日志。日志按 umask 落盘（实测 644）、又被 .gitignore 挡在
    secret-scan.py 的视野外（那个扫描器只看 tracked 文件），所以这份副本既是全世界可读的、
    又是没人在盯的。板子绑 0.0.0.0，这个口令是网络到 POST /api/kore/stop 之间唯一一道门。
    （2026-10-12 review 的 #5。脱敏只管住往后写的那些；已经落盘的那两份日志要靠轮换口令，
    那是 owner 的决定，不在这里做。）"""
    return _SHARE_IN_URL.sub(r"\1<redacted>", _TOKEN_IN_URL.sub(r"\1<redacted>", s))


def _qint(raw, default: int, lo: int, hi: int) -> int:
    """查询参数要整数：取不到/不是数字就用默认值，取到了就夹进 [lo, hi]。

    裸 `int(one("lines","120"))` 对 `lines=abc` 抛 ValueError，被 do_GET 的兜底接住之后
    返回的是一个 500 + traceback —— 一个 trivially 可达的 500（watchdog 会看到）外加一份
    带源码路径的内部结构。夹上下界这件事本来也该做：`lines=99999999` 会让远端 tmux
    capture-pane 去拉一份谁也不看的巨型回看。（2026-10-12 review 的 #7）"""
    try:
        v = int(str(raw).strip())
    except (TypeError, ValueError):
        return default
    return max(lo, min(hi, v))


state_mod = _load("wb_state", os.path.join(HERE, "state.py"))
shares_mod = _load("wb_shares", os.path.join(HERE, "shares.py"))
notifier_mod = _load("wb_notifier", os.path.join(HERE, "notifier.py"))
tunnel_mod = _load("wb_tunnel", os.path.join(HERE, "tunnel.py"))
SHARES = shares_mod.ShareStore(os.path.join(_STATE_HOME, "shares.json"))
EVENT_STORE = EventStore()
NOTIFIER = notifier_mod.NotificationEngine()
TUNNEL = tunnel_mod.RemoteTunnelManager(PORT)
PROVIDER_REGISTRY = create_default_registry()
BROKER = ProjectionBroker()


def _capabilities_manifest() -> dict:
    cfg = _config_load()
    profiles = cfg.get("agent_profiles") if isinstance(cfg.get("agent_profiles"), list) else []
    return PROVIDER_REGISTRY.manifest(profiles=profiles).to_dict()


def _call_supported(fn, *args, **kwargs):
    """Call *fn* forwarding only keyword arguments its signature accepts (or all if **kwargs)."""
    try:
        sig = inspect.signature(fn)
    except (TypeError, ValueError):
        return fn(*args, **kwargs)
    params = sig.parameters
    if any(p.kind == inspect.Parameter.VAR_KEYWORD for p in params.values()):
        return fn(*args, **kwargs)
    filtered = {k: v for k, v in kwargs.items() if k in params}
    return fn(*args, **filtered)


def _trigger_roster_broadcast(*, delay_s: float = 0.0, force: bool = True) -> None:
    """Schedule a non-blocking cluster roster refresh and force-broadcast via BROKER."""
    def _run() -> None:
        if delay_s > 0:
            time.sleep(delay_s)
        try:
            r = _build_roster_snapshot(scan="cluster", force=force)
            if r.get("ok") is not False:
                BROKER.publish_roster(r, force=True)
        except Exception:  # noqa: BLE001
            pass

    threading.Thread(
        target=_run,
        name="wb-roster-bcast",
        daemon=True,
    ).start()


def _chat_agent_fallback(node_ip: str, name: str, op: str, params: dict, *, who: str) -> dict:
    pol = koreops.policy()
    full = koreops._validate_chat_node_session(pol, node_ip, name, write=True)
    res = koreops._agent_call("chat", node_ip, name, {"op": op, **params})
    if isinstance(res, dict):
        return {**res, "node_ip": node_ip, "name": full}
    return {"ok": False, "error": f"invalid response for {op}", "node_ip": node_ip, "name": full}


def _orchestrator_execute(
    command_type: str,
    node_ip: str,
    name: str,
    payload: dict,
    who: str,
) -> dict:
    if command_type == "chat.send":
        return _call_supported(
            koreops.chat_send,
            node_ip,
            name,
            str(payload.get("text") or ""),
            pane=str(payload.get("pane") or ""),
            attachments=payload.get("attachments"),
            model=str(payload.get("model") or ""),
            effort=str(payload.get("effort") or ""),
            runtime_mode=str(payload.get("runtime_mode") or ""),
            interaction_mode=str(payload.get("interaction_mode") or ""),
            service_tier=str(payload.get("service_tier") or ""),
            who=who,
        )
    if command_type == "chat.cancel":
        return _call_supported(
            koreops.chat_cancel,
            node_ip,
            name,
            force=bool(payload.get("force", False)),
            who=who,
        )
    if command_type == "chat.permission":
        return _call_supported(
            koreops.chat_permission,
            node_ip,
            name,
            str(payload.get("request_id") or ""),
            str(payload.get("decision") or "decline"),
            option_id=str(payload.get("option_id") or ""),
            feedback=str(payload.get("feedback") or ""),
            answers=payload.get("answers"),
            pane=str(payload.get("pane") or ""),
            interrupt=payload.get("interrupt"),
            who=who,
        )
    if command_type == "chat.handoff":
        return _call_supported(
            koreops.chat_handoff,
            node_ip,
            name,
            str(payload.get("target_runtime") or "structured"),
            mode=str(payload.get("mode") or "resume"),
            new_name=str(payload.get("new_name") or ""),
            who=who,
        )
    if command_type == "chat.set_mode":
        fn = getattr(koreops, "chat_set_mode", None)
        if callable(fn):
            return _call_supported(
                fn,
                node_ip,
                name,
                runtime_mode=str(payload.get("runtime_mode") or ""),
                interaction_mode=str(payload.get("interaction_mode") or ""),
                who=who,
            )
        return _chat_agent_fallback(node_ip, name, "set_mode", payload, who=who)
    if command_type == "chat.set_model":
        fn = getattr(koreops, "chat_set_model", None)
        if callable(fn):
            return _call_supported(
                fn,
                node_ip,
                name,
                model=str(payload.get("model") or ""),
                effort=str(payload.get("effort") or ""),
                service_tier=str(payload.get("service_tier") or ""),
                who=who,
            )
        return _chat_agent_fallback(node_ip, name, "set_model", payload, who=who)
    if command_type == "chat.compact":
        fn = getattr(koreops, "chat_compact", None)
        if callable(fn):
            return _call_supported(
                fn,
                node_ip,
                name,
                instructions=str(payload.get("instructions") or ""),
                who=who,
            )
        return _chat_agent_fallback(node_ip, name, "compact", payload, who=who)
    if command_type in ("chat.steer", "queue.steer_now"):
        fn = getattr(koreops, "chat_steer", None)
        if callable(fn):
            return _call_supported(
                fn,
                node_ip,
                name,
                str(payload.get("text") or ""),
                interrupt=bool(payload.get("interrupt", False)),
                pane=str(payload.get("pane") or ""),
                who=who,
            )
        if payload.get("interrupt"):
            try:
                _call_supported(koreops.chat_cancel, node_ip, name, who=who)
                time.sleep(0.35)
            except Exception:  # noqa: BLE001
                pass
        return _call_supported(
            koreops.chat_send,
            node_ip,
            name,
            str(payload.get("text") or ""),
            pane=str(payload.get("pane") or ""),
            who=who,
        )
    if command_type == "session.start":
        return koreops.submit("start", node_ip, name, who=who, **payload)
    if command_type == "session.stop":
        return koreops.submit("stop", node_ip, name, who=who, **payload)
    if command_type == "session.adopt":
        return koreops.submit("adopt", node_ip, name, who=who, **payload)
    if command_type == "session.promote":
        return koreops.pty_promote(node_ip, name, who=who)
    raise ValueError(f"unsupported orchestrator effect: {command_type!r}")


ORCHESTRATOR = Orchestrator(
    EVENT_STORE,
    BROKER,
    _orchestrator_execute,
    roster_refresher=lambda: (_trigger_roster_broadcast(delay_s=0.15, force=True) or None),
)


def _build_roster_snapshot(scan: str = "cluster", force: bool = False) -> dict:
    r = koreops.roster(scan, force=force)
    if isinstance(r, dict):
        r.setdefault("prefix", getattr(state_mod.bridge(), "TMUX_PREFIX", "kore-"))
        r.setdefault("version", KORE_VERSION)
        lbls = _labels_load()
        r = {**r, "labels": lbls}
        try:
            cfg = _config_load()
            NOTIFIER.process_roster(
                r,
                cfg.get("notifications") or {},
                base_url=TUNNEL.active_base_url(cfg.get("remote_access") or {}),
                labels=lbls,
            )
        except Exception:  # noqa: BLE001
            pass
    return r if isinstance(r, dict) else {"ok": False, "error": "roster unavailable"}

_SEARCH_SKIP_DIRS = frozenset({
    ".git", "node_modules", ".venv", "venv", "__pycache__", ".pytest_cache",
    ".mypy_cache", ".ruff_cache", "dist", "build", ".next", ".turbo", ".cache",
    ".kore-uploads", "target", ".hg", ".svn",
})


def _ingest_chat_response(node_ip: str, name: str, resp: dict | None) -> dict:
    """Persist normalized events + projection into SQLite, publish projection, and attach queue."""
    if not isinstance(resp, dict) or not resp.get("ok"):
        return resp if isinstance(resp, dict) else {"ok": False}
    try:
        full = koreops.full_name(name)
        meta: dict = {}
        for mk in (
            "binding_source",
            "binding_verified",
            "transcript_bound",
            "permission_mode",
            "runtime_mode",
            "interaction_mode",
            "model",
            "effort",
            "service_tier",
            "context_pct",
        ):
            if mk in resp and resp.get(mk) is not None:
                meta[mk] = resp.get(mk)
        ing = EVENT_STORE.ingest_batch(
            node_ip,
            full,
            resp.get("events") if isinstance(resp.get("events"), list) else [],
            provider=str(resp.get("provider") or ""),
            runtime=str(resp.get("runtime") or ""),
            provider_session_id=str(resp.get("provider_session_id") or ""),
            status=str(resp.get("status") or ""),
            title=str(resp.get("session_title") or ""),
            meta=meta,
        )
        if ing.get("changed"):
            ORCHESTRATOR.publish_projection(node_ip, full)
        out = dict(resp)
        out["store_seq"] = ing["last_seq"]
        out["queue"] = EVENT_STORE.list_queue(node_ip, full)
        return out
    except Exception:  # noqa: BLE001 - durable log must never break live chat reads
        return resp


def _fs_search_files(node_ip: str, root: str, query: str, limit: int = 30) -> dict:
    """Bounded workspace file search for Composer `@file` mentions.

    Always verifies `root` via `koreops.fs_list` first so node-side path sandbox & deny
    rules are never bypassed. On the local host, performs a fast bounded BFS; on remote
    nodes, falls back cleanly to shallow `koreops.fs_list` scanning.
    """
    lim = max(1, min(100, int(limit)))
    q = (query or "").strip().lower()
    # Validate root through koreops path policy first
    root_res = koreops.fs_list(node_ip, root, hidden=False)
    if not root_res.get("ok"):
        return root_res

    clean_root = os.path.normpath(root)
    matches: list[tuple[int, str, dict]] = []

    def _score(rel_path: str, base: str) -> int | None:
        if not q:
            return 20 + rel_path.count("/")
        bl = base.lower()
        rl = rel_path.lower()
        if bl == q:
            return 0
        if bl.startswith(q):
            return 1
        if q in bl:
            return 2
        if q in rl:
            return 3
        # Simple subsequence fuzzy match on relative path
        it = iter(rl)
        if all(ch in it for ch in q):
            return 4
        return None

    br = state_mod.bridge()
    is_local = node_ip == br._local_node_ip()
    if is_local and os.path.isdir(clean_root):
        deadline = time.monotonic() + 1.2
        scanned = 0
        queue_dirs: list[tuple[str, str, int]] = [(clean_root, "", 0)]
        while queue_dirs and scanned < 2500 and time.monotonic() < deadline:
            cur_abs, cur_rel, depth = queue_dirs.pop(0)
            try:
                with os.scandir(cur_abs) as it:
                    for entry in it:
                        scanned += 1
                        if scanned > 2500:
                            break
                        ename = entry.name
                        if ename.startswith(".") and not q.startswith("."):
                            continue
                        try:
                            is_dir = entry.is_dir(follow_symlinks=False)
                        except OSError:
                            continue
                        if is_dir and ename in _SEARCH_SKIP_DIRS:
                            continue
                        rel = f"{cur_rel}/{ename}" if cur_rel else ename
                        sc = _score(rel, ename)
                        if sc is not None:
                            matches.append((
                                sc,
                                rel,
                                {
                                    "path": entry.path,
                                    "rel": rel,
                                    "name": ename,
                                    "kind": "dir" if is_dir else "file",
                                },
                            ))
                        if is_dir and depth < 4:
                            queue_dirs.append((entry.path, rel, depth + 1))
            except OSError:
                continue
    else:
        # Remote node fallback: root listing + top-level subdirectories
        top_entries = root_res.get("entries") or []
        subdirs: list[str] = []
        for e in top_entries:
            if not isinstance(e, dict):
                continue
            ename = str(e.get("name") or "")
            ekind = str(e.get("kind") or "file")
            if not ename or (ename.startswith(".") and not q.startswith(".")):
                continue
            if ekind == "dir" and ename in _SEARCH_SKIP_DIRS:
                continue
            sc = _score(ename, ename)
            full_p = clean_root.rstrip("/") + "/" + ename
            if sc is not None:
                matches.append((sc, ename, {"path": full_p, "rel": ename, "name": ename, "kind": ekind}))
            if ekind == "dir" and len(subdirs) < 12:
                subdirs.append(ename)
        if q and len(matches) < lim:
            for sd in subdirs:
                sub_abs = clean_root.rstrip("/") + "/" + sd
                sr = koreops.fs_list(node_ip, sub_abs, hidden=False)
                if not sr.get("ok"):
                    continue
                for e in (sr.get("entries") or [])[:120]:
                    if not isinstance(e, dict):
                        continue
                    ename = str(e.get("name") or "")
                    ekind = str(e.get("kind") or "file")
                    if not ename or (ekind == "dir" and ename in _SEARCH_SKIP_DIRS):
                        continue
                    rel = f"{sd}/{ename}"
                    sc = _score(rel, ename)
                    if sc is not None:
                        matches.append((
                            sc,
                            rel,
                            {"path": sub_abs + "/" + ename, "rel": rel, "name": ename, "kind": ekind},
                        ))

    # Prefer files over directories on equal score, then shorter paths
    matches.sort(key=lambda item: (item[0], 1 if item[2]["kind"] == "dir" else 0, len(item[1]), item[1]))
    return {"ok": True, "node_ip": node_ip, "root": clean_root, "items": [m[2] for m in matches[:lim]]}


def _background_supervisor_loop() -> None:
    """Background daemon that dispatches pending queued messages when sessions become idle,
    broadcasts live cluster roster projections over WS, and evaluates offline notifications."""
    last_roster_push = 0.0
    last_notify_poll = 0.0
    cursors: dict[str, tuple[int, int, int]] = {}  # session_key -> (offset, inode, after_seq)
    while True:
        time.sleep(1.5)
        # 1) Auto-dispatch server-side queued messages via Orchestrator when target session settles
        try:
            pending_sessions = EVENT_STORE.list_sessions_with_pending_queue()
            active_keys = {skey for skey, _nip, _sname in pending_sessions}
            for stale_key in list(cursors.keys()):
                if stale_key not in active_keys:
                    cursors.pop(stale_key, None)
            for skey, nip, sname in pending_sessions:
                try:
                    cur_off, cur_ino, cur_seq = cursors.get(skey, (0, 0, 0))
                    d = koreops.chat_delta(nip, sname, offset=cur_off, inode=cur_ino, after_seq=cur_seq)
                    if not d.get("ok"):
                        continue
                    evs = d.get("events") or []
                    raw_off = d.get("offset")
                    raw_ino = d.get("inode")
                    new_off = int(raw_off) if raw_off is not None else cur_off
                    new_ino = int(raw_ino) if raw_ino is not None else cur_ino
                    compacted = bool(d.get("compacted"))
                    reset_stream = compacted or (d.get("transcript_bound") is False) or (new_ino != cur_ino)
                    if reset_stream:
                        new_seq = int(evs[-1].get("seq") or 0) if evs else 0
                    elif evs:
                        new_seq = max(cur_seq, int(evs[-1].get("seq") or 0))
                    else:
                        new_seq = cur_seq
                    cursors[skey] = (new_off, new_ino, new_seq)
                    if evs or new_off != cur_off or new_ino != cur_ino or compacted:
                        _ingest_chat_response(nip, sname, d)
                    st = str(d.get("status") or "idle").lower()
                    has_prompt = bool(d.get("prompt_screen"))
                    ORCHESTRATOR.dispatch_next_queued_if_idle(
                        nip, sname, status=st, has_prompt=has_prompt,
                    )
                except Exception:  # noqa: BLE001
                    continue
        except Exception:  # noqa: BLE001
            pass

        now = time.monotonic()
        # 2) Push-first cluster roster projection broadcast for all connected WS clients
        if BROKER.subscriber_count > 0 and (now - last_roster_push >= 3.0):
            last_roster_push = now
            try:
                r = _build_roster_snapshot(scan="cluster", force=False)
                if r.get("ok") is not False:
                    BROKER.publish_roster(r)
            except Exception:  # noqa: BLE001
                pass

        # 3) Server-side notification watcher (runs every 6s even when zero browsers are connected)
        if BROKER.subscriber_count == 0 and (now - last_notify_poll >= 6.0):
            last_notify_poll = now
            try:
                cfg = _config_load()
                ncfg = cfg.get("notifications") or {}
                if ncfg.get("enabled") and ncfg.get("channels"):
                    _build_roster_snapshot(scan="registry", force=False)
            except Exception:  # noqa: BLE001
                pass
# job id -> the message a share sent, so /job can cut the reply out of the screen (koreops
# deliberately keeps message text out of job records). Bounded; oldest dropped first.
_SHARE_MSGS: dict[str, str] = {}
koreops = _load("wb_koreops", KORE_OPS_PATH)
# One bridge instance for the whole process: its per-session locks live in module
# globals, and two copies would let two concurrent sends interleave keystrokes.
koreops.use_bridge(state_mod.bridge())
# cli.py holds the proxy/token-aware "latest release tag" lookup (git ls-remote + HTTP
# fallback). Load it BY PATH like koreops — this file runs as a script, so `kore.cli` isn't
# importable from a clone/install.sh layout. Reused by _latest_release() below, never
# duplicated. Importing it only sets constants (no side effects at module scope).
_cli = _load("wb_cli", os.path.join(os.path.dirname(HERE), "cli.py"))

_state_lock = threading.Lock()

# "newest release on the remote", cached so the browser's 检查更新 button can't hammer GitHub.
# Success is cached for KORE_LATEST_TTL; a failure (common on an intranet node whose proxy env
# was stripped) is cached briefly so a transient miss retries soon. `force` bypasses the cache.
LATEST_TTL = float(os.environ.get("KORE_LATEST_TTL", "3600"))
_latest_cache: dict = {"at": 0.0, "ttl": 0.0, "data": None}
_latest_lock = threading.Lock()


def _latest_release(force: bool = False) -> dict:
    now = time.time()
    with _latest_lock:
        c = _latest_cache
        if not force and c["data"] is not None and now - c["at"] < c["ttl"]:
            return c["data"]
    try:
        _apply_upgrade_proxy()          # point cli at the configured proxy, if any
        tok = _cli._gh_token()
        latest, err = _cli._latest_tag(tok)
        source = "git"
        if not latest:
            latest, err2 = _cli._latest_tag_http()
            source = "http"
            err = (f"{err}; {err2}" if err else err2) if not latest else ""
    except Exception as exc:  # noqa: BLE001 - a check must never 500 the dashboard
        latest, err, source = "", str(exc), ""
    if latest:
        try:
            outdated = bool(_cli._is_semver(KORE_VERSION) and _cli._is_semver(latest)
                            and _cli._vtuple(latest) > _cli._vtuple(KORE_VERSION))
        except Exception:  # noqa: BLE001
            outdated = False
        data = {"ok": True, "current": KORE_VERSION, "latest": latest,
                "outdated": outdated, "source": source}
    else:
        data = {"ok": False, "current": KORE_VERSION, "latest": "", "outdated": False,
                "error": err or "could not reach the release feed"}
    with _latest_lock:
        _latest_cache.update(at=now, ttl=(LATEST_TTL if data["ok"] else 60.0), data=data)
    return data


# Per-node system metrics (load / cpu / mem / disk / gpu) for the overview. Its own short TTL,
# independent of the 120s cluster roster — metrics move faster and shouldn't force a full
# rescan. Collected by fanning node_system_metrics() across live nodes (each a bounded sh()).
SYSINFO_TTL = float(os.environ.get("KORE_SYSINFO_TTL", "8"))
_sysinfo_cache: dict = {"at": 0.0, "data": None}
_sysinfo_lock = threading.Lock()


def _sysinfo(force: bool = False) -> dict:
    now = time.time()
    with _sysinfo_lock:
        c = _sysinfo_cache
        if not force and c["data"] is not None and now - c["at"] < SYSINFO_TTL:
            return c["data"]
    eng = state_mod.bridge()
    ips = list(eng.alive_ips())
    gpu = _config_load().get("sysinfo_gpu") == "1"
    nodes: dict = {}
    if ips:
        with concurrent.futures.ThreadPoolExecutor(max_workers=min(8, len(ips))) as ex:
            futs = {ip: ex.submit(eng.node_system_metrics, ip, gpu) for ip in ips}
            for ip, fut in futs.items():
                try:
                    nodes[ip] = fut.result(timeout=16)
                except Exception:  # noqa: BLE001 - one slow node yields {}, never a 500
                    nodes[ip] = {}
    data = {"ok": True, "at": now, "nodes": nodes}
    with _sysinfo_lock:
        _sysinfo_cache.update(at=now, data=data)
    return data


def _common_prefix(a: list[str], b: list[str]) -> int:
    """How many leading lines the two captures agree on, byte for byte.

    This single number is the whole diff protocol. A pane running Claude Code is not
    an append-only log: `capture-pane -p -S -400` returns 400 lines of scrollback plus
    a current screen that is redrawn in place, so "what changed" is almost always a
    suffix — new history appended (prefix = all of the old lines), or the bottom screen
    repainted (prefix = everything above it). Sending `from` = this number plus the
    lines after it covers append, repaint and full resend with one frame shape, which
    leaves the client with exactly one splice to get right instead of three.
    """
    n = min(len(a), len(b))
    i = 0
    while i < n and a[i] == b[i]:
        i += 1
    return i


def _screen_scroll(prev: list[str], cur: list[str]) -> int:
    """对面这一屏相对上一屏向上滚了几行（算不出来就是 0）。

    ROUND8 阶段3 的「滚动回看」卡在一件事上：`rows` 帧只在**绝对行号**上重画当屏，它永远
    不 APPEND，所以 xterm 自己的 scrollback 从开 pane 那一帧之后就不再生长 —— 对面滚掉的
    行谁都看不见了，往上滚只看到开 pane 那一刻的历史，和当屏之间断一截。xterm 的
    scrollback 只能从底部长（一行被顶出屏幕才进历史），所以客户端必须真的滚 k 行，而 k
    只有服务端拿两屏一比才知道。

    判法：上一屏去掉头 k 行，和这一屏的头 rows-k 行比，**几乎**逐行相同（连 SGR 转义码一起
    比），其中至少 2 行是非空行对上的；允许重叠区里有少数几行对不上（≤ 1/8，至少 1 行），
    因为滚动和新内容是同一拍发生的。几个 k 都站得住就取对上行数最多的那个，平手取小的。
    k 封顶在半屏：k 越大重叠区越小、证据越薄 —— 实测（ref/round8/stage3-gate.py 的 C 段，
    拿 tmux 自己的 `#{history_size}` 当独立凭据）抓到一帧判了 k=26，重叠只剩 4 行，而那一
    拍对面的 history 一行都没涨：它根本没滚，是整屏重画撞上了「屏幕末尾几行恰好对上」。
    一拍（1s）滚过半屏的 pane，那叫重画，不叫滚动；宁可漏判（回看里少几行，看的人看到
    一截断口）也不许瞎判（回看里多出几十行从没被顶出去过的内容）。
    不用 tmux 的 `#{history_size}` 差值当判据：history 撞到 history-limit 之后就不再涨，而
    屏还在滚 —— 那个差值正好在长跑的 pane 上失效（当凭据可以，当判据不行）。

    误判是安全的，这是这个启发式敢用的理由：客户端滚完 k 行之后的屏恰好是
    `prev[k:] + k 个空行`，而 dirty 是拿**同一个**位移后的基线算出来的，所以「滚 k 行 +
    补 dirty」的结果逐字节等于 cur，和 k 猜得对不对无关。猜错只是让 scrollback 多收/少收
    几行，屏上看不出来；猜对了反而连 dirty 都变小（整屏滚动时从「几乎每行都变了」缩成
    「只有新进来的那几行变了」）。
    """

    n = len(prev)
    if n < 3 or len(cur) != n or prev == cur:
        return 0
    best_k, best_m = 0, 0
    # 半屏封顶：见 docstring —— 重叠区不许薄过半屏，否则「对上了」几个字就不值钱了。
    for k in range(1, n // 2 + 1):
        tail, head = prev[k:], cur[:n - k]
        m = nb = 0
        for a, b in zip(tail, head):
            if a == b:
                m += 1
                nb += 1 if a.strip() else 0
        # 至少两行**非空**行对上：空行和空行当然对得上，半屏空白的 pane 在任何位移下都
        # 「匹配」，那种匹配什么都没说明。
        if nb < 2:
            continue
        # 允许少数几行对不上。必须允许：滚动和新内容是同一拍发生的 —— 对面把一行打进
        # 屏幕最后那个本来是空的行，再滚一行，于是「上一屏往上挪 k 行」和这一屏在重叠区
        # 的末尾差一两行。要求逐行全等的那一版在真 pane 上每一拍都返回 0（实测：一屏 30
        # 行里只差 1 行，位移 k=2 被判不成立，于是 scrollback 从开 pane 之后再没长过）。
        # 容错是安全的，理由和整个启发式的理由是同一个：dirty 是拿**位移之后**的基线算
        # 出来的，对不上的那几行一定在 dirty 里，客户端铺完还是逐字节等于 cur。
        if m < len(tail) - max(1, len(tail) // 8):
            continue
        if m > best_m:
            best_k, best_m = k, m
    return best_k



_baseline_mu = threading.Lock()
_baselines: dict[tuple[str, str], dict] = {}


def _term_baseline_put(node_ip: str, name: str, res: dict) -> None:
    """挂出「浏览器已经看到的那一屏是这个，时间戳是这个」。

    阶段2 的回显（input 的 200 带着这批键打完之后的那一屏，客户端当 rows 帧铺上去）和
    `_sse_stream` 用的是两份互不知情的基线：SSE 线拿**它自己上一拍**的屏作底，客户端屏上
    却已经是回显那一屏了。阶段2 只差在「某一行被回显改过、下一拍又恰好改回去」这种瞬态
    上，看不出来。阶段3 的 scroll 不行：位移是拿基线算的，基线错一次，屏就歪着留在那儿，
    要等下一个 full 帧才回得来。

    所以把回执屏挂出来，让那条 SSE 线下一拍把它当基线（新旧由 `_term_baseline_get` 按
    时间戳判，和客户端 `paneSeenAt` 那套仲裁同一个钟、同一个进程）。这是个**纯提示**：
    丢了、过期了、没人来取，都只退化成阶段2 的行为，不会让任何一帧变得不合法。
    """
    at, rows_n = res.get("fetched_at"), int(res.get("rows") or 0)
    if not res.get("ok") or not at or rows_n < 1:
        return
    srows = (str(res.get("output") or "").split("\n") + [""] * rows_n)[:rows_n]
    rec = {"at": float(at), "rows": srows, "geom": (res.get("cols"), rows_n),
           # put_at 是**本机**墙钟（at 是对面 reader 进程盖的章）。_stream_tick 判「刚才
           # 有没有人打字」只能用本机钟：跨节点的 at 带着时钟偏差，拿它减 time.time() 会
           # 把提频窗口算成永远开着或者永远关着。
           "put_at": time.time(),
           "stamp": (res.get("cursor_x"), res.get("cursor_y"),
                     res.get("cursor_vis"), res.get("state"))}
    now = time.time()
    with _baseline_mu:
        _baselines[(node_ip, koreops.full_name(name))] = rec
        for key in [k for k, v in _baselines.items() if now - v["at"] > 120]:
            _baselines.pop(key, None)


def _term_baseline_get(node_ip: str, name: str, after: float) -> dict | None:
    """那一屏比这条流自己发出去的最后一帧更新吗？是就拿走当基线，不是就 None。"""
    with _baseline_mu:
        rec = _baselines.get((node_ip, koreops.full_name(name)))
    return rec if rec and rec["at"] > after else None


def _stream_tick(node_ip: str, name: str) -> float:
    """这条流下一拍该隔多久：有人刚往这个 pane 里打过字就提频，停手就落回去。

    判据是 `_baselines` 里那条记录的 `put_at` —— 它只在同步写（input / ROUND9 的 resize）
    的回执落地时才被写一次，所以「最近 STREAM_FAST_WINDOW_S 秒内有过一次成功的 input 或
    resize」就是「有人正在动这个 pane」。两者都该提频：一个是打字，一个是刚把对面调成新
    的几何、整屏正在重画。
    只读这张表：写路径（`do_POST` / `_bearer_ok` / `koreops.input_keys`）一个字节没动，
    而且取不到记录、取到的是旧的、表被清过，都只退化成原来的 1.0s。
    """
    with _baseline_mu:
        rec = _baselines.get((node_ip, koreops.full_name(name)))
    put_at = float((rec or {}).get("put_at") or 0)
    if put_at and time.time() - put_at < STREAM_FAST_WINDOW_S:
        return STREAM_TICK_FAST_S
    return STREAM_TICK_S


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt: str, *args) -> None:  # noqa: A003
        sys.stderr.write("[workbench] %s\n" % _redact(fmt % args))

    def _bearer_ok(self) -> bool:
        """Header-only check. This is the sole gate on every write."""
        header = self.headers.get("Authorization", "")
        return header.startswith("Bearer ") and _ct_eq(header[7:].strip(), TOKEN)

    def _authorized(self, query: str) -> bool:
        """Reads: Bearer header, else ?token=. Constant-time either way."""
        if self._bearer_ok():
            return True
        return any(_ct_eq(s, TOKEN) for s in parse_qs(query).get("token", []))

    def _accepts_gzip(self) -> bool:
        return "gzip" in (self.headers.get("Accept-Encoding") or "").lower()

    def _send(self, code: int, body: bytes, ctype: str, cache: str = "no-store",
              etag: str = "", gz: bytes = b"", headers: dict | None = None) -> None:
        # 2026-10-12: 加了 gzip 协商。页面 166KB、xterm.js 289KB，原来全是不压缩明文。
        # gz 参数给静态文件走预压好的那份（每个文件版本只压一次）；动态 JSON 现压，
        # level 5 是 CPU 和体积的折中。
        # SSE 不走这条路（它用 _sse_open），所以不存在「压了的流推不出去」那种事。
        if not gz and len(body) >= 1400 and self._accepts_gzip() and (
                ctype.startswith(("text/", "application/json", "image/svg"))
                or "javascript" in ctype):
            cand = gzip.compress(body, 5)
            if len(cand) < len(body):
                gz = cand
        use_gz = bool(gz) and self._accepts_gzip()
        out = gz if use_gz else body
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        if use_gz:
            self.send_header("Content-Encoding", "gzip")
            self.send_header("Vary", "Accept-Encoding")
        self.send_header("Content-Length", str(len(out)))
        self.send_header("Cache-Control", cache)
        if etag:
            self.send_header("ETag", etag)
        for k, v in (headers or {}).items():
            self.send_header(k, v)
        # 2026-10-12: when we've decided to drop the socket (e.g. an over-cap
        # body left unread bytes behind), say so. Without this a keep-alive
        # client assumes reuse and desyncs on its next request against a socket
        # we've already closed. http.server does not emit this on its own.
        if self.close_connection:
            self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(out)

    def _send_static(
        self,
        path: str,
        ctype: str,
        cache: str,
        extra_headers: dict[str, str] | None = None,
    ) -> None:
        """静态文件：进程内缓存 + 预压好的 gzip + ETag/If-None-Match 的 304。"""
        got = _static(path)
        if got is None:
            self._send(404, b'{"error":"not found"}', "application/json")
            return
        body, gz, etag = got
        hdrs = dict(PAGE_HEADERS) if ctype.startswith("text/html") else {}
        if extra_headers:
            hdrs.update(extra_headers)
        if etag and etag in (self.headers.get("If-None-Match") or ""):
            # 304 不带 body，也就不需要 Content-Length/Content-Encoding。
            self.send_response(304)
            self.send_header("ETag", etag)
            self.send_header("Cache-Control", cache)
            self.end_headers()
            return
        self._send(200, body, ctype, cache=cache, etag=etag, gz=gz, headers=hdrs or None)

    def _json(self, code: int, obj) -> None:
        self._send(code, json.dumps(obj, ensure_ascii=False).encode(),
                   "application/json; charset=utf-8")

    def _read_body(self) -> bytes:
        """Read the body, capped at MAX_BODY+1 so do_POST can detect overflow.

        An over-cap body cannot be fully read without either draining
        attacker-controlled volume (a DoS surface) or leaving leftover bytes in
        the socket, which would desync the next request on a keep-alive
        connection. So when Content-Length declares an over-cap body, mark the
        connection to close: the leftover bytes die with the connection instead
        of being parsed as the next request."""
        try:
            n = int(self.headers.get("Content-Length") or 0)
        except ValueError:
            n = 0
        if n <= 0:
            return b""
        if n > MAX_BODY:
            self.close_connection = True
        return self.rfile.read(min(n, MAX_BODY + 1))

    # ------------------------------------------------------------------ GET

    def _get_api(self, path: str, q: dict[str, list[str]]) -> bool:
        one = lambda k, d="": (q.get(k) or [d])[0]  # noqa: E731
        if path == "/api/state":
            # Lean kore-only snapshot: the effective write policy + the live kore roster +
            # how many pane feeds are open. Serialized so concurrent browser polls collapse
            # into one roster refresh instead of each paying its own node round trips.
            with _state_lock:
                roster = koreops.roster(one("scan", "registry"), force=one("force") == "1")
            with _stream_mu:
                streams = {"open": _streams_open, "max": MAX_STREAMS}
            prefix = getattr(state_mod.bridge(), "TMUX_PREFIX", "kore-")
            self._json(200, {"ok": True, "policy": koreops.policy(),
                             "roster": roster, "streams": streams, "prefix": prefix,
                             "version": KORE_VERSION, "labels": _labels_load()})
        elif path == "/api/kore/wview-ticket":
            # The browser window's proxy credential (wview-only, expiring). Read-gated like
            # every GET; see _wview_ticket for why it is not the board token.
            t = _wview_ticket()
            self._json(200, {"ok": True, "ticket": t, "exp": int(t.split(".")[1])})
        elif path == "/api/kore/ports":
            self._json(200, {"ok": True, "ports": _list_local_listening_ports()})
        elif path == "/api/kore/policy":
            self._json(200, {"ok": True, "policy": koreops.policy()})
        elif path == "/api/kore/roster":
            r = _build_roster_snapshot(scan=one("scan", "registry"), force=one("force") == "1")
            if one("force") == "1" and r.get("ok") is not False:
                BROKER.publish_roster(r, force=True)
            self._json(200, r)
        elif path == "/api/kore/unmanaged":
            # tmux sessions on one node WITHOUT the prefix — the "add an existing session"
            # picker. Read-only; adopting one is the `adopt` write (POST /api/kore/adopt).
            try:
                self._json(200, koreops.unmanaged(one("node_ip")))
            except koreops.KoreOpsError as exc:
                self._json(403, {"ok": False, "refused": str(exc)})
        elif path in ("/api/kore/fs/roots", "/api/kore/fs/list", "/api/kore/fs/read",
                      "/api/kore/fs/readb", "/api/kore/fs/search"):
            # File-browser window, READ side. All path policy is enforced on the node by
            # koreops' fixed script. Policy refusals -> KoreOpsError -> 403; not-found /
            # not-a-dir / permission -> 200 {"ok": false, "error"}. `readb` is the byte-range
            # read (image preview + download); the browser loops on offset to pull any size.
            op = path.rsplit("/", 1)[1]
            try:
                if op == "roots":
                    r = koreops.fs_roots(one("node_ip"), cwd_pick=one("cwd") == "1")
                elif op == "list":
                    r = koreops.fs_list(one("node_ip"), one("path"), hidden=one("hidden") == "1",
                                        cwd_pick=one("cwd") == "1")
                elif op == "search":
                    r = _fs_search_files(
                        one("node_ip"),
                        one("root") or one("path"),
                        one("q"),
                        limit=_qint(one("limit"), 30, 1, 100),
                    )
                elif op == "readb":
                    r = koreops.fs_readb(one("node_ip"), one("path"),
                                         offset=_qint(one("offset"), 0, 0, 1 << 40),
                                         length=_qint(one("len"), 0, 0, 1_048_576))
                else:
                    tail = one("tail")
                    r = koreops.fs_read(one("node_ip"), one("path"),
                                        tail=_qint(tail, 0, 0, 1_000_000) if tail != "" else None)
                self._json(200, r)
            except koreops.KoreOpsError as exc:
                self._json(403, {"ok": False, "refused": str(exc)})
        elif path in ("/api/kore/chat/history", "/api/kore/chat/delta", "/api/kore/chat/subagent",
                      "/api/kore/chat/capabilities", "/api/kore/chat/queue", "/api/kore/chat/models"):
            # Unified Chat API reads — guarded by WB token (NEVER reachable from /api/share/),
            # isolated in koreops' read-agent child so NFS home mounts never stall the board.
            try:
                if path == "/api/kore/chat/capabilities":
                    r = koreops.chat_capabilities(one("node_ip"))
                elif path == "/api/kore/chat/models":
                    nip = one("ip") or one("node_ip")
                    nm = one("name")
                    fn = getattr(koreops, "chat_models", None)
                    if callable(fn):
                        r = _call_supported(fn, nip, nm)
                    else:
                        got = koreops._read_call(
                            "chat",
                            {"node_ip": nip, "name": nm, "op": "chat_models", "params": {}},
                        )
                        if got.get("ok") and isinstance(got.get("data"), dict):
                            r = got["data"]
                        else:
                            # Graceful fallback to provider registry defaults
                            manifest = _capabilities_manifest()
                            r = {
                                "ok": True,
                                "node_ip": nip,
                                "name": koreops.full_name(nm) if nm else "",
                                "models": [],
                                "providers": {
                                    pid: list(p.get("default_models") or [])
                                    for pid, p in (manifest.get("providers") or {}).items()
                                },
                            }
                elif path == "/api/kore/chat/queue":
                    nip = one("node_ip") or one("ip")
                    nm = koreops.full_name(one("name"))
                    r = {"ok": True, "items": EVENT_STORE.list_queue(nip, nm)}
                elif path == "/api/kore/chat/history":
                    bo_raw = one("before_offset", "")
                    bo = _qint(bo_raw, 0, 0, 10_000_000_000) if bo_raw != "" else None
                    r = koreops.chat_history(
                        one("node_ip"), one("name"),
                        limit=_qint(one("limit"), 80, 1, 500),
                        before_offset=bo,
                        pane=one("pane", ""),
                    )
                    r = _ingest_chat_response(one("node_ip"), one("name"), r)
                elif path == "/api/kore/chat/subagent":
                    bo_raw = one("before_offset", "")
                    bo = _qint(bo_raw, 0, 0, 10_000_000_000) if bo_raw != "" else None
                    r = koreops.chat_subagent_history(
                        one("node_ip"), one("name"), one("agent_id", ""),
                        limit=_qint(one("limit"), 80, 1, 500),
                        before_offset=bo,
                        pane=one("pane", ""),
                    )
                else:
                    r = koreops.chat_delta(
                        one("node_ip"), one("name"),
                        offset=_qint(one("offset"), 0, 0, 10_000_000_000),
                        inode=_qint(one("inode"), 0, 0, 10_000_000_000_000),
                        after_seq=_qint(one("after_seq"), 0, 0, 10_000_000_000),
                        pane=one("pane", ""),
                    )
                    r = _ingest_chat_response(one("node_ip"), one("name"), r)
                self._json(200, r)
            except koreops.KoreOpsError as exc:
                self._json(403, {"ok": False, "refused": str(exc)})
        elif path == "/api/kore/events":
            nip = one("node_ip")
            nm = koreops.full_name(one("name"))
            r = EVENT_STORE.read_events(
                nip, nm,
                after_seq=_qint(one("after_seq"), 0, 0, 10_000_000_000),
                limit=_qint(one("limit"), 100, 1, 500),
                provider_session_id=one("provider_session_id", ""),
            )
            self._json(200, r)
        elif path == "/api/kore/projections":
            self._json(200, {
                "ok": True,
                "protocol_version": PROTOCOL_VERSION,
                "broker_seq": BROKER.current_seq,
                "projections": EVENT_STORE.list_projections(limit=_qint(one("limit"), 200, 1, 1000)),
                "stats": EVENT_STORE.stats(),
            })
        elif path == "/api/kore/capabilities":
            self._json(200, {"ok": True, **_capabilities_manifest()})
        elif path == "/api/kore/commands":
            skey = one("session_key", "")
            if not skey:
                nip = one("node_ip") or one("ip")
                nm = one("name")
                if nip and nm:
                    skey = f"{nip}/{koreops.full_name(nm)}"
            self._json(200, {
                "ok": True,
                "commands": EVENT_STORE.list_commands(
                    session_key=skey,
                    limit=_qint(one("limit"), 50, 1, 200),
                ),
            })
        elif path == "/api/kore/notify/history":
            cfg = _config_load()
            self._json(200, {
                "ok": True,
                "history": NOTIFIER.history(),
                "config": cfg.get("notifications") or notifier_mod.default_notification_config(),
            })
        elif path == "/api/kore/remote/status":
            cfg = _config_load()
            self._json(200, TUNNEL.status(cfg.get("remote_access") or {}))
        elif path in ("/api/kore/read", "/api/kore/status"):
            verb = path.rsplit("/", 1)[1]
            kw = {"lines": _qint(one("lines"), 120, 1, 5000),
                  # ROUND8: same read verb, ANSI left in (capture-pane -e) plus the
                  # geometry and cursor the emulator needs. Here so the exact payload the
                  # stream pushes can be fetched once, by hand, with curl — a frame shape
                  # you can only see by holding an SSE connection open is a frame shape
                  # nobody checks.
                  "ansi": one("ansi", "") in ("1", "true", "yes"),
                  "screen": one("screen", "") in ("1", "true", "yes"),
                  "window": one("window"), "pane": one("pane")} \
                if verb == "read" else {}
            self._json(200, koreops.read_verb(verb, one("node_ip"), one("name"),
                                            who=self._who(), **kw))
        elif path == "/api/kore/windows":
            # Read-only: the tmux windows of one session, for the window switcher. Same
            # node_ip + name addressing as /api/kore/read; no `session=` vocabulary.
            self._json(200, koreops.list_windows(one("node_ip"), one("name")))
        elif path == "/api/kore/panes":
            # Read-only: the panes of one tmux window (node_ip + name + window).
            self._json(200, koreops.list_panes(one("node_ip"), one("name"), one("window")))
        elif path == "/api/kore/streams":
            # Observability for the cap, and the only way a test can prove a feed was
            # released rather than merely stopped being watched: open a pane -> 1,
            # close it -> 0. Read-only, and `POST /api/kore/streams` is a 404 because
            # "streams" is not in koreops.WRITE_VERBS.
            with _stream_mu:
                self._json(200, {"ok": True, "open": _streams_open, "max": MAX_STREAMS})
        elif path == "/api/kore/stream":
            # Deliberately node_ip + name, NOT ?session=. The pane this streams is
            # addressed exactly the way /api/kore/read addresses it — same two
            # parameters, same koreops.read_verb() call — so the three structural
            # assertions that say the control half's /api/kore/ URLs never carry a
            # `session` parameter (that is the observe half's vocabulary) keep holding
            # without a word of rewording.
            self._sse_stream(one("node_ip"), one("name"),
                             _qint(one("lines"), 400, 1, 5000), one("mode", "lines"),
                             one("window") or None, one("pane") or None)
        elif path == "/api/kore/bytes":
            # ROUND10: the same pane, addressed the same two ways (node_ip + name, never
            # ?session=), streamed as bytes instead of as screens. A separate path rather
            # than a third `mode=` on /api/kore/stream because nothing is shared: no capture,
            # no diff, no tick, no baseline table — one `koreops.py tap` child and a relay.
            self._sse_bytes(one("node_ip"), one("name"), one("window"), one("pane"))
        elif path == "/api/agents":
            # Read-only observability for the client-agent registry: which clients the
            # engine currently believes are reachable, pruned by TTL so the dashboard sees
            # the same live set the engine routes to. Guarded by the WB token (it is a read
            # of bridge state), NOT the agent token.
            eng = state_mod.bridge()
            prune = getattr(eng, "agents_prune", None)
            self._json(200, {"ok": True, "agents": prune() if prune else {}})
        elif path == "/api/kore/latest":
            # Installed build vs. newest release on the remote, for the dashboard's 检查更新 /
            # 升级 affordance. TTL-cached so the button can't hammer GitHub; ?force=1 re-checks.
            # Never 500s — an unreachable feed returns {ok:false, error}.
            self._json(200, _latest_release(force=one("force") == "1"))
        elif path == "/api/kore/shares":
            # This session's live share links (owner view; never includes tokens).
            self._json(200, {"ok": True, "shares": SHARES.list(one("node_ip"), koreops.full_name(one("name")))})
        elif path == "/api/kore/config":
            # Platform settings the user edits in the dashboard (upgrade proxy, sysinfo_gpu).
            self._json(200, {"ok": True, "config": _config_load()})
        elif path == "/api/kore/sysinfo":
            # Per-node load / cpu / mem / disk (+ gpu if `sysinfo_gpu`) for the overview. Short-TTL cached;
            # ?force=1 recollects. Never 500s — an unreachable node is just {}.
            self._json(200, _sysinfo(force=one("force") == "1"))
        elif path == "/api/join":
            # Everything the "add a machine" panel needs: the install one-liner, the exact
            # `kore client` line, and how each joined client is doing. Guarded by the WB
            # token like every other read. It reveals the agent token, which is no
            # escalation for a WB-token holder: that token already drives every pane.
            eng = state_mod.bridge()
            ip = eng._local_node_ip()
            server = f"{ip}:{PORT}"
            ttl = float(getattr(eng, "KORE_AGENT_TTL", 45))
            now = time.time()
            clients = []
            for nip, rec in sorted((eng.agents_load() or {}).items()):
                if not isinstance(rec, dict):
                    continue
                age = now - float(rec.get("last_seen", 0) or 0)
                clients.append({"node_ip": nip, "hostname": rec.get("hostname", ""),
                                "agent_url": rec.get("agent_url", ""),
                                "last_seen_s": round(age), "online": age <= ttl,
                                "reachable": rec.get("reachable"),
                                "reach_error": rec.get("reach_error", ""),
                                "sessions": len(rec.get("sessions") or [])})
            cmd = (f"kore client --server {server} --token {KORE_AGENT_TOKEN}"
                   if KORE_AGENT_TOKEN else "")
            self._json(200, {"ok": True, "server": server, "self_node": ip,
                             "install": f"curl -fsSL {INSTALL_URL} | sh",
                             "command": cmd, "enabled": bool(KORE_AGENT_TOKEN),
                             "agent_port": 8199, "ttl_s": int(ttl), "clients": clients})
        elif path == "/api/kore/jobs":
            self._json(200, {"ok": True, "jobs": koreops.jobs(_qint(one("limit"), 30, 1, 500))})
        elif path == "/api/kore/job":
            j = koreops.job(one("id"))
            self._json(200 if j else 404, j or {"ok": False, "error": "no such job"})
        else:
            return False
        return True

    def _sse_open(self) -> None:
        """Headers for a stream, which is why this cannot go through _send().

        _send() always writes a Content-Length, and a stream has no length yet. Under
        HTTP/1.1 the alternatives are chunked framing or close-delimited framing;
        close-delimited is chosen because `Connection: close` + close_connection=True
        is two lines of truth, while hand-rolled chunk headers are a second framing
        implementation to keep correct for no gain on a localhost board.
        """
        self.close_connection = True
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream; charset=utf-8")
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Accel-Buffering", "no")   # no proxy may buffer a live feed
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.flush()

    def _sse_frame(self, event: str, obj) -> None:
        body = json.dumps(obj, ensure_ascii=False)
        self.wfile.write(f"event: {event}\ndata: {body}\n\n".encode())
        self.wfile.flush()

    def _sse_peer_gone(self) -> bool:
        """Has the viewer closed the pane?

        Without this the answer only arrives the next time we try to WRITE, and a quiet
        pane writes nothing between 15s heartbeats — so `/api/kore/streams` would still
        report the feed open long after the browser let go, and "closing the pane
        releases the feed" would be true but unobservable. An SSE client never sends a
        second byte, so a socket that has become readable can only be EOF; MSG_PEEK
        asks without consuming anything.
        """
        try:
            if not select.select([self.connection], [], [], 0)[0]:
                return False
            return self.connection.recv(1, socket.MSG_PEEK) == b""
        except OSError:
            return True

    def _sse_stream(self, node_ip: str, name: str, lines: int, mode: str = "lines", window: int | None = None, pane: int | None = None) -> None:
        """One open pane: capture, diff against what this client has already been sent,
        push only the difference, repeat ~1s.

        Two frame shapes, chosen by `mode`, because there are two clients:

          * `lines` (default) — the ROUND7 protocol: `{from, lines, total, state}` over
            ANSI-STRIPPED text, spliced into a `<pre>`. Still the fallback path, and still
            what a browser without xterm.js gets.
          * `term` — ROUND8: text with the escape codes LEFT IN, for `term.write()`.
            `kind: "full"` once (scrollback + screen, so xterm's own scrollback holds
            real history), then `kind: "rows"` per tick — only the SCREEN ROWS that
            changed, as `dirty: [[row_index, ansi_text], …]`, which the client repaints at
            absolute row addresses. Every frame also carries the geometry and the cursor,
            and every `rows` frame carries `scroll`: how many lines the far side's screen
            scrolled up this tick (ROUND8 阶段3, `_screen_scroll` —— 客户端照着真滚那么多
            行，被顶出屏幕的行才会进 xterm 自己的 scrollback，回看才有东西可看). `dirty`
            是拿**滚完之后**的基线算的，两件事必须一起用。

        Why rows and not a byte-level diff of the scrollback window, with the measured
        numbers (ref/round8/stage1-frame-bytes*.txt, three real panes × 15-20 拍 × 1s):

          pane                         A: 窗口字节 diff   B: 整屏   C: 只推变了的行
          claude-code（真 TUI）              77,159B    46,033B    7,586B  ← 10.2× / 6.1×
          r8scroll，窗口还没填满             10,576B    26,680B   30,423B
          r8scroll，窗口填满后(history 1211) 368,025B    20,010B   22,768B

        A looks fine in the middle row only because that window had not yet filled: while
        history < 400 lines nothing is evicted from the front, so the common prefix holds.
        Once it fills, every tick evicts lines off the front, the prefix collapses to zero
        and A resends the whole window — 24,535B per tick, 16× C, and unbounded in the
        window size. A is also not a legal incremental terminal stream: the cut can land
        inside an escape sequence, and the suffix would be written wherever the cursor
        happens to be rather than where it belongs.

        C's own worst case is the bottom row — when the pane scrolls, every row changes
        and C degenerates to B plus the JSON row numbers (+14%). That is the whole downside
        and it is bounded by one screen. On the actual target (claude-code redraws in
        place, it does not scroll) C is 6-10× cheaper and costs 0 bytes when idle. Rows
        are also addressed, so they land in the right place by construction — and because
        a repaint never APPENDS a line, a reader who has scrolled up is never yanked down.
        The task doc blessed whole-screen repaint as the fallback; C is that fallback with
        the unchanged rows left out.

        The error handling here is not the usual shape on purpose. do_GET's fallback is
        `except Exception -> _fault() -> _json(500, ...)`, and a JSON 500 written after
        the first `data:` frame would inject a second status line and a Content-Length
        into the middle of the stream — the client would see garbage instead of a
        disconnect. So this method catches its own exceptions and just stops: a closed
        stream IS the error report at the transport level, and anything we can describe
        goes out as an `err` frame first.
        """
        global _streams_open
        if not node_ip or not name:
            self._json(400, {"ok": False, "error": "stream needs node_ip and name"})
            return
        lines = max(1, min(2000, lines))
        term = mode == "term"
        with _stream_mu:
            if _streams_open >= MAX_STREAMS:
                self._json(503, {"ok": False, "open": _streams_open, "max": MAX_STREAMS,
                                 "error": f"too many open pane feeds ({MAX_STREAMS})"})
                return
            _streams_open += 1
        try:
            self._sse_open()
            prev: list[str] = []
            prev_rows: list[str] = []
            prev_geom: tuple = ()
            prev_stamp: tuple = ()
            prev_at = 0.0               # 本条流最后发出去的那一帧的服务端时间戳
            first, last_state, last_ping = True, None, time.time()
            while True:
                t0 = time.time()
                if self._sse_peer_gone():
                    return
                # ONE read call site for both modes, differing only in what it asks for.
                # Not two: `read_verb` is the single koreops entry this whole code path is
                # allowed to name, and a second call site is a second place for a write
                # symbol to turn up later.
                want = {"lines": lines, "window": window, "pane": pane}
                if term:
                    want = {"lines": lines, "ansi": True, "screen": not first, "window": window, "pane": pane}
                # ROUND9 方案 C②的另一半：节奏提到 0.13s 之后，光提节奏没用 —— koreops 那边
                # 对 read 有 read_cache_s=0.5 的缓存，0.13s 一拍里有四拍会原地拿回同一张旧
                # 屏，「高频纠正」就成了高频重复。max_age 把这一拍能接受的最大年龄说出来：
                # 它只会**收紧** TTL（ttl = min(policy, max_age)），放不松，所以提不了别人
                # 的权限，也动不了策略文件里那个数。
                #
                # 为什么是 tick/2 而不是 tick：第一版写的 max_age=tick，实测出来这条流的帧
                # 间隔是 0.146/0.244 交替（tap 8198 量的），不是干净的 0.13 —— 允许的年龄
                # 正好等于一拍，于是每隔一拍就合法地拿回**上一拍那张一模一样的屏**，diff 空
                # 了就不发帧，有效节奏退化成 ~0.195s。砍一半之后缓存只在「同一个 pane 被多条
                # 流同时看」的时候帮忙合并，不会跨拍复用。真读一次 ~17ms（常驻 read agent，
                # 实测中位数 17.55ms），所以这里不是性能问题。停手回落到 1.0s 之后 max_age
                # 是 0.5，和策略里的 read_cache_s 同值，省流量那一头照旧。
                tick = _stream_tick(node_ip, name)
                try:
                    r = koreops.read_verb("read", node_ip, name, who=self._who(),
                                        max_age=tick / 2, **want)
                except koreops.KoreOpsError as exc:
                    self._sse_frame("err", {"error": str(exc), "refused": True})
                    return                      # a refusal will not un-refuse itself
                except Exception as exc:        # noqa: BLE001 - say why, then give up
                    sys.stderr.write("[workbench] stream error\n" + traceback.format_exc())
                    self._sse_frame("err", {"error": f"{type(exc).__name__}: {exc}"})
                    return
                if not r.get("ok"):
                    # Degraded read: keep the feed open (the agent self-heals) but never
                    # show a blank pane without a reason.
                    self._sse_frame("err", {"error": r.get("error") or "capture failed",
                                            "probe": r.get("probe") or {}})
                elif term:
                    text, state = r.get("output") or "", r.get("state")
                    rows_n = max(1, int(r.get("rows") or 24))
                    # The visible screen is always the TAIL: a `full` payload is
                    # scrollback + screen, a per-tick payload is the screen alone, and
                    # koreops pads it to exactly `rows` lines either way.
                    srows = text.split("\n")[-rows_n:]
                    geom = (r.get("cols"), rows_n)
                    # The cursor moves without a single character changing — which is most
                    # of what a prompt does — so it is part of "did anything change".
                    stamp = (r.get("cursor_x"), r.get("cursor_y"),
                             r.get("cursor_vis"), state)
                    meta = {"state": state, "cols": r.get("cols"), "rows": rows_n,
                            "cx": r.get("cursor_x"), "cy": r.get("cursor_y"),
                            "cvis": r.get("cursor_vis"), "alt": r.get("alt"),
                            "in_mode": r.get("in_mode"),
                            "history": r.get("history_size"),
                            "bytes": r.get("bytes"), "clipped": r.get("clipped_bytes"),
                            "at": r.get("fetched_at")}
                    if not first and geom != prev_geom:
                        # The far side was resized. Nothing is sent this tick: a
                        # row-addressed patch against the old geometry would land in the
                        # wrong places. Asking again with history costs one tick and
                        # produces a frame that is right instead of nearly right.
                        first = True
                    elif first:
                        self._sse_frame("term", {"kind": "full", "text": text, **meta})
                        prev_rows, prev_geom, prev_stamp = srows, geom, stamp
                        prev_at = float(r.get("fetched_at") or 0)
                        first, last_ping = False, time.time()
                    else:
                        # 基线交接：浏览器可能已经从 input 的 200 里看到过比我上一拍更新的
                        # 一屏（阶段2 的回显）。那它的屏就是那一屏，位移和 dirty 都得拿它
                        # 当底，不然滚的行数会算错。详见 _term_baseline_put。
                        echo = _term_baseline_get(node_ip, name, prev_at)
                        if echo and echo["geom"] == prev_geom:
                            prev_rows, prev_stamp, prev_at = (echo["rows"], echo["stamp"],
                                                              echo["at"])
                        # The whole term diff: which SCREEN ROWS changed. Measured on real
                        # panes against the two alternatives (see the docstring and
                        # ref/round8/stage1-frame-choice.md): 7,586B over 20 ticks of a real
                        # claude-code pane, against 46,033B for a full repaint and 77,159B
                        # for a byte-prefix diff of the sliding scrollback window. An idle
                        # tick costs 0. The field is `dirty`, not `rows`: `rows` is already
                        # the row COUNT in meta, and one name for two things would have the
                        # dict literal silently drop the payload.
                        # 滚动过的那几行不算「变了」：基线先按位移对齐，dirty 就只剩真的
                        # 新内容 —— 这既是回看能长出来的前提，也顺手把整屏滚动那个最坏
                        # 情形从「每行都重发」压回「只发新进来的几行」。
                        scrolled = _screen_scroll(prev_rows, srows)
                        base = (prev_rows[scrolled:] + [""] * scrolled) if scrolled \
                            else prev_rows
                        dirty = [[i, ln] for i, (ln, p)
                                 in enumerate(zip(srows, base)) if ln != p]
                        if dirty or scrolled or stamp != prev_stamp:
                            self._sse_frame("term", {"kind": "rows", "dirty": dirty,
                                                     "scroll": scrolled, **meta})
                            prev_rows, prev_stamp = srows, stamp
                            prev_at = float(r.get("fetched_at") or 0)
                            last_ping = time.time()
                else:
                    cur = (r.get("output") or "").split("\n")
                    state = r.get("state")
                    if first or cur != prev or state != last_state:
                        p = _common_prefix(prev, cur)
                        self._sse_frame("patch", {"from": p, "lines": cur[p:],
                                                  "total": len(cur), "state": state})
                        prev, last_state, first = cur, state, False
                        last_ping = time.time()
                if time.time() - last_ping >= STREAM_PING_S:
                    self.wfile.write(b": ping\n\n")   # comment frame: no event, no data
                    self.wfile.flush()
                    last_ping = time.time()
                # 这一觉也得听提频。原来这里是一句 time.sleep(tick - 已用)，一次睡满：
                # tick 是在**这一拍开头**算的，而键盘是在这一觉中间落下来的 —— 于是人按下
                # 第一个键之后，对面的第一次回声还是要等满剩下的那一秒，提频只对第二帧之后
                # 生效。真量到过：浏览器里一键之后的第一发注入 468/340/492ms，而窗口早就开着
                # 的那条流是 24–124ms（ref/round9/r9-far-sse.py）。所以切成 50ms 一段，每段
                # 重新问一次该睡多久：put_at 一写进来，剩下的觉立刻就不欠了，切换代价 ≤50ms。
                floor = time.time() + 0.03        # 两次抓屏之间至少隔 30ms，别打穿
                while True:
                    left = max(_stream_tick(node_ip, name) - (time.time() - t0),
                               floor - time.time())
                    if left <= 0:
                        break
                    time.sleep(min(0.05, left))
        except (BrokenPipeError, ConnectionResetError, OSError):
            return                              # the viewer closed the pane; normal
        finally:
            with _stream_mu:
                _streams_open -= 1

    def _sse_bytes(self, node_ip: str, name: str, window: int | None = None, pane: int | None = None) -> None:
        """One open pane, as BYTES. The feed with no tick in it.

        `/api/kore/stream` asks the far side for a *screen* on a cadence and ships the
        difference. That is why the pane felt slow: measured on this board the capture
        itself is ~21ms and the cadence was 1000ms idle / 130ms while typing, so almost
        all of the lag was the wait, and no cadence is short enough to fix it — polling
        for keystroke echo pays a round trip per frame whether or not anything happened.

        This path keeps no cadence at all. `koreops.py tap` owns a `tmux -C attach -r`
        client on the node; its stdout carries bytes the instant the pane produces them
        (1.5-2.0ms byte→here, measured), and this method is a relay between that pipe and
        the SSE wire. It decides nothing about terminal semantics — that is the whole
        point, because every decision is one more thing that can be wrong about somebody
        else's terminal.

        It is a READ door: `?token=` is allowed here exactly as it is on
        `/api/kore/read`, and the child validates with the `read` verb. Keystrokes still go
        through `POST /api/kore/input` and geometry still goes through `POST /api/kore/resize`.
        Nothing on this path can write to the far side; `-r` is what makes that structural
        rather than a promise.

        Frames:
          prime {text, cols, rows}  the cached capture, out in ~20ms so the pane is not
                                    blank while the tap attaches (the attach + first
                                    control-mode paint takes longer than a capture)
          hello {cols, rows}        attached; the NEXT `out` is a full repaint, so the
                                    client resets its emulator before writing it and the
                                    primed screen cannot be left underneath
          out   {b64}               bytes for `term.write()`
          geom  {cols, rows}        the far window changed size (a repaint rides along)
          err   {error}             over — refused, dead session, child gone

        Same error shape and the same reason as `_sse_stream`: once a `data:` frame has
        gone out, a JSON 500 would inject a status line into the middle of the stream, so
        this method catches its own exceptions, says what it can in an `err` frame, and
        stops.
        """
        global _streams_open
        if not node_ip or not name:
            self._json(400, {"ok": False, "error": "bytes needs node_ip and name"})
            return
        if isinstance(window, str):
            window = int(window) if window.isdigit() else None
        if isinstance(pane, str):
            pane = int(pane) if pane.isdigit() else None
        if window is None:
            pane = None  # a pane index needs a window
        # Two caps, and the smaller wins: MAX_STREAMS counts open pane feeds on this
        # board, `tap_max_streams` counts resident processes this board may hold on
        # somebody else's node. The second is the one that costs them something.
        cap = min(MAX_STREAMS, int(koreops.policy().get("tap_max_streams", 32) or 32))
        with _stream_mu:
            if _streams_open >= cap:
                self._json(503, {"ok": False, "open": _streams_open, "max": cap,
                                 "error": f"too many open pane feeds ({cap})"})
                return
            _streams_open += 1
        child = None
        try:
            # This connection is Connection: close (one pane feed), so a socket-level
            # deadline here touches nothing else. It bounds a blocked write so a wedged
            # client can't pin this thread + the tap child indefinitely.
            self.connection.settimeout(STREAM_WRITE_TIMEOUT_S)
            self._sse_open()
            self._tap_prime(node_ip, name, window, pane)
            child = koreops.tap_spawn(node_ip, name, window=window, pane=pane, who=self._who())
            lines: queue.Queue = queue.Queue()

            def drain(fh, q: queue.Queue) -> None:
                """Unbounded on purpose: the thing that bounds memory here is the tap's
                own `tap_chunk_max_bytes` (it drops its backlog and repaints), and a
                bounded queue would instead block this thread forever on a slow viewer."""
                try:
                    for raw in fh:
                        q.put(raw)
                except (OSError, ValueError):
                    pass
                q.put(b"")                      # EOF, as a frame the loop can see

            threading.Thread(target=drain, args=(child.stdout, lines), daemon=True,
                             name="wb-tap-relay").start()
            while True:
                # 0.5s is not a cadence — nothing is fetched here. It is how often this
                # thread gets to ask whether the viewer is still there, which it cannot do
                # while blocked on a queue.
                if self._sse_peer_gone():
                    return
                try:
                    raw = lines.get(timeout=0.5)
                except queue.Empty:
                    continue
                if not raw:
                    _log_tap_end(node_ip, name, f"tap 子进程 stdout 到头，没有 e 行（rc={child.poll()}）")
                    self._sse_frame("err", {"error": "tap 子进程没了（看板子的 stderr）"})
                    return
                if raw.startswith(b"e"):
                    _log_tap_end(node_ip, name, raw[1:].strip().decode("utf8", "replace"))
                if not self._tap_relay(raw):
                    return
        except (BrokenPipeError, ConnectionResetError, OSError):
            return                              # the viewer closed the pane; normal
        except Exception as exc:                # noqa: BLE001 - say why, then stop
            sys.stderr.write("[workbench] bytes stream error\n" + traceback.format_exc())
            try:
                self._sse_frame("err", {"error": f"{type(exc).__name__}: {exc}"})
            except OSError:
                pass
        finally:
            # SIGTERM, then SIGKILL. koreops' tap child turns SIGTERM into a clean shutdown
            # that closes the remote control-mode process before exiting, so the thing
            # this board borrowed on another node is gone by the time the pane animation
            # finishes, not whenever the far side happens to notice.
            if child is not None:
                try:
                    child.terminate()
                    # Grace must exceed the child's own cleanup budget, or we SIGKILL it
                    # mid-shutdown and leave the remote `tmux -C` attach dangling. The tap
                    # child closes its pane on SIGTERM — give it more than that budget
                    # before the kill.
                    child.wait(timeout=12)
                except (OSError, subprocess.TimeoutExpired):
                    try:
                        child.kill()
                    except OSError:
                        pass
            with _stream_mu:
                _streams_open -= 1

    def _tap_prime(self, node_ip: str, name: str, window: int | None = None, pane: int | None = None) -> None:
        """The blank-pane patch: one cached capture, so something is on screen in ~20ms.

        Screen only, no scrollback (`screen: True`): the tap's own first paint carries the
        history, and the client resets before writing it, so this frame is allowed to be
        the wrong *age* but never the wrong *shape*. A failure here is not an error — it
        just means the pane stays blank for the second it takes the tap to attach — so it
        is swallowed, which is also why it is not inside the relay loop.
        """
        try:
            r = koreops.read_verb("read", node_ip, name, who=self._who(),
                                lines=400, ansi=True, screen=True, window=window, pane=pane)
        except Exception:                        # noqa: BLE001 - best effort, by design
            return
        if r.get("ok"):
            self._sse_frame("prime", {"text": r.get("output") or "", "cols": r.get("cols"),
                                      "rows": r.get("rows"), "state": r.get("state"),
                                      "cx": r.get("cursor_x"), "cy": r.get("cursor_y")})

    def _tap_relay(self, raw: bytes) -> bool:
        """One line of the child's protocol → one SSE frame. False means stop.

        The vocabulary is koreops' (`r`/`o`/`g`/`h`/`e`, see `_tap_say`). An unknown kind is
        ignored rather than fatal: a tap from a newer koreops must not be able to kill a
        running stream with a line this board has not learned yet.
        """
        kind, _, rest = raw.rstrip(b"\r\n").partition(b" ")
        if kind == b"o":
            self._sse_frame("out", {"b64": rest.decode("ascii", "replace")})
        elif kind in (b"r", b"g"):
            cols, _, rows = rest.partition(b"x")
            try:
                geom = {"cols": int(cols), "rows": int(rows)}
            except ValueError:
                return True
            self._sse_frame("hello" if kind == b"r" else "geom", geom)
        elif kind == b"h":
            # The tap's heartbeat becomes the stream's heartbeat: a comment frame, so a
            # dead connection surfaces here instead of staying open on a quiet pane.
            self.wfile.write(b": ping\n\n")
            self.wfile.flush()
        elif kind == b"e":
            self._sse_frame("err", {"error": rest.decode("utf8", "replace")})
            return False
        return True

    # ------------------------------------------------------- WebSocket multiplex
    def _ws_serve(self) -> None:
        """GET /ws — the one read-only output transport (see the WebSocket section).

        The WB token was already checked in do_GET (read auth, `?token=` allowed). This
        does the RFC 6455 handshake, then runs the control loop in THIS thread: a client
        sends JSON `{t:'sub',id,node_ip,name}` / `{t:'unsub',id}`; each live subscription
        is a tap child whose bytes are relayed as id-tagged frames by its own thread."""
        key = self.headers.get("Sec-WebSocket-Key", "")
        if self.headers.get("Upgrade", "").lower() != "websocket" or not key:
            self._send(400, b'{"error":"expected a websocket upgrade"}', "application/json")
            return
        self.close_connection = True
        sock = self.connection
        # A SEND-only deadline (not settimeout(), which would also fire on the control
        # loop's idle reads and corrupt framing): a client that stops reading fills its
        # receive window, and without this every sendall below — relay, pinger, control —
        # would block forever holding wlock, leaking the tap child, its threads and the
        # _streams_open slot. SO_SNDTIMEO makes sendall raise OSError (EAGAIN) instead, so
        # ws_send trips `shutdown` and every sub tears down. Reads stay blocking (gettimeout
        # is untouched), so an idle-but-healthy client is never dropped.
        try:
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_SNDTIMEO,
                            struct.pack("ll", int(STREAM_WRITE_TIMEOUT_S), 0))
        except OSError:
            pass
        try:
            sock.sendall(b"HTTP/1.1 101 Switching Protocols\r\n"
                         b"Upgrade: websocket\r\nConnection: Upgrade\r\n"
                         b"Sec-WebSocket-Accept: " + _ws_accept(key).encode() + b"\r\n\r\n")
        except OSError:
            return

        shutdown = threading.Event()
        wlock = threading.Lock()
        subs: dict = {}                     # id -> {"child", "stop"}; guarded by subs_mu
        subs_mu = threading.Lock()

        def ws_send(opcode: int, payload: bytes) -> bool:
            with wlock:
                try:
                    sock.sendall(_ws_build(opcode, payload))
                    return True
                except OSError:
                    shutdown.set()
                    return False

        def send_json(obj) -> bool:
            return ws_send(0x1, json.dumps(obj, ensure_ascii=False).encode("utf-8"))

        # Immediately announce wire protocol version and current projection sequence
        send_json({
            "t": "hello",
            "protocol_version": PROTOCOL_VERSION,
            "broker_seq": BROKER.current_seq,
            "version": KORE_VERSION,
        })

        control_sub_id: str | None = None

        def start_control_sub(after_seq: int = 0) -> None:
            nonlocal control_sub_id
            if control_sub_id is not None:
                BROKER.unsubscribe(control_sub_id)
                control_sub_id = None

            def _on_frame(frame: dict) -> bool:
                if shutdown.is_set():
                    return False
                return send_json(frame)

            def _on_drop(_reason: str) -> None:
                shutdown.set()
                try:
                    sock.close()
                except OSError:
                    pass

            # Atomic register + replay under broker lock with per-subscriber non-blocking queue
            control_sub_id = BROKER.subscribe(
                _on_frame,
                replay_after_seq=after_seq,
                on_drop=_on_drop,
            )
            send_json({
                "t": "capabilities",
                "seq": BROKER.current_seq,
                "manifest": _capabilities_manifest(),
            })
            def _push_initial_roster() -> None:
                try:
                    cached = BROKER.latest_roster()
                    if cached and not shutdown.is_set():
                        send_json({"t": "roster_snapshot", "seq": BROKER.current_seq, "roster": cached})
                    fresh = _build_roster_snapshot(scan="cluster", force=False)
                    if not shutdown.is_set() and fresh.get("ok") is not False:
                        BROKER.publish_roster(fresh)
                        if not cached:
                            send_json({"t": "roster_snapshot", "seq": BROKER.current_seq, "roster": fresh})
                except Exception:  # noqa: BLE001
                    pass
            threading.Thread(target=_push_initial_roster, daemon=True, name="wb-ws-roster-init").start()

        def stop_control_sub() -> None:
            nonlocal control_sub_id
            if control_sub_id is not None:
                BROKER.unsubscribe(control_sub_id)
                control_sub_id = None

        def start_sub(sid, node_ip, name, window=None, pane=None) -> None:
            global _streams_open
            if (not isinstance(sid, str) or not sid or not _IP_RE.match(str(node_ip))
                    or not _WS_NAME_RE.match(str(name))):
                send_json({"t": "err", "id": sid, "error": "bad subscription"})
                return
            # optional tmux window/pane indices (their own fields — the name regex forbids ':')
            def _idx(v):
                try:
                    iv = int(v) if v is not None and str(v) != "" else None
                except (TypeError, ValueError):
                    return None
                return iv if (iv is not None and 0 <= iv < 1000) else None
            win = _idx(window)
            pane_i = _idx(pane) if win is not None else None  # a pane needs a window
            cap = min(MAX_STREAMS, int(koreops.policy().get("tap_max_streams", 32) or 32))
            # Decide and reserve UNDER the locks; send and spawn OUTSIDE them. send_json is a
            # blocking socket write — doing it while holding the process-global _stream_mu
            # (or subs_mu) would let one wedged client pin stream accounting board-wide.
            over = dup = False
            stop = None
            with subs_mu:
                if sid in subs:
                    dup = True
                else:
                    with _stream_mu:
                        if _streams_open >= cap:
                            over = True
                        else:
                            _streams_open += 1          # the sub thread releases it
                    if not over:
                        stop = threading.Event()
                        subs[sid] = {"child": None, "stop": stop}
            if dup:
                return
            if over:
                send_json({"t": "err", "id": sid,
                           "error": f"too many open pane feeds ({cap})"})
                return
            try:
                threading.Thread(target=self._ws_sub,
                                 args=(sid, node_ip, name, win, pane_i, stop, subs, subs_mu, send_json),
                                 daemon=True, name=f"wb-ws-{sid[:24]}").start()
            except RuntimeError:
                # The thread never started, so its releasing finally never runs — roll back
                # the reservation here or the slot and subs entry leak permanently.
                with subs_mu:
                    subs.pop(sid, None)
                with _stream_mu:
                    _streams_open -= 1
                send_json({"t": "err", "id": sid, "error": "cannot start pane feed"})

        def stop_sub(sid) -> None:
            with subs_mu:
                s = subs.get(sid)
            if s:
                s["stop"].set()                 # the sub thread tears down + releases

        chat_subs: dict = {}

        def start_chat_sub(sid, node_ip, name, pane="", offset=0, inode=0, after_seq=0) -> None:
            if not (isinstance(sid, str) and sid and len(sid) <= 128):
                send_json({"t": "chat_err", "id": sid, "error": "bad chat subscription id"})
                return
            if not (isinstance(node_ip, str) and isinstance(name, str)
                    and _IP_RE.match(node_ip) and _WS_NAME_RE.match(name)):
                send_json({"t": "chat_err", "id": sid, "error": "invalid node_ip or session name"})
                return
            with subs_mu:
                if sid in chat_subs:
                    return
                stop = threading.Event()
                chat_subs[sid] = {"stop": stop}
            threading.Thread(
                target=self._ws_chat_sub,
                args=(sid, node_ip, name, str(pane or ""), int(offset or 0),
                      int(inode or 0), int(after_seq or 0), stop, chat_subs, subs_mu, send_json),
                daemon=True,
                name=f"wb-wschat-{sid[:20]}",
            ).start()

        def stop_chat_sub(sid) -> None:
            with subs_mu:
                s = chat_subs.get(sid)
            if s:
                s["stop"].set()

        def pinger() -> None:
            while not shutdown.wait(_WS_PING_S):
                if not ws_send(0x9, b""):        # ping; a dead socket trips teardown
                    break
            try:
                sock.close()                     # unblock the reader if it is still parked
            except OSError:
                pass

        threading.Thread(target=pinger, daemon=True, name="wb-ws-ping").start()

        # Control loop (this thread). Assemble fragments; handle control frames inline.
        msg_op, msg_buf = 0, bytearray()
        try:
            while not shutdown.is_set():
                fr = _ws_read_frame(self.rfile)
                if fr is None:
                    break
                fin, opcode, payload = fr
                if opcode == 0x8:                # close
                    break
                if opcode == 0x9:                # ping -> pong
                    ws_send(0xA, payload)
                    continue
                if opcode == 0xA:                # pong
                    continue
                if opcode in (0x1, 0x2):         # start of a data message
                    if msg_op:
                        break                    # a new data frame while a fragment is open
                    msg_op, msg_buf = opcode, bytearray(payload)
                elif opcode == 0x0:              # continuation
                    if not msg_op:
                        break                    # continuation with no start frame
                    msg_buf += payload
                else:
                    break                        # reserved opcode
                if len(msg_buf) > WS_MAX_MSG:
                    break
                if not fin:
                    continue
                if msg_op == 0x1:                # a complete text message = one control msg
                    try:
                        m = json.loads(bytes(msg_buf).decode("utf-8"))
                    except (UnicodeDecodeError, ValueError):
                        m = None
                    if isinstance(m, dict):
                        if m.get("t") == "sub":
                            start_sub(m.get("id"), m.get("node_ip"), m.get("name"), m.get("window"), m.get("pane"))
                        elif m.get("t") == "unsub":
                            stop_sub(m.get("id"))
                        elif m.get("t") == "chat_sub":
                            start_chat_sub(
                                m.get("id"), m.get("node_ip"), m.get("name"),
                                m.get("pane") or "", m.get("offset") or 0,
                                m.get("inode") or 0, m.get("after_seq") or 0,
                            )
                        elif m.get("t") == "chat_unsub":
                            stop_chat_sub(m.get("id"))
                        elif m.get("t") == "roster_sub":
                            start_control_sub(int(m.get("after_seq") or 0))
                        elif m.get("t") == "roster_unsub":
                            stop_control_sub()
                msg_op, msg_buf = 0, bytearray()   # message complete; reset the assembler
        except OSError:
            pass
        finally:
            shutdown.set()
            stop_control_sub()
            with subs_mu:
                live = list(subs.values()) + list(chat_subs.values())
            for s in live:
                s["stop"].set()
            # Give the sub threads a moment to kill their children + release counters.
            for _ in range(120):
                with subs_mu:
                    if not subs and not chat_subs:
                        break
                time.sleep(0.1)
            try:
                sock.close()
            except OSError:
                pass

    def _ws_chat_sub(self, sid, node_ip, name, pane, offset, inode, after_seq,
                     stop, chat_subs, subs_mu, send_json) -> None:
        """Stream incremental ChatEvents for one session over the multiplexed WS."""
        unsub_fn = None
        try:
            # Fast push path ONLY when the structured session lives inside THIS server process
            # (`owner_pid == os.getpid()`). When hosted in the write-agent child or a remote node,
            # fall through to the unified delta-polling path + EventStore ingestion below.
            br = state_mod.bridge()
            full = koreops.full_name(name)
            if node_ip == br._local_node_ip():
                try:
                    nr = br._load_node_runtime()
                    srec = nr._find_structured(full)
                    if srec is not None and int(srec.get("owner_pid") or 0) == os.getpid():
                        mgr = nr.get_structured_manager()
                        skey = str(srec["name"])
                        if after_seq >= 0:
                            backlog = mgr.get_history(skey, after_seq=after_seq, limit=200)
                            evs = backlog.get("events") or []
                            if evs:
                                _ingest_chat_response(node_ip, full, {
                                    "ok": True,
                                    "events": evs,
                                    "provider": srec.get("provider", ""),
                                    "runtime": "structured",
                                    "status": srec.get("state", "idle"),
                                    "transcript_bound": True,
                                })
                                send_json({"t": "chat_delta", "id": sid, "events": evs,
                                           "offset": evs[-1]["seq"], "inode": 0,
                                           "status": srec.get("state", "idle"),
                                           "transcript_bound": True})
                        def _push(ev):
                            if not stop.is_set():
                                _ingest_chat_response(node_ip, full, {
                                    "ok": True,
                                    "events": [ev],
                                    "provider": srec.get("provider", ""),
                                    "runtime": "structured",
                                    "transcript_bound": True,
                                })
                                send_json({"t": "chat_event", "id": sid, "event": ev,
                                           "offset": ev.get("seq", 0), "inode": 0})
                        unsub_fn = mgr.subscribe(skey, _push)
                        while not stop.wait(1.0):
                            pass
                        return
                except Exception:  # noqa: BLE001 - fall through to delta polling
                    pass

            # Transcript-backed / cross-process / remote path: adaptive isolated delta polling
            cur_off, cur_ino, cur_seq = offset, inode, after_seq
            last_meta_sig = None
            while not stop.is_set():
                try:
                    d = koreops.chat_delta(node_ip, name, offset=cur_off, inode=cur_ino,
                                           after_seq=cur_seq, pane=pane)
                except koreops.KoreOpsError as exc:
                    send_json({"t": "chat_err", "id": sid, "error": str(exc)})
                    return
                if not d.get("ok"):
                    send_json({"t": "chat_err", "id": sid,
                               "error": str(d.get("error") or "chat delta error")})
                    if stop.wait(3.0):
                        return
                    continue
                evs = d.get("events") or []
                raw_off = d.get("offset")
                raw_ino = d.get("inode")
                new_off = int(raw_off) if raw_off is not None else cur_off
                new_ino = int(raw_ino) if raw_ino is not None else cur_ino
                compacted = bool(d.get("compacted"))
                status = str(d.get("status") or "idle")
                meta_sig = json.dumps([
                    status, d.get("spinner"), d.get("terminal_draft"),
                    d.get("prompt_screen"), d.get("permission_mode"),
                    d.get("runtime_mode"), d.get("interaction_mode"),
                    d.get("model"), d.get("effort"), d.get("service_tier"),
                    d.get("context_pct"), d.get("away"), d.get("transcript_bound"),
                    d.get("provider"), d.get("runtime"),
                    d.get("provider_session_id"), d.get("binding_source"),
                    d.get("binding_verified"), d.get("session_title"),
                ], ensure_ascii=False, sort_keys=True)
                if evs or compacted or new_off != cur_off or new_ino != cur_ino or meta_sig != last_meta_sig:
                    d_ing = _ingest_chat_response(node_ip, name, d)
                    reset_stream = compacted or (d.get("transcript_bound") is False) or (new_ino != cur_ino)
                    cur_off, cur_ino = new_off, new_ino
                    last_meta_sig = meta_sig
                    if reset_stream:
                        cur_seq = int(evs[-1].get("seq") or 0) if evs else 0
                    elif evs:
                        cur_seq = max(cur_seq, int(evs[-1].get("seq") or 0))
                    payload = {
                        "t": "chat_delta",
                        "id": sid,
                        "events": evs,
                        "offset": cur_off,
                        "inode": cur_ino,
                        "size": d.get("size", 0),
                        "compacted": compacted,
                        "status": status,
                        "spinner": d.get("spinner"),
                        "terminal_draft": d.get("terminal_draft", ""),
                        "prompt_screen": d.get("prompt_screen"),
                        "permission_mode": d.get("permission_mode", ""),
                        "runtime_mode": d.get("runtime_mode", ""),
                        "interaction_mode": d.get("interaction_mode", ""),
                        "model": d.get("model", ""),
                        "effort": d.get("effort", ""),
                        "service_tier": d.get("service_tier", ""),
                        "context_pct": d.get("context_pct"),
                        "away": d.get("away"),
                        "transcript_bound": d.get("transcript_bound"),
                        "provider": d.get("provider"),
                        "runtime": d.get("runtime"),
                        "provider_session_id": d.get("provider_session_id"),
                        "binding_source": d.get("binding_source"),
                        "binding_verified": d.get("binding_verified"),
                        "pane_id": d.get("pane_id"),
                        "session_title": d.get("session_title"),
                        "store_seq": d_ing.get("store_seq"),
                        "queue": d_ing.get("queue"),
                    }
                    if "subagents" in d:
                        payload["subagents"] = d["subagents"]
                    send_json(payload)
                if stop.wait(0.8 if status == "busy" else 2.0):
                    return
        except Exception as exc:  # noqa: BLE001
            send_json({"t": "chat_err", "id": sid, "error": f"{type(exc).__name__}: {exc}"})
        finally:
            if unsub_fn is not None:
                try:
                    unsub_fn()
                except Exception:  # noqa: BLE001
                    pass
            with subs_mu:
                chat_subs.pop(sid, None)
            send_json({"t": "chat_end", "id": sid})

    def _ws_kill_child(self, child) -> None:
        if child is None:
            return
        try:
            child.terminate()
            child.wait(timeout=12)
        except (OSError, subprocess.TimeoutExpired):
            try:
                child.kill()
            except OSError:
                pass

    def _ws_sub(self, sid, node_ip, name, window, pane, stop, subs, subs_mu, send_json) -> None:
        """One subscription: prime, attach a tap child, relay its bytes as id-tagged frames
        until the client unsubscribes, the socket dies, or the tap ends. Owns the stream
        counter release and the child teardown for this sub — exactly once, here. `window`/
        `pane` optionally scope the feed to a tmux window/pane (None = active)."""
        global _streams_open
        child = None
        try:
            r = None
            try:
                r = koreops.read_verb("read", node_ip, name, who=self._who(),
                                      lines=400, ansi=True, screen=True, window=window, pane=pane)
            except Exception:                    # noqa: BLE001 - prime is best-effort
                r = None
            if r and r.get("ok"):
                send_json({"t": "prime", "id": sid, "text": r.get("output") or "",
                           "cols": r.get("cols"), "rows": r.get("rows"),
                           "state": r.get("state"), "cx": r.get("cursor_x"),
                           "cy": r.get("cursor_y")})
            if stop.is_set():
                return
            child = koreops.tap_spawn(node_ip, name, window=window, pane=pane, who=self._who())
            with subs_mu:
                if sid in subs:
                    subs[sid]["child"] = child
                else:
                    return                       # unsubbed during spawn
            for raw in child.stdout:
                if stop.is_set():
                    break
                kind, _, rest = raw.rstrip(b"\r\n").partition(b" ")
                if kind == b"o":
                    if not send_json({"t": "out", "id": sid,
                                      "b64": rest.decode("ascii", "replace")}):
                        break
                elif kind in (b"r", b"g"):
                    cols, _, rows = rest.partition(b"x")
                    try:
                        geom = {"cols": int(cols), "rows": int(rows)}
                    except ValueError:
                        continue
                    geom.update(t="hello" if kind == b"r" else "geom", id=sid)
                    if not send_json(geom):
                        break
                elif kind == b"h":
                    continue                     # tap heartbeat; WS has its own ping
                elif kind == b"e":
                    _log_tap_end(node_ip, name, rest.decode("utf8", "replace"))
                    send_json({"t": "err", "id": sid,
                               "error": rest.decode("utf8", "replace")})
                    break
            else:
                if not stop.is_set():
                    _log_tap_end(node_ip, name, f"tap 子进程 stdout 到头，没有 e 行（rc={child.poll()}）")
        except (OSError, ValueError):
            pass
        except Exception as exc:                 # noqa: BLE001 - one sub's fault, say it
            sys.stderr.write("[workbench] ws sub error\n" + traceback.format_exc())
            try:
                send_json({"t": "err", "id": sid, "error": f"{type(exc).__name__}: {exc}"})
            except Exception:                    # noqa: BLE001
                pass
        finally:
            self._ws_kill_child(child)
            removed = False
            with subs_mu:
                if sid in subs:
                    del subs[sid]
                    removed = True
            if removed:
                with _stream_mu:
                    _streams_open -= 1
            try:
                send_json({"t": "end", "id": sid})
            except Exception:                    # noqa: BLE001 - socket may be gone
                pass

    def _wview(self, path: str, query: str) -> None:
        """Browser-window reverse proxy: fetch a target URL SERVER-SIDE and re-serve it with
        the target's framing headers (X-Frame-Options / CSP frame-ancestors) stripped, so the
        dashboard's <iframe> can display intranet / framing-refusing pages.

        URL shape: /api/kore/wview/<ticket>/<urlsafe-b64 origin>/<path>?<query>. The ticket
        (see _wview_ticket) lives in the PATH so the <base href> + root-relative rewrites carry
        it to every sub-resource. It is NOT the board token: the proxied page can read its
        own URL. Every response is CSP-sandboxed to an opaque origin (WVIEW_HEADERS).

        Best-effort: rewrites root-relative and relative URLs through the proxy; SPAs that
        build absolute URLs in JS or need websockets may still partly break. GET only."""
        import urllib.request, urllib.error  # noqa: PLC0415,E401
        raw = path[len("/api/kore/wview/"):]
        try:
            ticket, rest = raw.split("/", 1)
        except ValueError:
            self._wview_err(400, "bad", "地址格式不对"); return
        if not _wview_ticket_ok(ticket):
            self._wview_err(401, "auth", "浏览器窗口的凭据过期了，点一下刷新"); return
        b64, tail = rest.split("/", 1) if "/" in rest else (rest, "")
        try:
            origin = base64.urlsafe_b64decode(b64 + "==").decode("utf-8")
        except Exception:  # noqa: BLE001
            self._wview_err(400, "bad", "地址格式不对"); return
        m = re.match(r"^(https?)://([^/@]+)$", origin)
        if not m:
            self._wview_err(400, "bad", "地址格式不对"); return
        hostport = m.group(2)
        host = hostport[1:hostport.index("]")] if hostport.startswith("[") and "]" in hostport \
            else hostport.rsplit(":", 1)[0]
        why = _wview_host_ok(host)
        if why:
            self._wview_err(403, "blocked", f"不允许访问这个地址（{why}）"); return
        target = origin + "/" + tail + (("?" + query) if query else "")

        class _Hop(urllib.request.HTTPRedirectHandler):
            # every redirect hop is re-judged — a 302 to the metadata IP must not slip by
            def redirect_request(self, req, fp, code, msg, hdrs, newurl):  # noqa: N802
                h = urlsplit(newurl).hostname or ""
                if _wview_host_ok(h):
                    raise urllib.error.URLError(f"redirect to blocked host {h}")
                return super().redirect_request(req, fp, code, msg, hdrs, newurl)

        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), _Hop)  # never via a proxy
        req = urllib.request.Request(target, headers={
            "User-Agent": self.headers.get("User-Agent", "kore-wview"),
            "Accept": self.headers.get("Accept", "*/*"), "Accept-Encoding": "identity",
            "Accept-Language": self.headers.get("Accept-Language", "zh-CN,zh;q=0.9")})
        try:
            r = opener.open(req, timeout=15)
            code, ct, body = r.getcode(), r.headers.get("Content-Type", "application/octet-stream"), r.read(WVIEW_MAX)
        except urllib.error.HTTPError as e:  # serve the target's own error body (still deframed)
            code, ct, body = e.code, e.headers.get("Content-Type", "text/html; charset=utf-8"), e.read(WVIEW_MAX)
        except Exception as e:  # noqa: BLE001
            msg = str(getattr(e, "reason", e))
            kind = "timeout" if "timed out" in msg else "refused" if "refused" in msg.lower() \
                else "dns" if "Name or service" in msg or "getaddrinfo" in msg else "net"
            self._wview_err(502, kind, f"服务器连不上 {origin}（{msg}）"); return
        if "text/html" in ct.lower():
            cs = re.search(r"charset=([\w-]+)", ct, re.I)
            try:
                html = body.decode(cs.group(1) if cs else "utf-8", "replace")
            except LookupError:
                html = body.decode("utf-8", "replace")
            prefix = f"/api/kore/wview/{ticket}/{b64}/"
            base = f'<base href="{prefix}">'
            html = (re.sub(r"(<head[^>]*>)", lambda mo: mo.group(1) + base, html, count=1, flags=re.I)
                    if re.search(r"<head[^>]*>", html, re.I) else base + html)
            # root-relative src/href/action="/x" -> proxy prefix (not protocol-relative //host)
            html = re.sub(r'((?:src|href|action)\s*=\s*["\'])/(?!/)', lambda mo: mo.group(1) + prefix, html, flags=re.I)
            body, ct = html.encode("utf-8"), "text/html; charset=utf-8"
        # Re-served with NO X-Frame-Options / frame-ancestors (never copied) -> framable.
        # The target's real status is kept (a 404 is a 404, not a fake 200).
        self._send(code, body, ct, headers=WVIEW_HEADERS)

    def _wview_err(self, code: int, kind: str, msg: str) -> None:
        """A proxy failure as a small page that reads OK in both themes (the iframe sits on
        the window's panel colour). X-Kore-Wview-Error names the class for the frontend."""
        safe = msg.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")
        page = ("<!doctype html><meta charset=utf-8><meta name=color-scheme content='light dark'>"
                "<body style='margin:0;display:grid;place-items:center;min-height:100vh;"
                "font:13px/1.6 system-ui,-apple-system,\"PingFang SC\",\"Microsoft YaHei\",sans-serif;"
                "color:#6f6f76;background:transparent'><div style='max-width:420px;padding:24px;"
                f"text-align:center'><div style='font-size:15px;margin-bottom:6px'>打不开这个页面</div>{safe}"
                "</div></body>")
        self._send(code, page.encode(), "text/html; charset=utf-8",
                   headers={**WVIEW_HEADERS, "X-Kore-Wview-Error": kind})

    def do_GET(self) -> None:  # noqa: N802
        parts = urlsplit(self.path)
        path = parts.path
        try:
            # Liveness stays open so `service.sh status` needs no secret.
            if path == "/api/health":
                self._send(200, b'{"ok":true}', "application/json")
                return
            if path.startswith("/api/kore/wview/"):
                # Browser-window reverse proxy. Auth is a wview-only ticket embedded in the
                # PATH (so sub-resource requests carry it), checked inside _wview — dispatch
                # it BEFORE the query-token gate below.
                self._wview(path, parts.query)
                return
            if path.startswith("/s/"):
                # A share link's page: browsers receive the React SPA; CLI/Agent clients
                # (Accept: text/markdown|text/plain|application/json, curl/python/fetch UA
                # without text/html, or explicit ?format=md|json|txt) receive direct
                # machine-readable Markdown or JSON via the same share token check.
                self._share_entry_get(path, parts.query)
                return
            if path.startswith("/api/share/"):
                self._share_get(path, parts.query)
                return
            if path.startswith("/pair/"):
                # Single-use mobile QR pairing code -> 302 redirect with board token
                code = path[len("/pair/"):].split("/", 1)[0]
                if TUNNEL.redeem_pair_code(code):
                    self.send_response(302)
                    self.send_header("Location", f"/?token={TOKEN}")
                    self.send_header("Cache-Control", "no-store")
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                else:
                    html = (
                        "<!doctype html><meta charset=utf-8><meta name=viewport content='width=device-width,initial-scale=1'>"
                        "<body style='font-family:system-ui;background:#0a0a0c;color:#e5e5e7;display:grid;place-items:center;height:100vh;margin:0'>"
                        "<div style='text-align:center;padding:24px'><h3>配对二维码已失效或已被使用</h3>"
                        "<p style='color:#9ca3af;font-size:14px'>请在电脑端 Kore「设置 → 远程访问」重新生成二维码。</p></div></body>"
                    ).encode("utf-8")
                    self._send(410, html, "text/html; charset=utf-8")
                return
            if not self._authorized(parts.query):
                self._send(401, b'{"error":"unauthorized"}', "application/json")
                return
            if path == "/ws":
                # The one read-only multiplexed output transport (see the WebSocket
                # section). Auth was just checked, exactly like the SSE read feeds.
                self._ws_serve()
                return
            if path in ("/", "/index.html"):
                # 页面本身不许被缓存住（改页面是常事，而且不能让人看到旧的那一份），但
                # 带 ETag：内容没变时浏览器拿 304，省掉 166KB 的重传。
                # One file for everyone — its CSS is downleveled at build time (see
                # vite.config.ts), so old in-app WebViews (Chrome 97) and modern
                # browsers both render it identically.
                self._send_static(os.path.join(HERE, "index.html"),
                                  "text/html; charset=utf-8", "no-cache")
                return
            if path.startswith("/vendor/xterm/"):
                # Exact-filename map, read-only, token already checked above.
                name = path[len("/vendor/xterm/"):]
                ctype = VENDOR_FILES.get(name)
                if not ctype:
                    self._send(404, b'{"error":"not found"}', "application/json")
                    return
                # vendor 下那几个文件是 sha256 钉死的版本（见 VENDOR.md），内容永远不会在
                # 同一个文件名下变 —— immutable 就是给这种文件用的。xterm.js 289KB 一年只
                # 下一次，而且 gzip 之后 ~70KB。
                self._send_static(os.path.join(VENDOR_DIR, name), ctype,
                                  "public, max-age=31536000, immutable")
                return
            if not self._get_api(path, parse_qs(parts.query)):
                self._send(404, b'{"error":"not found"}', "application/json")
        except koreops.KoreOpsError as exc:
            self._json(403, {"ok": False, "refused": str(exc)})
        except Exception:  # noqa: BLE001 - report the fault instead of dropping the connection
            self._fault()

    # ----------------------------------------------------------------- POST

    def _who(self) -> str:
        return f"wb:{self.client_address[0]}"

    def do_POST(self) -> None:  # noqa: N802
        path = urlsplit(self.path).path
        raw = self._read_body()
        try:
            if len(raw) > MAX_BODY:
                self._json(413, {"ok": False, "error": f"body over {MAX_BODY}B"})
                return
            # Agent registration is a DIFFERENT trust domain: it authenticates with the
            # agent token, carries no `confirm`, and is not a WRITE_VERBS member — so it
            # must be dispatched BEFORE the WB-token write gate below, not routed through
            # it. Everything past this point is the browser write door.
            if path in ("/api/agents/register", "/api/kore/agents/register"):
                self._agents_register_endpoint(raw)
                return
            # Share links: a third trust domain — the share token in the path, scoped to one
            # session (see shares.py). Dispatched before the WB gate, like the agent door.
            if path.startswith("/api/share/"):
                self._share_post(path, raw)
                return
            # Deliberately NOT self._authorized(): a write token must never be
            # accepted from the query string. See the module docstring.
            if not self._bearer_ok():
                self._json(401, {"ok": False,
                                 "error": "unauthorized: writes require an "
                                          "Authorization: Bearer header, not ?token="})
                return
            if path == "/api/labels":
                # Display labels (nickname + icon) for a node or a session. Cosmetic and
                # local to this board: nothing reaches a node, so it needs the WB Bearer
                # token but not koreops' gate or a `confirm`.
                self._labels_endpoint(raw)
                return
            if path in ("/api/kore/shares", "/api/kore/shares/revoke"):
                # Owner side of share links (create / revoke). Bearer-only like every write;
                # local to this board, nothing reaches a node.
                self._shares_owner_post(path, raw)
                return
            if path == "/api/kore/config":
                # Platform settings (upgrade proxy, sysinfo_gpu). Local to this board — nothing reaches a
                # node on save — so like /api/labels it needs the Bearer but no confirm.
                self._config_endpoint(raw)
                return
            if path == "/api/kore/notify/test":
                self._notify_test_endpoint(raw)
                return
            if path in ("/api/kore/remote/config", "/api/kore/remote/start",
                        "/api/kore/remote/stop", "/api/kore/remote/pair"):
                self._remote_post_endpoint(path, raw)
                return
            if path.startswith("/api/kore/fs/"):
                # File-browser WRITES (mkdir/rename/delete/upload). A separate door from the
                # tmux WRITE_VERBS below: the target is a PATH, not a session, so the gate
                # (koreops.fs_write) keys audit + confirm by path, not NAME_RE. Same Bearer
                # (checked above) and the same confirm discipline, path-shaped.
                self._fs_write_endpoint(path, raw)
                return
            if path.startswith("/api/kore/node/") or path.startswith("/api/kore/server/"):
                # Node LIFECYCLE actions (restart / upgrade the client agent or this board).
                # Same Bearer door (checked above); confirm is node-shaped, not session-shaped;
                # the command is server-built from a fixed template. See _node_action_endpoint.
                self._node_action_endpoint(path, raw)
                return
            if path.startswith("/api/kore/chat/"):
                # Unified Chat WRITES (send / cancel / permission / handoff / queue) via Orchestrator.
                self._chat_write_endpoint(path, raw)
                return
            if path == "/api/kore/command":
                # Versioned Orchestrator CommandBus endpoint (idempotent command_id + receipt).
                self._command_endpoint(raw)
                return
            if path == "/api/kore/pty/promote":
                self._pty_promote_endpoint(raw)
                return
            verb = path.rsplit("/", 1)[1] if path.startswith("/api/kore/") else ""
            if verb not in koreops.WRITE_VERBS:
                self._json(404, {"ok": False, "error": f"no write endpoint {path!r}"})
                return
            try:
                body = json.loads(raw.decode("utf-8") or "{}")
            except (UnicodeDecodeError, json.JSONDecodeError) as exc:
                self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
                return
            if not isinstance(body, dict):
                self._json(400, {"ok": False, "error": "body must be a JSON object"})
                return

            node_ip, name = str(body.get("node_ip") or ""), str(body.get("name") or "")
            want = f"{verb}:{node_ip}:{koreops.full_name(name) if name else ''}"
            if str(body.get("confirm") or "") != want:
                self._json(400, {"ok": False, "error": f"confirm must equal {want!r}",
                                 "hint": "a write has to name its own target"})
                return
            params = {k: v for k, v in body.items()
                      if k in ("cwd", "role", "message", "key", "wait", "timeout",
                               "provider", "runtime", "view", "resume_id", "ephemeral",
                               # Custom harness / profile / mode launch parameters
                               "binary", "extra_args", "env", "model", "effort",
                               "permission_mode", "runtime_mode", "interaction_mode",
                               "sandbox", "profile_id",
                               # ROUND8: the keystroke batch, as hex codepoints. Checked
                               # by koreops HEX_RE / max_input_codepoints, not here — this
                               # whitelist decides what MAY be named, never what is valid.
                               "hex",
                               # ROUND10: `echo: false` — 回执里不要那一屏。只给「已经
                               # 在用 /api/kore/bytes 看同一个 pane」的客户端用，它要的是
                               # 更少的东西（一条 send-keys，没有 settle、没有抓屏），
                               # 所以这个名字不可能放宽任何一道闸。koreops._validate_params
                               # 把它正规化成真 bool，不传 = True = 老行为。
                               "echo",
                               # ROUND9: the far window's new geometry (two ints) and
                               # `auto`, the flag a closing pane uses to hand the window
                               # back to its attached clients. Bounds are koreops policy
                               # (resize_min/max_cols/rows), not here — this whitelist
                               # decides what MAY be named, never what is valid.
                               "cols", "rows", "auto",
                               # tmux window / pane index for input + resize targeting. Their
                               # own fields (the session name forbids ':'); koreops validates
                               # them to small ints and composes '<session>:<win>.<pane>'.
                               "window", "pane",
                               # tmux management (verb "manage"): the allowlisted action, an
                               # optional window name, and the split direction. koreops
                               # _validate_params checks action ∈ MANAGE_ACTIONS and the name.
                               "action", "title", "dir",
                               # R6-DASHBOARD: audit-only provenance ({run_id, round,
                               # task_id}). koreops._clean_origin() shape-checks it and can
                               # never refuse the write, so letting it through this
                               # whitelist grants no new authority — it only lets a
                               # caller say which loop round a write belongs to.
                               "origin")}
            if verb == "input":
                # Synchronous, no job row: the receipt a keystroke needs is the screen it
                # produced, and 200 with that screen is a truer answer than 202 with a job
                # id nobody will poll. Everything ABOVE this line still ran: Bearer-only,
                # the WRITE_VERBS membership check, and `confirm` naming this exact target.
                # koreops.input_keys() then runs the same _validate() as every other write.
                res = koreops.input_keys(node_ip, name, who=self._who(),
                                       hex_keys=str(params.get("hex") or ""),
                                       echo=bool(params.get("echo", True)),
                                       window=params.get("window"), pane=params.get("pane"))
                # 回执这一屏客户端会当 rows 帧铺上去，所以同一个 pane 那条 SSE 线的基线也
                # 得跟着走一步，否则阶段3 的位移是拿一张过期的屏算的。只读提示，详见
                # _term_baseline_put；放在 _json 之前是因为下一拍可能比这个响应先到客户端。
                _term_baseline_put(node_ip, name, res)
                self._json(200, res)
                return
            if verb == "resize":
                # ROUND9，同 input：同步、没有 job 行。这是「把对面那个 tmux window 调成
                # 浏览器盒子的大小」那一下 —— owner 的裁定是「固定字号 + 对面跟着窗口变」，
                # 所以字号不再跟着几何走，几何改成跟着盒子走。它是**写**（对面会重画，别的
                # attach 着的客户端也会跟着跳，而且 tmux 会把那个 window 的 window-size
                # 钉成 manual），所以这一行上面那三道 —— Bearer-only、WRITE_VERBS 成员、
                # confirm 点名这个目标 —— 一道都没少，koreops.resize_window() 里跑的还是和
                # 其他写一样的 _validate()，外加它自己那条 60/min。
                # 回执带着调完之后的那一屏，和 input 的 200 同一个形状，所以基线也要跟着走
                # 一步（否则下一拍的行 diff 是拿一张旧几何的屏算的）。
                res = koreops.resize_window(
                    node_ip, name, cols=params.get("cols"), rows=params.get("rows"),
                    auto=bool(params.get("auto")), window=params.get("window"),
                    pane=params.get("pane"), who=self._who())
                _term_baseline_put(node_ip, name, res)
                self._json(200, res)
                return
            if verb == "manage":
                # tmux window/pane management (rename / new / kill / split). Synchronous like
                # input/resize; koreops.manage_window runs the same _validate() + ledger.
                res = koreops.manage_window(
                    node_ip, name, action=str(params.get("action") or ""),
                    window=params.get("window"), pane=params.get("pane"),
                    title=str(params.get("title") or ""), direction=str(params.get("dir") or "h"),
                    cols=params.get("cols"), rows=params.get("rows"),
                    who=self._who())
                self._json(200, res)
                if res.get("ok"):
                    _trigger_roster_broadcast(delay_s=0.0, force=True)
                return
            job_res = koreops.submit(verb, node_ip, name, who=self._who(), **params)
            self._json(202, job_res)
            if verb in ("start", "stop", "adopt"):
                _trigger_roster_broadcast(delay_s=0.35, force=True)
        except koreops.KoreOpsError as exc:
            # A refusal is a result: 403 with the reason, never a blank panel.
            self._json(403, {"ok": False, "refused": str(exc)})
        except Exception:  # noqa: BLE001
            self._fault()

    # -- share links (see shares.py) -------------------------------------------------------

    def _shares_owner_post(self, path: str, raw: bytes) -> None:
        """POST /api/kore/shares {node_ip, name, scope, ttl_s, label} -> the new share, with
        its token (shown this once). POST /api/kore/shares/revoke {id}. Bearer checked."""
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        if path.endswith("/revoke"):
            ok = SHARES.revoke(str(body.get("id") or ""))
            self._json(200 if ok else 404, {"ok": ok})
            return
        node_ip, name = str(body.get("node_ip") or ""), str(body.get("name") or "")
        try:
            # The session must be one this board may READ — check tmux/pty status first,
            # and also allow structured (chat-only) sessions that have no tmux pane.
            r = koreops.read_verb("status", node_ip, name, who=self._who())
            alive_ok = bool(r.get("ok") and r.get("tmux"))
            if not alive_ok:
                ch = koreops.chat_history(node_ip, name, limit=1)
                if ch.get("ok") and ch.get("runtime") in ("structured", "native-pty", "tmux") and (
                    ch.get("runtime") == "structured" or ch.get("transcript_bound")
                ):
                    alive_ok = True
            if not alive_ok:
                self._json(404, {"ok": False, "error": r.get("error") or "no such session"})
                return
            share = SHARES.create(
                node_ip,
                koreops.full_name(name),
                str(body.get("scope") or ""),
                int(body.get("ttl_s") or 86400),
                str(body.get("label") or ""),
                mode=str(body.get("mode") or "both"),
                default_view=str(body.get("default_view") or ""),
            )
        except (ValueError, TypeError) as exc:
            self._json(400, {"ok": False, "error": str(exc)})
            return
        except koreops.KoreOpsError as exc:
            self._json(403, {"ok": False, "refused": str(exc)})
            return
        self._json(200, {"ok": True, "share": share})

    def _share_origin(self) -> str:
        host = (self.headers.get("Host") or "").strip()
        if not host:
            return ""
        proto = (self.headers.get("X-Forwarded-Proto") or "http").split(",", 1)[0].strip()
        return f"{proto}://{host}"

    def _share_wants_format(self, query: str, *, default_html: bool = False) -> str:
        """Resolve desired output format ('html'|'md'|'json'|'txt') from ?format, Accept, UA."""
        qs = parse_qs(query)
        fmt = (qs.get("format", [""])[0] or "").strip().lower()
        if fmt in ("md", "markdown"):
            return "md"
        if fmt in ("json",):
            return "json"
        if fmt in ("txt", "text", "plain"):
            return "txt"
        if fmt == "html":
            return "html"

        accept = (self.headers.get("Accept") or "").lower()
        ua = (self.headers.get("User-Agent") or "").lower()
        wants_html = "text/html" in accept or "application/xhtml+xml" in accept
        if "text/markdown" in accept:
            return "md"
        if "application/json" in accept and not wants_html:
            return "json"
        if "text/plain" in accept and not wants_html:
            return "txt" if not default_html else "md"
        if default_html:
            cli_ua = any(tok in ua for tok in (
                "curl/", "wget/", "httpie/",
                "claudebot", "anthropic", "openai", "codex", "antigravity",
            ))
            if cli_ua and not wants_html:
                return "md"
            return "html"
        return "json"

    def _share_entry_get(self, path: str, query: str) -> None:
        """GET /s/<token>: serves the interactive SharePage to browsers, or direct Agent-friendly
        Markdown/JSON when requested via Accept header, CLI User-Agent, or ?format=md|json|txt."""
        token = path[len("/s/"):].split("/", 1)[0]
        fmt = self._share_wants_format(query, default_html=True)
        if fmt == "html":
            # Keep backwards-compatible behavior: serve SPA shell without requiring token lookup
            # here (SharePage fetches /api/share/<token> and renders a friendly expiry screen).
            extra_headers = {}
            if token:
                extra_headers["X-Kore-Share-Api"] = f"/api/share/{token}"
                extra_headers["Link"] = f"</api/share/{token}>; rel=\"describedby\""
            self._send_static(
                os.path.join(HERE, "index.html"),
                "text/html; charset=utf-8",
                "no-cache",
                extra_headers=extra_headers or None,
            )
            return
        rec = SHARES.lookup(token)
        if rec is None:
            if fmt == "json":
                self._json(404, {"ok": False, "error": "share link is invalid or has expired"})
            else:
                self._send(404, b"# Share Link Invalid or Expired\n", "text/markdown; charset=utf-8")
            return
        self._share_export_response(rec, token, query, fmt=fmt)

    def _share_auth(self, path: str):
        """(record, token, rest-of-path) for /api/share/<token>[/<rest>], or (None, "", "") after 404.
        One answer for unknown, expired and revoked: a probe learns nothing."""
        tail = path[len("/api/share/"):]
        token, _, rest = tail.partition("/")
        rec = SHARES.lookup(token)
        if rec is None:
            self._json(404, {"ok": False, "error": "share link is invalid or has expired"})
            return None, "", ""
        return rec, token, rest

    def _share_who(self, rec) -> str:
        return f"share:{rec['id']}:{self.client_address[0]}"

    def _share_info_payload(self, rec: dict, token: str, *, include_live_meta: bool = True) -> dict:
        labels = _labels_load()
        eng = state_mod.bridge()
        prefix = getattr(eng, "TMUX_PREFIX", "kore-")
        key = f"{rec['node_ip']}/{rec['name']}"
        display = (labels["sessions"].get(key) or {}).get("name") or (
            rec["name"][len(prefix):] if rec["name"].startswith(prefix) else rec["name"])
        node = (labels["nodes"].get(rec["node_ip"]) or {}).get("name") or rec["node_ip"]
        can_chat = rec["scope"] == "chat"
        can_r_chat = shares_mod.can_read_chat(rec)
        can_r_term = shares_mod.can_read_terminal(rec)
        api_path = f"/api/share/{token}"
        endpoints: dict[str, str] = {
            "info": api_path,
            "export_md": f"{api_path}/export?format=md",
            "export_json": f"{api_path}/export?format=json",
        }
        if can_r_chat:
            endpoints["chat_history"] = f"{api_path}/chat?limit=80"
            endpoints["chat_markdown"] = f"{api_path}/chat?limit=80&format=md"
            endpoints["chat_delta"] = f"{api_path}/chat/delta?offset=0&inode=0"
            endpoints["chat_subagent"] = f"{api_path}/chat/subagent?agent_id=<id>"
        if can_r_term:
            endpoints["terminal_read"] = f"{api_path}/read?ansi=0&lines=200"
            endpoints["terminal_text"] = f"{api_path}/read?ansi=0&format=txt"
        if can_chat:
            endpoints["send"] = f"{api_path}/send"
            endpoints["job"] = f"{api_path}/job?id=<job_id>"

        provider = ""
        runtime = ""
        status = ""
        transcript_bound: bool | None = None
        if include_live_meta and can_r_chat:
            try:
                ch = koreops.chat_history(rec["node_ip"], rec["name"], limit=1)
                if ch.get("ok"):
                    provider = str(ch.get("provider") or "")
                    runtime = str(ch.get("runtime") or "")
                    status = str(ch.get("status") or "")
                    transcript_bound = bool(ch.get("transcript_bound"))
            except Exception:  # noqa: BLE001
                pass
        if include_live_meta and not status and can_r_term:
            try:
                st = koreops.read_verb("status", rec["node_ip"], rec["name"], who=self._share_who(rec))
                if st.get("ok"):
                    status = str(st.get("state") or "")
            except Exception:  # noqa: BLE001
                pass

        guide_parts = [
            f"Shared Kore session '{display}' on node '{node}' (mode={rec['mode']}, scope={rec['scope']}).",
            "GET /export?format=md for a concise Markdown snapshot.",
        ]
        if can_r_chat:
            guide_parts.append("GET /chat?limit=80 for structured ChatEvent v1 JSON (or &format=md); poll /chat/delta for updates.")
        if can_r_term:
            guide_parts.append("GET /read?ansi=0&format=txt for plain-text terminal screen.")
        if can_chat:
            guide_parts.append("POST /send with JSON {\"message\": \"...\", \"wait\": true} to send a prompt (multiline supported) and wait for reply.")

        return {
            "ok": True,
            "schema_version": 2,
            **SHARES.public(rec),
            "session": display,
            "node": node,
            "can_chat": can_chat,
            "can_read_chat": can_r_chat,
            "can_read_terminal": can_r_term,
            "provider": provider,
            "runtime": runtime,
            "status": status,
            "transcript_bound": transcript_bound,
            "endpoints": endpoints,
            "agent_guide": " ".join(guide_parts),
        }

    def _share_export_response(self, rec: dict, token: str, query: str, *, fmt: str = "md") -> None:
        qs = parse_qs(query)
        limit = _qint((qs.get("limit") or ["80"])[0], 80, 1, 500)
        lines = _qint((qs.get("lines") or ["200"])[0], 200, 1, 2000)
        inc_think = (qs.get("include_thinking") or ["0"])[0] in ("1", "true", "yes")
        info = self._share_info_payload(rec, token, include_live_meta=False)

        chat_data: dict | None = None
        term_data: dict | None = None
        if shares_mod.can_read_chat(rec):
            try:
                ch = koreops.chat_history(rec["node_ip"], rec["name"], limit=limit)
                if ch.get("ok"):
                    chat_data = ch
                    info["provider"] = str(ch.get("provider") or "")
                    info["runtime"] = str(ch.get("runtime") or "")
                    info["status"] = str(ch.get("status") or "")
                    info["transcript_bound"] = bool(ch.get("transcript_bound"))
            except koreops.KoreOpsError:
                chat_data = None
        if shares_mod.can_read_terminal(rec):
            try:
                tr = koreops.read_verb(
                    "read", rec["node_ip"], rec["name"],
                    who=self._share_who(rec), lines=lines, ansi=False, screen=False,
                )
                if tr.get("ok"):
                    term_data = tr
                    if not info["status"]:
                        info["status"] = str(tr.get("state") or "")
            except koreops.KoreOpsError:
                term_data = None

        if fmt == "json":
            payload: dict = {**info}
            if chat_data is not None:
                payload["chat"] = chat_data
            if term_data is not None:
                payload["terminal"] = {
                    k: term_data.get(k) for k in ("ok", "output", "cols", "rows", "state", "error")
                }
            self._json(200, payload)
            return

        origin = self._share_origin()
        api_base = f"{origin}/api/share/{token}" if origin else f"/api/share/{token}"
        md = shares_mod.render_share_markdown(
            info,
            chat_data=chat_data,
            terminal_data=term_data,
            api_base=api_base,
            include_thinking=inc_think,
        )
        ctype = "text/plain; charset=utf-8" if fmt == "txt" else "text/markdown; charset=utf-8"
        self._send(200, md.encode("utf-8"), ctype, headers={
            "Cache-Control": "no-store",
            "X-Kore-Share-Api": f"/api/share/{token}",
            "X-Kore-Share-Mode": rec["mode"],
            "X-Kore-Share-Scope": rec["scope"],
        })

    def _share_get(self, path: str, query: str) -> None:
        rec, token, rest = self._share_auth(path)
        if rec is None:
            return
        qs = parse_qs(query)
        one = lambda k, d="": (qs.get(k) or [d])[0]
        try:
            if rest == "":
                fmt = self._share_wants_format(query, default_html=False)
                if fmt in ("md", "txt"):
                    self._share_export_response(rec, token, query, fmt=fmt)
                    return
                self._json(200, self._share_info_payload(rec, token))
            elif rest == "export":
                fmt = self._share_wants_format(query, default_html=False)
                if not one("format") and "application/json" not in (self.headers.get("Accept") or "").lower():
                    fmt = "md"
                self._share_export_response(rec, token, query, fmt=fmt)
            elif rest == "read":
                if not shares_mod.can_read_terminal(rec):
                    self._json(403, {"ok": False, "refused": "this share link does not include terminal access"})
                    return
                fmt = self._share_wants_format(query, default_html=False)
                lines = _qint(one("lines", "200"), 200, 1, 2000)
                ansi = one("ansi", "1") != "0" and fmt == "json"
                screen_only = one("screen", "1") != "0" and fmt == "json"
                r = koreops.read_verb(
                    "read", rec["node_ip"], rec["name"],
                    who=self._share_who(rec), lines=lines, ansi=ansi, screen=screen_only,
                )
                if fmt in ("txt", "md"):
                    txt = shares_mod.strip_ansi(str(r.get("output") or ""))
                    if fmt == "md":
                        txt = f"```text\n{txt.rstrip()}\n```\n"
                        self._send(200, txt.encode("utf-8"), "text/markdown; charset=utf-8",
                                   headers={"Cache-Control": "no-store"})
                    else:
                        self._send(200, txt.encode("utf-8"), "text/plain; charset=utf-8",
                                   headers={"Cache-Control": "no-store"})
                    return
                self._json(200, {k: r.get(k) for k in ("ok", "output", "cols", "rows", "state",
                                                       "cursor_x", "cursor_y", "error")})
            elif rest == "chat":
                if not shares_mod.can_read_chat(rec):
                    self._json(403, {"ok": False, "refused": "this share link does not include conversation access"})
                    return
                bo_raw = one("before_offset", "")
                bo = _qint(bo_raw, 0, 0, 10_000_000_000) if bo_raw != "" else None
                limit = _qint(one("limit", "80"), 80, 1, 500)
                r = koreops.chat_history(rec["node_ip"], rec["name"], limit=limit, before_offset=bo)
                fmt = self._share_wants_format(query, default_html=False)
                if fmt in ("md", "txt"):
                    inc_think = one("include_thinking", "0") in ("1", "true", "yes")
                    md = shares_mod.render_chat_events_markdown(
                        list(r.get("events") or []), include_thinking=inc_think,
                    ) + "\n"
                    ctype = "text/plain; charset=utf-8" if fmt == "txt" else "text/markdown; charset=utf-8"
                    self._send(200, md.encode("utf-8"), ctype, headers={"Cache-Control": "no-store"})
                    return
                self._json(200, r)
            elif rest == "chat/delta":
                if not shares_mod.can_read_chat(rec):
                    self._json(403, {"ok": False, "refused": "this share link does not include conversation access"})
                    return
                r = koreops.chat_delta(
                    rec["node_ip"], rec["name"],
                    offset=_qint(one("offset", "0"), 0, 0, 10_000_000_000),
                    inode=_qint(one("inode", "0"), 0, 0, 10_000_000_000_000),
                    after_seq=_qint(one("after_seq", "0"), 0, 0, 10_000_000_000),
                )
                self._json(200, r)
            elif rest == "chat/subagent":
                if not shares_mod.can_read_chat(rec):
                    self._json(403, {"ok": False, "refused": "this share link does not include conversation access"})
                    return
                bo_raw = one("before_offset", "")
                bo = _qint(bo_raw, 0, 0, 10_000_000_000) if bo_raw != "" else None
                r = koreops.chat_subagent_history(
                    rec["node_ip"], rec["name"], one("agent_id", ""),
                    limit=_qint(one("limit", "80"), 80, 1, 500),
                    before_offset=bo,
                )
                self._json(200, r)
            elif rest == "job":
                j = koreops.job(one("id", ""))
                if not j or j.get("who", "").split(":")[:2] != ["share", rec["id"]]:
                    self._json(404, {"ok": False, "error": "no such job for this share"})
                    return
                self._json(200, self._share_job_view({**j, "_message": _SHARE_MSGS.get(j["id"], "")}))
            else:
                self._json(404, {"ok": False, "error": "unknown share endpoint"})
        except koreops.KoreOpsError as exc:
            self._json(403, {"ok": False, "refused": str(exc)})

    def _share_job_view(self, j: dict) -> dict:
        res = j.get("result") or {}
        screen = str(res.get("output") or "")
        done = j.get("state") in ("done", "failed")
        out = {"ok": j.get("ok") is not False, "job_id": j.get("id"), "done": done,
               "job_state": j.get("state"), "error": j.get("error") or ""}
        if done:
            # agent state after the turn: idle (answered), waiting (stopped on a prompt
            # only the owner can answer), timeout (still working; poll /read)
            out.update(agent_state=res.get("state"), screen=screen,
                       reply=shares_mod.reply_after(screen, str(j.get("_message") or "")))
        return out

    def _share_post(self, path: str, raw: bytes) -> None:
        """POST /api/share/<token>/send {message|text, wait=true, timeout=600}: send a message
        (single- or multi-line) to the shared session. wait=true waits until the turn settles and
        returns {reply, chat_reply?, screen?, agent_state}; wait=false returns immediately."""
        rec, _token, rest = self._share_auth(path)
        if rec is None:
            return
        if rest != "send":
            self._json(404, {"ok": False, "error": "unknown share endpoint"})
            return
        if rec["scope"] != "chat":
            self._json(403, {"ok": False, "refused": "this share link is read-only"})
            return
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        msg = (body.get("message") if isinstance(body, dict) else None)
        if msg is None and isinstance(body, dict):
            msg = body.get("text")
        if not isinstance(msg, str) or not msg.strip():
            self._json(400, {"ok": False, "error": "message must be a non-empty string"})
            return
        if not SHARES.chat_allowed(rec["id"]):
            self._json(429, {"ok": False, "refused":
                             f"rate limit: {shares_mod.CHAT_PER_MINUTE} messages a minute per link"})
            return
        wait = body.get("wait", True) is not False
        timeout = max(10, min(int(body.get("timeout") or 600), 1800))

        # Use unified chat_send for multiline prompts or chat-only shares (supports structured
        # sessions, native-pty, and tmux bracketed-paste multiline delivery cleanly).
        use_chat_send = ("\n" in msg) or (rec.get("mode") == "chat")
        if not use_chat_send and shares_mod.can_read_chat(rec):
            try:
                ch_probe = koreops.chat_history(rec["node_ip"], rec["name"], limit=1)
                if ch_probe.get("ok") and ch_probe.get("runtime") == "structured":
                    use_chat_send = True
            except Exception:  # noqa: BLE001
                pass

        if use_chat_send:
            sent_at = time.time()
            try:
                res = ORCHESTRATOR.dispatch(
                    "chat.send",
                    rec["node_ip"],
                    koreops.full_name(rec["name"]),
                    {"text": msg},
                    command_id=str(body.get("command_id") or ""),
                    who=self._share_who(rec),
                    sync=True,
                )
            except ValueError as exc:
                self._json(400, {"ok": False, "error": str(exc)})
                return
            except koreops.KoreOpsError as exc:
                self._json(403, {"ok": False, "refused": str(exc)})
                return
            if not res.get("ok"):
                self._json(502, {"ok": False, "error": str(res.get("error") or "send failed")})
                return
            if not wait:
                self._json(202, {"ok": True, "done": False, "runtime": res.get("runtime", "")})
                return
            deadline = time.time() + timeout
            seen_busy = False
            last_status = "busy"
            chat_reply = ""
            while time.time() < deadline:
                time.sleep(1.2)
                try:
                    ch = koreops.chat_history(rec["node_ip"], rec["name"], limit=20)
                except Exception:  # noqa: BLE001
                    continue
                if not ch.get("ok"):
                    continue
                st = str(ch.get("status") or "idle")
                last_status = st
                evs = list(ch.get("events") or [])
                reply_cand = shares_mod.extract_latest_assistant_reply(evs, after_ts=sent_at)
                if st == "busy":
                    seen_busy = True
                if st == "waiting":
                    chat_reply = reply_cand
                    break
                if st == "idle" and (reply_cand or (seen_busy and time.time() - sent_at > 2.5) or time.time() - sent_at > 6.0):
                    chat_reply = reply_cand
                    break
            screen = ""
            if shares_mod.can_read_terminal(rec):
                try:
                    tr = koreops.read_verb(
                        "read", rec["node_ip"], rec["name"],
                        who=self._share_who(rec), lines=200, ansi=False, screen=False,
                    )
                    if tr.get("ok"):
                        screen = str(tr.get("output") or "")
                except Exception:  # noqa: BLE001
                    pass
            out_resp: dict = {
                "ok": True,
                "done": last_status != "busy",
                "agent_state": last_status,
                "reply": chat_reply or (shares_mod.reply_after(screen, msg) if screen else ""),
            }
            if chat_reply:
                out_resp["chat_reply"] = chat_reply
            if screen:
                out_resp["screen"] = screen
            self._json(200, out_resp)
            return

        try:
            # Backwards-compatible single-line tmux write door with job tracking.
            j = koreops.submit("send", rec["node_ip"], rec["name"], who=self._share_who(rec),
                               message=msg, wait=True, timeout=timeout)
        except koreops.KoreOpsError as exc:
            self._json(403, {"ok": False, "refused": str(exc)})
            return
        jid = j.get("id")
        if jid:
            _SHARE_MSGS[jid] = msg
            while len(_SHARE_MSGS) > 500:
                del _SHARE_MSGS[next(iter(_SHARE_MSGS))]
        if not wait or not jid:
            self._json(202, {"ok": True, "job_id": jid})
            return
        sent_at = time.time()
        deadline = time.time() + timeout + 30
        while time.time() < deadline:
            cur = koreops.job(jid)
            if cur and cur.get("state") in ("done", "failed"):
                view = self._share_job_view({**cur, "_message": msg})
                if shares_mod.can_read_chat(rec):
                    try:
                        ch = koreops.chat_history(rec["node_ip"], rec["name"], limit=20)
                        if ch.get("ok"):
                            cr = shares_mod.extract_latest_assistant_reply(
                                list(ch.get("events") or []), after_ts=sent_at,
                            )
                            if cr:
                                view["chat_reply"] = cr
                                view["reply"] = cr
                    except Exception:  # noqa: BLE001
                        pass
                self._json(200, view)
                return
            time.sleep(1.0)
        self._json(200, {"ok": True, "job_id": jid, "done": False,
                         "note": "still running; poll /api/share/<token>/job?id=<job_id>"})

    def _labels_endpoint(self, raw: bytes) -> None:
        """POST {kind: "node"|"session", key, name, icon}. Empty name AND icon = reset."""
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        try:
            labels = _labels_set(str(body.get("kind") or ""), str(body.get("key") or ""),
                                 str(body.get("name") or ""), str(body.get("icon") or ""))
        except ValueError as exc:
            self._json(400, {"ok": False, "error": str(exc)})
            return
        self._json(200, {"ok": True, "labels": labels})
        try:
            r = _build_roster_snapshot(scan="cluster", force=False)
            if r.get("ok") is not False:
                BROKER.publish_roster(r, force=True)
        except Exception:  # noqa: BLE001
            pass

    def _config_endpoint(self, raw: bytes) -> None:
        """POST platform config. Only _CONFIG_KEYS are honored; returns the stored config."""
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        self._json(200, {"ok": True, "config": _config_set(body)})

    _FS_WRITE_ROUTES = {"mkdir": "mkdir", "rename": "rename", "delete": "delete",
                        "upload": "put"}
    """URL route -> koreops fs op. `upload` is the chunked `put` (base64 bytes, append flag);
    the other three carry just paths. The route name is what `confirm` names, so the browser
    confirms exactly the endpoint it POSTs to."""

    def _fs_write_endpoint(self, path: str, raw: bytes) -> None:
        """POST /api/kore/fs/{mkdir,rename,delete,upload}. Bearer already checked by do_POST.

        confirm = `fs-<route>:<node_ip>:<path>` — a write must name its own target, the same
        discipline as the tmux verbs, keyed by path. Params are whitelisted to the fs shape
        (path/dst/data/append); koreops.fs_write runs the same _validate-style gate and the
        node's fixed script enforces roots + deny."""
        route = path.rsplit("/", 1)[1]
        op = self._FS_WRITE_ROUTES.get(route)
        if op is None:
            self._json(404, {"ok": False, "error": f"no fs write endpoint {path!r}"})
            return
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        node_ip, pth = str(body.get("node_ip") or ""), str(body.get("path") or "")
        want = f"fs-{route}:{node_ip}:{pth}"
        if str(body.get("confirm") or "") != want:
            self._json(400, {"ok": False, "error": f"confirm must equal {want!r}",
                             "hint": "a file write has to name its own target path"})
            return
        params = {k: body[k] for k in ("path", "dst", "data", "append") if k in body}
        try:
            self._json(200, koreops.fs_write(node_ip, op, params, who=self._who()))
        except koreops.KoreOpsError as exc:
            self._json(403, {"ok": False, "refused": str(exc)})

    _NODE_ACTIONS = ("restart", "upgrade")  # mirrors koreops.NODE_ACTIONS

    def _node_action_cmd(self, target: str, action: str, self_ip: str, version: str) -> str:
        """The FIXED command for a lifecycle action, detached from the agent/board it replaces.

        `kore upgrade` only swaps files on disk; the restart that follows is what applies them.
        The whole thing is `setsid`-detached with a 1s delay so SIGTERM'ing the current agent /
        board — which is servicing this very call — cannot take the relaunch down with it. No
        request text enters the command except a semver-validated `version`. The client rejoin
        line carries the agent token (held only by the server), so a client never needs it on
        disk."""
        join = (f"kore client --server {self_ip}:{PORT} --token {KORE_AGENT_TOKEN}"
                if KORE_AGENT_TOKEN else "")
        ver = f" --version {version}" if version else ""
        # `kore upgrade` reaches github.com; on an intranet node that needs the configured
        # proxy, prepended only to the upgrade step (the rejoin/restart stays proxy-free).
        px = _proxy_cmd_prefix() if action == "upgrade" else ""
        if target == "server":
            inner = ("kore server --restart" if action == "restart"
                     else f"{px}kore upgrade{ver} && kore server --restart")
        else:
            if not join:
                return ""
            inner = join if action == "restart" else f"{px}kore upgrade{ver} && {join}"
        payload = f'sleep 1; {inner} >> "$HOME/.kore/action.log" 2>&1'
        return f"setsid sh -c {shlex.quote(payload)} </dev/null >/dev/null 2>&1 &"

    def _pty_promote_endpoint(self, raw: bytes) -> None:
        """POST /api/kore/pty/promote {node_ip, name, confirm}. Bearer already verified."""
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        node_ip = str(body.get("node_ip") or "")
        name = str(body.get("name") or "")
        want = f"pty-promote:{node_ip}:{koreops.full_name(name) if name else ''}"
        if str(body.get("confirm") or "") != want:
            self._json(400, {"ok": False, "error": f"confirm must equal {want!r}",
                             "hint": "a write has to name its own target"})
            return
        try:
            res = koreops.pty_promote(node_ip, name, who=self._who())
            self._json(200 if res.get("ok") else 400, res)
            if res.get("ok"):
                _trigger_roster_broadcast(delay_s=0.0, force=True)
        except koreops.KoreOpsError as exc:
            self._json(403, {"ok": False, "refused": str(exc)})

    def _notify_test_endpoint(self, raw: bytes) -> None:
        """POST /api/kore/notify/test {channel_id?}. Synchronously tests configured webhook channels."""
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        cfg = _config_load()
        ncfg = body.get("config") if isinstance(body.get("config"), dict) else (cfg.get("notifications") or {})
        cid = str(body.get("channel_id") or "").strip() or None
        results = NOTIFIER.dispatch_event(
            ncfg,
            event="waiting",
            title="[Kore] 测试提醒 · 连接正常",
            body="这是一条来自 Kore 服务端通知引擎的测试消息，收到即说明离网/强提醒渠道配置成功。",
            base_url=TUNNEL.active_base_url(cfg.get("remote_access") or {}),
            channel_id=cid,
            sync=True,
        )
        if not results:
            self._json(400, {"ok": False, "error": "没有可测试的已启用通知渠道（请先填写 Webhook URL）", "results": []})
            return
        all_ok = all(r.get("ok") for r in results)
        self._json(200, {"ok": all_ok, "results": results, "history": NOTIFIER.history()})

    def _remote_post_endpoint(self, path: str, raw: bytes) -> None:
        """POST /api/kore/remote/{config,start,stop,pair}. Bearer already verified."""
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        action = path.rsplit("/", 1)[1]
        if action == "config":
            cfg = _config_set({"remote_access": body})
            self._json(200, TUNNEL.status(cfg.get("remote_access") or {}))
            return
        if action == "stop":
            TUNNEL.stop()
            cfg = _config_load()
            self._json(200, TUNNEL.status(cfg.get("remote_access") or {}))
            return
        if action == "start":
            if body:
                cfg = _config_set({"remote_access": body})
            else:
                cfg = _config_load()
            try:
                st = TUNNEL.start(cfg.get("remote_access") or {})
                self._json(200, st)
            except ValueError as exc:
                self._json(400, {"ok": False, "error": str(exc)})
            return
        if action == "pair":
            cfg = _config_load()
            ttl = _qint(body.get("ttl_s"), 300, 30, 1800)
            self._json(200, TUNNEL.mint_pair_code(cfg.get("remote_access") or {}, ttl_s=ttl))
            return
        self._json(404, {"ok": False, "error": f"unknown remote action {action!r}"})

    def _command_endpoint(self, raw: bytes) -> None:
        """POST /api/kore/command — unified idempotent CommandBus entrypoint.

        Body: {command_id?, command_type, node_ip, name, payload, confirm, sync?}
        `confirm` must equal `command:<command_type>:<node_ip>:<full_name>`.
        """
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        cmd_type = str(body.get("command_type") or "").strip()
        node_ip = str(body.get("node_ip") or body.get("ip") or "")
        name = str(body.get("name") or "")
        full = koreops.full_name(name) if name else ""
        want = f"command:{cmd_type}:{node_ip}:{full}"
        if str(body.get("confirm") or "") != want:
            self._json(400, {"ok": False, "error": f"confirm must equal {want!r}"})
            return
        try:
            res = ORCHESTRATOR.dispatch(
                cmd_type,
                node_ip,
                full,
                body.get("payload") if isinstance(body.get("payload"), dict) else {},
                command_id=str(body.get("command_id") or ""),
                who=self._who(),
                sync=bool(body.get("sync", True)),
            )
            code = int(res.get("status_code") or (200 if res.get("ok") else 400))
            self._json(code, res)
        except ValueError as exc:
            self._json(400, {"ok": False, "error": str(exc)})
        except koreops.KoreOpsError as exc:
            self._json(403, {"ok": False, "refused": str(exc)})

    def _chat_write_endpoint(self, path: str, raw: bytes) -> None:
        """POST /api/kore/chat/{send,cancel,permission,handoff,set_mode,set_model,compact,steer,queue}.

        Bearer already verified. All chat & queue writes flow through `ORCHESTRATOR.dispatch(...)`
        so every action is lane-serialized, recorded in `command_receipts`/`outbox_effects`,
        and broadcast live to subscribed clients via `ProjectionBroker`.
        """
        action = path[len("/api/kore/chat/"):]
        if action not in (
            "send",
            "cancel",
            "permission",
            "handoff",
            "set_mode",
            "set_model",
            "compact",
            "steer",
            "queue",
        ):
            self._json(404, {"ok": False, "error": f"no chat write endpoint {path!r}"})
            return
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        node_ip = str(body.get("node_ip") or "")
        name = str(body.get("name") or "")
        full = koreops.full_name(name) if name else ""
        want = f"chat-{action}:{node_ip}:{full}"
        alt_want = f"chat-{action.replace('_', '-')}:{node_ip}:{full}"
        given_confirm = str(body.get("confirm") or "")
        if given_confirm not in (want, alt_want):
            self._json(400, {"ok": False, "error": f"confirm must equal {want!r}",
                             "hint": "a write has to name its own target"})
            return
        cmd_id = str(body.get("command_id") or "")
        try:
            if action == "queue":
                op = str(body.get("op") or "enqueue").strip().lower()
                q_map = {
                    "enqueue": "queue.enqueue",
                    "update": "queue.update",
                    "delete": "queue.delete",
                    "move": "queue.move",
                    "clear": "queue.clear",
                    "steer_now": "queue.steer_now",
                }
                cmd_type = q_map.get(op)
                if not cmd_type:
                    self._json(400, {"ok": False, "error": f"unknown queue op {op!r}"})
                    return
                res = ORCHESTRATOR.dispatch(
                    cmd_type, node_ip, full, body, command_id=cmd_id, who=self._who(), sync=True,
                )
            else:
                res = ORCHESTRATOR.dispatch(
                    f"chat.{action}", node_ip, full, body, command_id=cmd_id, who=self._who(), sync=True,
                )
            code = int(res.get("status_code") or (200 if res.get("ok") else 400))
            self._json(code, res)
        except ValueError as exc:
            self._json(400, {"ok": False, "error": str(exc)})
        except koreops.KoreOpsError as exc:
            self._json(403, {"ok": False, "refused": str(exc)})

    def _node_action_endpoint(self, path: str, raw: bytes) -> None:
        """POST /api/kore/{node,server}/{restart,upgrade}. Bearer already checked by do_POST.

        confirm = `node-<action>:<node_ip>` for a client, `server-<action>` for this board — a
        privileged action must name its own target, the same discipline as every write. NOT a
        new permission boundary (a WB-token holder already drives every pane via /exec); the
        fence is the agent token + a fixed, server-built command + koreops' policy toggle and
        audit. The call may come back as 'dispatched' with a dropped connection — a restart
        replaces the agent mid-call; the frontend polls the roster for re-registration."""
        parts = path.strip("/").split("/")       # api / kore / {node|server} / {action}
        target = parts[2] if len(parts) > 2 else ""
        action = parts[3] if len(parts) > 3 else ""
        if target not in ("node", "server") or action not in self._NODE_ACTIONS:
            self._json(404, {"ok": False, "error": f"no node endpoint {path!r}"})
            return
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        self_ip = state_mod.bridge()._local_node_ip()
        if target == "server":
            node_ip, want = self_ip, f"server-{action}"
        else:
            node_ip = str(body.get("node_ip") or "")
            want = f"node-{action}:{node_ip}"
            if not node_ip:
                self._json(400, {"ok": False, "error": "node_ip required"})
                return
            if node_ip == self_ip:
                self._json(400, {"ok": False,
                                 "error": "this board is the server; use /api/kore/server/*"})
                return
        if str(body.get("confirm") or "") != want:
            self._json(400, {"ok": False, "error": f"confirm must equal {want!r}",
                             "hint": "a lifecycle action has to name its own target"})
            return
        version = str(body.get("version") or "").strip()
        if version and not re.match(r"^v?\d+\.\d+\.\d+$", version):
            self._json(400, {"ok": False, "error": f"bad version {version!r}"})
            return
        cmd = self._node_action_cmd(target, action, self_ip, version)
        if not cmd:
            self._json(400, {"ok": False, "error": "no agent token configured on this board; "
                                                    "cannot build a client rejoin command"})
            return
        try:
            self._json(202, koreops.node_action(action, node_ip, cmd, kind=target,
                                                 who=self._who(), timeout=20))
        except koreops.KoreOpsError as exc:
            self._json(403, {"ok": False, "refused": str(exc)})

    def _agents_register_endpoint(self, raw: bytes) -> None:
        """Client agent → server registry push: the one door a client joins through.

        Authenticated by KORE_AGENT_TOKEN as a Bearer header — a trust domain distinct from
        the WB token, so a browser token can never register an agent and an agent token
        can never drive a pane. REFUSED outright when no agent token is configured: this
        endpoint writes an `agent_url` that later receives `/exec`, so an unauthenticated
        door here is remote code execution on whatever that URL points at. The bridge
        stamps its own clock (see `_agents_register`), so a skewed node cannot pin a stale
        record.
        """
        if not KORE_AGENT_TOKEN:
            self._json(503, {"ok": False,
                             "error": "agent registration disabled: set KORE_AGENT_TOKEN "
                                      "on the bridge to enable the register-push door"})
            return
        hdr = self.headers.get("Authorization", "")
        if not (hdr.startswith("Bearer ") and _ct_eq(hdr[7:].strip(), KORE_AGENT_TOKEN)):
            self._json(401, {"ok": False, "error": "unauthorized: agent token required"})
            return
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        node_ip = str(body.get("node_ip") or "")
        agent_url = str(body.get("agent_url") or "")
        sessions = body.get("sessions")
        if not _IP_RE.match(node_ip) or not agent_url.startswith(("http://", "https://")):
            self._json(400, {"ok": False,
                             "error": "need node_ip (dotted quad) + http(s) agent_url"})
            return
        reachable, reach_error = _probe_agent(node_ip, agent_url,
                                              f"{body.get('pid')}:{body.get('started_at')}")
        rec = _agents_register(node_ip, agent_url,
                               sessions if isinstance(sessions, list) else [],
                               {"reachable": reachable, "reach_error": reach_error,
                                "hostname": str(body.get("hostname") or "")[:64],
                                # the agent's own process identity — surfaced on the roster node
                                # so the dashboard can confirm a "restart agent" actually bounced
                                # it (started_at changes when the agent process is replaced).
                                "started_at": body.get("started_at"), "pid": body.get("pid")})
        self._json(200, {"ok": True, "node_ip": node_ip, "record": rec,
                         "reachable": reachable, "reach_error": reach_error})
        _trigger_roster_broadcast(delay_s=0.0, force=True)

    def _fault(self) -> None:
        """500 的出口：traceback 进 stderr（日志里要看得到），回给调用方的只有一个短编号。

        原来回的是 `{"error": tb[-2000:]}` —— 两千字符的源码路径、行号和上下文，发给任何
        能触达一个 500 的人。板子绑 0.0.0.0，而且 500 曾经 trivially 可达（`lines=abc`，
        见 _qint）。编号把两边对得上：日志里那一条以同一个编号开头。
        （2026-10-12 review 的 #7）"""
        ref = secrets.token_hex(4)
        sys.stderr.write(f"[workbench] error ref={ref}\n" + traceback.format_exc())
        self._json(500, {"error": "internal error", "ref": ref})


class Server(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True
    # listen() backlog. The stdlib default is 5: a page load from a few browsers plus client
    # heartbeats overflows it, and the kernel then silently drops SYNs — the peer retries
    # after 1s/3s/7s, which reads as random multi-second stalls or "Connection timed out".
    request_queue_size = 128


if __name__ == "__main__":
    extra = [p for p in ALSO if p != PORT]
    sys.stderr.write(
        f"[workbench] listening on http://{HOST}:{PORT} (token auth; token in {TOKEN_FILE})"
        + (f" + also {extra} (same process, same state)\n" if extra else "\n")
    )
    # The server is also a worker: its own host is a routable node the engine runs
    # locally, so it is always in the roster even before any client joins. Name it once
    # at startup so the self row's node_ip is visible in the log.
    try:
        _self_ip = state_mod.bridge()._local_node_ip()
        sys.stderr.write(f"[workbench] this host is the server's own worker node "
                         f"{_self_ip} (clients join via POST /api/agents/register)\n")
    except Exception:  # noqa: BLE001 - a logging nicety must never block startup
        pass
    # Start background supervisor for auto-dispatching queued runs & server-side notifications.
    threading.Thread(
        target=_background_supervisor_loop,
        name="kore-supervisor",
        daemon=True,
    ).start()
    # Auto-start managed tunnel if user enabled remote_access.auto_start
    try:
        _rcfg = _config_load().get("remote_access") or {}
        if _rcfg.get("auto_start") and _rcfg.get("mode") in ("ssh_reverse", "cloudflared"):
            TUNNEL.start(_rcfg)
    except Exception as _exc:  # noqa: BLE001
        sys.stderr.write(f"[workbench] remote tunnel auto_start skipped: {_exc}\n")
    # 副口在守护线程里 serve_forever：主口留在主线程，Ctrl-C / SIGTERM 的行为一个字不变，
    # 副口跟着进程一起走（daemon=True），不会把一个空壳监听留在那儿骗 health 探针。
    for p in extra:
        threading.Thread(target=Server((HOST, p), Handler).serve_forever,
                         name=f"listen-{p}", daemon=True).start()
    Server((HOST, PORT), Handler).serve_forever()
