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
import collections
import concurrent.futures
import errno
import fcntl
import fnmatch
import gzip
import hashlib
import hmac
import http.server
import importlib.util
import inspect
import io
import ipaddress
import json
import math
import os
import posixpath
import queue
import re
import secrets
import select
import shlex
import shutil
import socket
import socketserver
import stat
import struct
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import traceback
import zlib
from urllib.parse import parse_qs, quote, unquote, urlsplit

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
from kore.contracts.schema import (  # noqa: E402
    ACTIVITY_PRIORITY_RANK,
    API_REVISION,
    PROTOCOL_VERSION,
    ServerCapabilities,
)
from kore.orchestration import Orchestrator, ProjectionBroker  # noqa: E402
from kore.orchestration.broker import (  # noqa: E402
    SLOW_CONSUMER_CLOSE_CODE,
    SLOW_CONSUMER_CLOSE_REASON,
)
from kore.providers import create_default_registry  # noqa: E402
from kore.workbench import help_schema as help_schema_mod  # noqa: E402
from kore.workbench import layout_ops as layout_ops_mod  # noqa: E402
from kore.workbench.ws_outbox import (  # noqa: E402
    PRIO_BACKGROUND_TERM,
    PRIO_CONTROL_EVENTS,
    PRIO_CRITICAL,
    PRIO_FOCUSED_TERM,
    WsOutbox,
    _force_close_ws_socket,
    configure_ws_socket,
    ws_build_frame,
    ws_close_payload,
    ws_xor_mask,
)

# Defensive imports from sibling streams (`pty-core-eng`, `multihost-eng`) with
# spec-exact stdlib fallbacks so isolated and merged runs both work seamlessly.
try:
    from kore.protocols.binary_wire import (  # noqa: E402
        FTYPE_AUDIO_PCM,
        FTYPE_TERM_APC_EVENT,
        FTYPE_TERM_DATA,
        FTYPE_TERM_INPUT,
        FTYPE_TERM_RESUME_ACK,
        FTYPE_TERM_RESUME_REQ,
        FTYPE_TERM_SEQ_GAP,
        FTYPE_TERM_SNAPSHOT,
        HEADER_FMT,
        HEADER_SIZE,
        WIRE_VERSION,
        decode_apc_event,
        decode_snapshot,
        encode_apc_event,
        encode_snapshot,
        generate_apc_nonce,
        pack_frame,
        unpack_frame,
    )
except ImportError:
    WIRE_VERSION = 1
    HEADER_FMT = "!BBHQ"
    HEADER_SIZE = 12
    FTYPE_TERM_DATA = 0x01
    FTYPE_TERM_SNAPSHOT = 0x02
    FTYPE_TERM_INPUT = 0x03
    FTYPE_TERM_RESUME_REQ = 0x04
    FTYPE_TERM_RESUME_ACK = 0x05
    FTYPE_TERM_SEQ_GAP = 0x06
    FTYPE_TERM_APC_EVENT = 0x07
    FTYPE_AUDIO_PCM = 0x08

    def pack_frame(ftype: int, sub_id: int, seq: int, payload: bytes = b"") -> bytes:
        return struct.pack(HEADER_FMT, WIRE_VERSION, int(ftype) & 0xFF, int(sub_id) & 0xFFFF, int(seq) & 0xFFFFFFFFFFFFFFFF) + bytes(payload or b"")

    def unpack_frame(raw: bytes) -> tuple[int, int, int, int, bytes]:
        if len(raw) < HEADER_SIZE:
            raise ValueError("binary wire frame shorter than 12-byte header")
        ver, ftype, sub_id, seq = struct.unpack(HEADER_FMT, raw[:HEADER_SIZE])
        return int(ver), int(ftype), int(sub_id), int(seq), raw[HEADER_SIZE:]

    def encode_snapshot(
        cols: int,
        rows: int,
        cx: int,
        cy: int,
        mode_bits: int,
        viewport: bytes,
        scrollback: bytes = b"",
        *,
        compress: bool = False,
    ) -> bytes:
        vp = bytes(viewport or b"")
        sb = bytes(scrollback or b"")
        body = (
            struct.pack("!HHHHB", int(cols) & 0xFFFF, int(rows) & 0xFFFF, int(cx) & 0xFFFF, int(cy) & 0xFFFF, int(mode_bits) & 0xFF)
            + struct.pack("!I", len(vp))
            + vp
            + struct.pack("!I", len(sb))
            + sb
        )
        if compress:
            comp = zlib.compress(body, 6)
            if len(comp) < len(body):
                return b"\x01" + comp
        return b"\x00" + body

    def decode_snapshot(payload: bytes) -> dict:
        if not payload:
            raise ValueError("empty snapshot payload")
        flags = payload[0]
        body = zlib.decompress(payload[1:]) if (flags & 1) else payload[1:]
        if len(body) < 17:
            raise ValueError("truncated snapshot body")
        cols, rows, cx, cy, mode_bits = struct.unpack("!HHHHB", body[:9])
        pos = 9
        vp_len = struct.unpack("!I", body[pos:pos + 4])[0]
        pos += 4
        viewport = body[pos:pos + vp_len]
        pos += vp_len
        sb_len = struct.unpack("!I", body[pos:pos + 4])[0]
        pos += 4
        scrollback = body[pos:pos + sb_len]
        return {
            "compressed": bool(flags & 1),
            "cols": cols,
            "rows": rows,
            "cx": cx,
            "cy": cy,
            "mode_bits": mode_bits,
            "viewport": viewport,
            "scrollback": scrollback,
        }

    def encode_apc_event(nonce: int, event: dict) -> bytes:
        js = json.dumps(event, ensure_ascii=False, separators=(",", ":"))
        return f"\x1b_kore1;{int(nonce)};{js}\x1b\\".encode("utf-8")

    def decode_apc_event(raw: bytes, expected_nonce: int) -> dict | None:
        try:
            text = raw.decode("utf-8")
        except UnicodeDecodeError:
            return None
        if not (text.startswith("\x1b_") and text.endswith("\x1b\\")):
            return None
        inner = text[2:-2]
        parts = inner.split(";", 2)
        if len(parts) != 3 or parts[0] not in ("kore1", "rex1"):
            return None
        try:
            got_nonce = int(parts[1])
        except ValueError:
            return None
        if not hmac.compare_digest(str(got_nonce).encode("ascii"), str(int(expected_nonce)).encode("ascii")):
            return None
        try:
            obj = json.loads(parts[2])
        except ValueError:
            return None
        return obj if isinstance(obj, dict) else None

    def generate_apc_nonce() -> int:
        return secrets.randbits(64)

try:
    from kore.multihost.reverse_ws import (  # noqa: E402
        get_reverse_hub as _get_reverse_hub,
        handle_agent_ws_upgrade as _handle_agent_ws_upgrade,
    )
except ImportError:
    def _get_reverse_hub():  # type: ignore[misc]
        return None

    _handle_agent_ws_upgrade = None  # type: ignore[assignment]

try:
    from kore.multihost.port_tunnel import PortTunnelManager as _PortTunnelManager  # noqa: E402
except ImportError:
    _PortTunnelManager = None  # type: ignore[assignment]

try:
    from kore.multihost.device_policy import load_device_policy as _load_device_policy  # noqa: E402
except ImportError:
    def _load_device_policy(_path: str | None = None):  # type: ignore[misc]
        return None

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
_INITIAL_KORE_AGENTS_FILE = os.path.expanduser(os.environ.get("KORE_AGENTS_FILE") or os.path.join(
    os.environ.get("KORE_RUNTIME_DIR") or os.path.join(tempfile.gettempdir(), f"kore-{os.getuid()}"),
    "agents.json"))
KORE_AGENTS_FILE = _INITIAL_KORE_AGENTS_FILE


def _agents_file_path() -> str:
    """Resolve agents.json dynamically while honoring explicit monkeypatches to `KORE_AGENTS_FILE`."""
    if KORE_AGENTS_FILE != _INITIAL_KORE_AGENTS_FILE:
        return KORE_AGENTS_FILE
    env_af = (os.environ.get("KORE_AGENTS_FILE") or "").strip()
    if env_af:
        return os.path.expanduser(env_af)
    rt = (os.environ.get("KORE_RUNTIME_DIR") or "").strip()
    if rt:
        return os.path.join(os.path.expanduser(rt), "agents.json")
    return KORE_AGENTS_FILE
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
                if re.match(r"^[A-Za-z_][A-Za-z0-9_]{0,63}$", ks) and len(vs) <= 8192 and not any(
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
        fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            json.dump(cfg, f)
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
_labels_mu = threading.RLock()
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


def _labels_set(kind: str, key: str, name: str, icon: str, *, _sync_titles: bool = True) -> dict:
    """Set (or, with an empty name and icon, clear) one label. Returns all labels."""
    if kind not in _LABEL_KEY_RE or not _LABEL_KEY_RE[kind].match(key):
        raise ValueError("need kind node|session and a matching key")
    name = name.strip()
    if len(name) > 120 or any(ord(c) < 32 for c in name):
        raise ValueError("name: at most 120 characters, no control characters")
    if icon and not _LABEL_ICON_RE.match(icon):
        raise ValueError("icon: a short lowercase id")
    global _labels_cache
    with _labels_mu:
        labels = _labels_load()
        table = labels["nodes" if kind == "node" else "sessions"]
        prev_rec = table.get(key)
        prev_name = str(prev_rec.get("name") or "").strip() if isinstance(prev_rec, dict) else ""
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
    if _sync_titles and kind == "session":
        if name:
            _session_titles_write(key, name, source="user")
        elif prev_name or not icon:
            # Clear user_title whenever a previously non-empty name is cleared to ""
            # (even if icon is set) OR on a full label reset, preserving any llm_title.
            # Pure icon-only additions when no user name existed keep session_titles intact.
            _session_titles_write(key, "", source="user")
    return json.loads(json.dumps(labels))


_session_titles_cache: dict[str, dict] | None = None


def _session_titles_path() -> str:
    return os.path.join(os.path.dirname(LABELS_FILE) or ".", "session_titles.json")


def _normalize_title_rec(rec: object) -> tuple[str, str]:
    """Extract `(user_title, llm_title)` from legacy or dual-slot session_titles.json entry."""
    if not isinstance(rec, dict):
        return "", ""
    if "user_title" in rec or "llm_title" in rec:
        return str(rec.get("user_title") or "").strip(), str(rec.get("llm_title") or "").strip()
    t = str(rec.get("title") or "").strip()
    src = str(rec.get("source") or "user").strip().lower()
    if src == "llm":
        return "", t
    return t, ""


def _session_titles_load() -> dict[str, dict]:
    """Persisted per-session custom/LLM title records keyed by `node_ip/full_name`."""
    global _session_titles_cache
    with _labels_mu:
        if _session_titles_cache is None:
            try:
                with open(_session_titles_path(), encoding="utf-8") as f:
                    raw = json.load(f)
                _session_titles_cache = raw if isinstance(raw, dict) else {}
            except (OSError, ValueError):
                _session_titles_cache = {}
        return json.loads(json.dumps(_session_titles_cache))


def _session_titles_write(session_key: str, clean_title: str, *, source: str = "user") -> dict[str, str]:
    """Atomically write or clear one entry in `session_titles.json` preserving strict `user > llm` hierarchy."""
    global _session_titles_cache
    src = str(source or "user").strip().lower()
    with _labels_mu:
        titles = _session_titles_load()
        cur_user, cur_llm = _normalize_title_rec(titles.get(session_key))
        if src == "user":
            cur_user = clean_title
        else:
            cur_llm = clean_title
        if cur_user:
            eff_title, eff_source = cur_user, "user"
        elif cur_llm:
            eff_title, eff_source = cur_llm, "llm"
        else:
            eff_title, eff_source = "", "cwd"
        if cur_user or cur_llm:
            titles[session_key] = {
                "title": eff_title,
                "source": eff_source,
                "user_title": cur_user,
                "llm_title": cur_llm,
                "updated_at": time.time(),
            }
        else:
            titles.pop(session_key, None)
        tpath = _session_titles_path()
        os.makedirs(os.path.dirname(tpath) or ".", exist_ok=True)
        tmp = f"{tpath}.tmp.{os.getpid()}"
        with open(tmp, "w", encoding="utf-8") as f:
            json.dump(titles, f, ensure_ascii=False, indent=1)
        os.replace(tmp, tpath)
        _session_titles_cache = titles
    return {"title": eff_title, "title_source": eff_source}


def _session_title_set(session_key: str, title: str, *, source: str = "user") -> dict:
    """Persist a user-set or LLM-generated title for `node_ip/full_name` (`user > llm`)."""
    if not _LABEL_KEY_RE["session"].match(session_key):
        raise ValueError("invalid session_key (expected node_ip/session_name)")
    src = str(source or "user").strip().lower()
    if src not in ("user", "llm"):
        raise ValueError("source must be 'user' or 'llm'")
    clean_title = str(title or "").strip()
    if len(clean_title) > 120 or any(ord(c) < 32 for c in clean_title):
        raise ValueError("title: at most 120 characters, no control characters")
    with _labels_mu:
        eff = _session_titles_write(session_key, clean_title, source=src)
        # For explicit user renames, mirror to labels.sessions[key] while preserving any icon.
        if src == "user":
            cur_lbls = _labels_load()
            cur_icon = str((cur_lbls.get("sessions") or {}).get(session_key, {}).get("icon") or "")
            labels = _labels_set("session", session_key, clean_title, cur_icon, _sync_titles=False)
        else:
            labels = _labels_load()
    return {
        "session_key": session_key,
        "title": eff["title"],
        "title_source": eff["title_source"],
        "labels": labels,
    }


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


def _agents_register_with_diff(node_ip: str, agent_url: str, sessions: list,
                               extra: dict | None = None) -> tuple[dict, bool]:
    """Merge ONE client's record into KORE_AGENTS_FILE under flock + atomic replace.

    Returns `(record, changed)` where `changed` is True iff node membership, `agent_url`,
    `pid`, `reachable`, or `sessions` actually changed (so unchanged 15s heartbeats skip
    redundant roster broadcasts).
    """
    af = _agents_file_path()
    os.makedirs(os.path.dirname(af) or ".", mode=0o700, exist_ok=True)
    rec = {"agent_url": agent_url, "last_seen": time.time(),
           "sessions": [s for s in sessions if isinstance(s, str)], **(extra or {})}
    changed = True
    with open(af + ".lock", "w") as lf:
        fcntl.flock(lf, fcntl.LOCK_EX)
        try:
            data: dict = {}
            try:
                with open(af, encoding="utf-8") as f:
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
            if not rec.get("server_id") and isinstance(old, dict) and old.get("server_id"):
                rec["server_id"] = old["server_id"]
            if isinstance(old, dict):
                changed = (
                    old.get("agent_url") != rec.get("agent_url")
                    or old.get("pid") != rec.get("pid")
                    or old.get("reachable") != rec.get("reachable")
                    or list(old.get("sessions") or []) != list(rec.get("sessions") or [])
                )
            else:
                changed = True
            data[node_ip] = rec
            tmp = f"{af}.tmp.{os.getpid()}"
            with open(tmp, "w", encoding="utf-8") as f:
                json.dump(data, f)
                f.flush()
                os.fsync(f.fileno())
            os.replace(tmp, af)
        finally:
            fcntl.flock(lf, fcntl.LOCK_UN)
    return rec, changed


def _agents_register(node_ip: str, agent_url: str, sessions: list,
                     extra: dict | None = None) -> dict:
    """Merge ONE client's record into KORE_AGENTS_FILE under flock + atomic replace."""
    rec, _changed = _agents_register_with_diff(node_ip, agent_url, sessions, extra)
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


def _format_tmux_viewport_snapshot(
    raw_text: str,
    cx: int = 0,
    cy: int = 0,
    *,
    alt: bool = False,
    cursor_vis: bool = True,
) -> bytes:
    """Normalize tmux capture-pane bare LF -> CRLF and wrap in an atomic Mode-2026 viewport paint.

    Resets cursor visibility, SGR, scroll margins, origin mode, and alternate screen state
    before painting with `CSI H` + `CSI 2 J` (preserving client scrollback), CRLF lines,
    exact cursor CUP, and final cursor visibility so `convertEol: false` frontends never
    staircase or stay stuck in stale TUI modes on tmux gap/recovery snapshots.
    """
    norm = str(raw_text or "").replace("\r\n", "\n").replace("\n", "\r\n")
    cx_i = max(0, int(cx or 0))
    cy_i = max(0, int(cy or 0))
    alt_seq = "\x1b[?1049h" if alt else "\x1b[?1049l"
    cvis_seq = "\x1b[?25h" if cursor_vis else "\x1b[?25l"
    return (
        f"\x1b[?2026h\x1b[?25l\x1b[0m\x1b[r\x1b[?6l{alt_seq}\x1b[H\x1b[2J"
        f"{norm}\x1b[0m\x1b[{cy_i + 1};{cx_i + 1}H{cvis_seq}\x1b[?2026l"
    ).encode("utf-8")


def _log_ws(event: str, **fields) -> None:
    """Concise structured WS lifecycle log (`[ws] open/close/reason`) in server.log."""
    kv = " ".join(f"{k}={v}" for k, v in fields.items() if v is not None and v != "")
    sys.stderr.write(f"[workbench] {time.strftime('%Y-%m-%d %H:%M:%S')} [ws] {event}"
                     + (f" {kv}" if kv else "") + "\n")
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
    return ws_build_frame(opcode, payload)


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
    unmasked = ws_xor_mask(data, mask)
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


_TOKEN_IN_URL = re.compile(r"([?&](?:token|reconnect_token|ticket)=)[^&\s]+")
# Share links, wview proxy tickets, and mobile QR pairing codes carry secrets in the PATH.
_SHARE_IN_URL = re.compile(r"(/s/|/api/share/)[A-Za-z0-9_-]+")
_WVIEW_TICKET_IN_URL = re.compile(r"(/api/kore/wview/)[^/\s?]+")
_PAIR_CODE_IN_URL = re.compile(r"(/pair/)[^/\s?]+")


def _redact(s: str) -> str:
    """Redact credentials in access logs (?token=, ?ticket=, ?reconnect_token=, /s/, /api/share/, /api/kore/wview/<ticket>/, /pair/<code>)."""
    out = _TOKEN_IN_URL.sub(r"\1<redacted>", s)
    out = _SHARE_IN_URL.sub(r"\1<redacted>", out)
    out = _WVIEW_TICKET_IN_URL.sub(r"\1<redacted>", out)
    out = _PAIR_CODE_IN_URL.sub(r"\1<redacted>", out)
    return out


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

# ============================================================ REX v3 Protocol Managers

MAX_INPROC_STREAMS = int(os.environ.get("WB_MAX_INPROC_STREAMS", "256"))
WS_RECONNECT_TTL_S = float(os.environ.get("WB_WS_RECONNECT_TTL_S", "60.0"))
WS_DATA_TICKET_TTL_S = float(os.environ.get("WB_WS_DATA_TICKET_TTL_S", "60.0"))
TERM_RESUME_BUF_MAX = int(os.environ.get("WB_TERM_RESUME_BUF_MAX", str(2 * 1024 * 1024)))
UPLOAD_MAX_TERM_BYTES = int(os.environ.get("KORE_UPLOAD_QUOTA_BYTES", str(2 * 1024 * 1024 * 1024)))
UPLOAD_MIN_FREE_BYTES = int(os.environ.get("KORE_UPLOAD_MIN_FREE_BYTES", str(2 * 1024 * 1024 * 1024)))
_inproc_streams_open = 0

_BIDI_AND_ZW_RE = re.compile(
    r"[\x00-\x1f\x7f\u0080-\u009f\u00ad\u061c\u200b-\u200f\u202a-\u202e\u2060\u2066-\u2069\ufeff]"
)
_OAUTH_LOCAL_RE = re.compile(
    r"(?:redirect_uri|callback|return_to|next)=([^&\s]+)",
    re.IGNORECASE,
)
_WS_RPC_POOL = concurrent.futures.ThreadPoolExecutor(max_workers=16, thread_name_prefix="wb-ws-rpc")
_OWN_TS_HOST_CACHE: tuple[float, str] = (0.0, "")
_OWN_TS_HOST_MU = threading.Lock()


def _canonical_pty_runtime_dir() -> str:
    """Resolve the single canonical PtyDaemon runtime directory (no split-brain)."""
    raw_rt = (os.environ.get("KORE_RUNTIME_DIR") or "").strip() or None
    try:
        from kore.backends import native_pty as _npty  # noqa: PLC0415
        if hasattr(_npty, "default_pty_socket_path"):
            return os.path.dirname(_npty.default_pty_socket_path(raw_rt))
    except Exception:  # noqa: BLE001
        pass
    if hasattr(koreops, "_canonical_pty_runtime_dir"):
        return koreops._canonical_pty_runtime_dir()
    if raw_rt:
        return os.path.abspath(os.path.expanduser(raw_rt))
    try:
        uid = os.getuid()
    except AttributeError:
        uid = 0
    return os.path.join(tempfile.gettempdir(), f"kore-{uid}")


def _own_tailscale_hostname() -> str:
    """Return this host's own Tailscale MagicDNS FQDN (cached 60s), or empty string."""
    global _OWN_TS_HOST_CACHE
    now = time.monotonic()
    with _OWN_TS_HOST_MU:
        ts_at, cached = _OWN_TS_HOST_CACHE
        if now - ts_at < 60.0:
            return cached
    host = ""
    try:
        fn = getattr(tunnel_mod, "_detect_tailscale_url", None)
        if callable(fn):
            ts_url = str(fn(PORT) or "").strip()
            if ts_url:
                host = (urlsplit(ts_url).hostname or "").strip().lower().rstrip(".")
    except Exception:  # noqa: BLE001
        host = ""
    with _OWN_TS_HOST_MU:
        _OWN_TS_HOST_CACHE = (now, host)
    return host


def _sanitize_ws_close_code(code: int) -> int:
    """Return a valid wire RFC 6455 close code (never echoing reserved 1005/1006/1015)."""
    try:
        c = int(code or 0)
    except (TypeError, ValueError):
        return 1000
    if c in (1004, 1005, 1006, 1015) or c < 1000 or (1016 <= c <= 2999) or c >= 5000:
        return 1000
    return c


def _ws_close_payload(code: int, reason: str = "") -> bytes:
    body = reason.encode("utf-8", "replace")[:120]
    return struct.pack("!H", int(code) & 0xFFFF) + body


def _host_header_allowed(host_hdr: str, *, require_host: bool = False) -> bool:
    """REX-24 DNS-Rebinding `Host` header guard.

    Allows loopback, valid IP literals, local hostname / own `<hostname>.local`, own
    Tailscale MagicDNS FQDN, and explicitly configured `KORE_ALLOWED_HOSTS` / active
    tunnel hostnames. Rejects missing `Host` when `require_host=True` (HTTP/1.1) and
    arbitrary external domains (including other tenants' `*.ts.net`).
    """
    raw = (host_hdr or "").strip()
    if not raw:
        return not require_host
    if any(ch in raw for ch in (" ", "\t", "\r", "\n", "@", "/", "\\", ",")):
        return False
    if raw.startswith("["):
        end = raw.find("]")
        if end < 0:
            return False
        hostname = raw[1:end]
        rest = raw[end + 1:]
        if rest and not (rest.startswith(":") and rest[1:].isdigit()):
            return False
    else:
        if raw.count(":") > 1:
            return False
        if ":" in raw:
            hostname, port_s = raw.rsplit(":", 1)
            if not port_s.isdigit():
                return False
        else:
            hostname = raw
    h = hostname.strip().lower().rstrip(".")
    if not h:
        return False

    explicit = os.environ.get("KORE_ALLOWED_HOSTS", "").strip()
    if explicit:
        allowed = {x.strip().lower().rstrip(".") for x in explicit.split(",") if x.strip()}
        allowed.update({"localhost", "127.0.0.1", "::1"})
        if h in allowed:
            return True

    if h in ("localhost", "127.0.0.1", "::1"):
        return True
    try:
        ipaddress.ip_address(h)
        return True
    except ValueError:
        pass

    local_hosts = set()
    try:
        hn = (socket.gethostname() or "").strip().lower().rstrip(".")
        if hn:
            local_hosts.add(hn)
            short_hn = hn.split(".")[0]
            local_hosts.add(short_hn)
            local_hosts.add(f"{short_hn}.local")
        fqdn = (socket.getfqdn() or "").strip().lower().rstrip(".")
        if fqdn:
            local_hosts.add(fqdn)
    except OSError:
        pass
    if h in local_hosts:
        return True

    own_ts = _own_tailscale_hostname()
    if own_ts and h == own_ts:
        return True

    try:
        cfg = _config_load()
        base = TUNNEL.active_base_url(cfg.get("remote_access") or {})
        if base:
            th = (urlsplit(base).hostname or "").strip().lower().rstrip(".")
            if th and h == th:
                return True
    except Exception:  # noqa: BLE001
        pass
    return False


def _parse_version_tuple(ver: str) -> tuple[int, ...]:
    nums: list[int] = []
    for part in re.findall(r"\d+", str(ver or "")):
        nums.append(int(part))
    return tuple(nums) if nums else (0,)


def _enforce_device_policy(
    control: str,
    *,
    origin: str = "",
    node_ip: str = "",
    client_version: str = "",
) -> str | None:
    """Central REX-32 DevicePolicy enforcement gate. Returns refusal reason or None."""
    dpol = _load_device_policy()
    if dpol is None:
        return None
    d_err = str(getattr(dpol, "error", "") or "").strip()
    if d_err:
        return d_err
    if not bool(getattr(dpol, "enforced", False)):
        return None

    if control == "remote":
        if not bool(getattr(dpol, "allow_remote_access", True)):
            return "remote access disabled by device policy"
    elif control == "tunnel":
        if not bool(getattr(dpol, "allow_tunnel", True)):
            return "tunnels disabled by device policy"
    elif control == "agent":
        if not bool(getattr(dpol, "allow_remote_access", True)):
            return "remote agent access disabled by device policy"
        allowed_nodes = tuple(getattr(dpol, "allowed_nodes", ()) or ())
        if allowed_nodes and node_ip and node_ip not in allowed_nodes:
            return f"node {node_ip!r} is not in device policy allowed_nodes"
    elif control == "ws":
        min_ver = str(getattr(dpol, "min_version", "") or "").strip()
        if min_ver:
            eff_ver = str(client_version or KORE_VERSION).strip()
            if _parse_version_tuple(eff_ver) < _parse_version_tuple(min_ver):
                return f"version {eff_ver!r} is below device policy min_version {min_ver!r}"
        ws_origins = tuple(getattr(dpol, "websocket_origins", ()) or ())
        if ws_origins:
            if "__deny_all__" in ws_origins:
                return "websocket origins denied by device policy"
            orig = (origin or "").strip().rstrip("/")
            norm_allowed = {str(o).strip().rstrip("/") for o in ws_origins if str(o).strip()}
            if "*" not in norm_allowed and orig and orig not in norm_allowed:
                return f"websocket Origin {orig!r} rejected by device policy"
            if "*" not in norm_allowed and not orig:
                return "missing websocket Origin header required by device policy"
    return None


def _ws_origin_allowed(origin_hdr: str, host_hdr: str) -> bool:
    """Validate browser `Origin` header on `/ws` to prevent Cross-Site WebSocket Hijacking."""
    orig = (origin_hdr or "").strip()
    if not orig:
        return True  # Non-browser CLI / native WS clients omit Origin (DevicePolicy checked separately)
    try:
        sp = urlsplit(orig)
    except ValueError:
        return False
    if (sp.scheme or "").lower() not in ("http", "https"):
        return False
    if not sp.netloc:
        return False
    if host_hdr and sp.netloc.strip().lower() == host_hdr.strip().lower():
        return True
    # Also allow explicitly configured DevicePolicy websocket_origins
    dpol = _load_device_policy()
    if dpol is not None:
        ws_origins = tuple(getattr(dpol, "websocket_origins", ()) or ())
        if orig.rstrip("/") in {str(o).strip().rstrip("/") for o in ws_origins}:
            return True
    return _host_header_allowed(sp.netloc, require_host=True)


def _sanitize_upload_filename(raw_name: str) -> str:
    """Strip directory traversal, control chars, Unicode BiDi overrides, and ZWSP."""
    try:
        from kore.multihost.kore_open import sanitize_filename  # noqa: PLC0415
        return sanitize_filename(str(raw_name or ""))
    except Exception:  # noqa: BLE001
        pass
    cleaned = _BIDI_AND_ZW_RE.sub("", str(raw_name or ""))
    cleaned = cleaned.replace("\\", "/").rsplit("/", 1)[-1].strip()
    cleaned = cleaned.lstrip(".")
    if not cleaned:
        cleaned = f"upload-{secrets.token_hex(4)}.bin"
    return cleaned[:200]


def _extract_oauth_local_port(url: str) -> int:
    """Detect `http://localhost:<port>` / `http://127.0.0.1:<port>` OAuth callback URLs."""
    from urllib.parse import unquote  # noqa: PLC0415

    candidates = [url]
    for m in _OAUTH_LOCAL_RE.finditer(url or ""):
        candidates.append(unquote(m.group(1)))
    for cand in candidates:
        try:
            sp = urlsplit(cand)
        except ValueError:
            continue
        if (sp.hostname or "").lower() in ("localhost", "127.0.0.1", "::1") and sp.port:
            if 1024 <= int(sp.port) <= 65535:
                return int(sp.port)
    return 0


class _WsClientCtx:
    __slots__ = (
        "client_id",
        "reconnect_token",
        "apc_nonce",
        "state",
        "connected_at",
        "connected_at_wall",
        "last_seen",
        "disconnected_at",
        "ttl_s",
        "binary",
        "zlib",
        "protocol_version",
        "conn_gen",
        "kind",
        "label",
        "ip",
        "active_workspace_id",
        "focused_group_id",
        "actions",
        "control_subscribed",
        "send_fn",
    )

    def __init__(
        self,
        client_id: str,
        reconnect_token: str,
        apc_nonce: int,
        *,
        ttl_s: float = WS_RECONNECT_TTL_S,
        binary: bool = False,
        zlib_on: bool = False,
        protocol_version: int = PROTOCOL_VERSION,
        kind: str = "browser",
        label: str = "",
        ip: str = "",
    ) -> None:
        self.client_id = client_id
        self.reconnect_token = reconnect_token
        self.apc_nonce = int(apc_nonce)
        self.state = "connected"
        self.connected_at = time.monotonic()
        now_wall = time.time()
        self.connected_at_wall = now_wall
        self.last_seen = now_wall
        self.disconnected_at = 0.0
        self.ttl_s = float(ttl_s)
        self.binary = bool(binary)
        self.zlib = bool(zlib_on)
        self.protocol_version = int(protocol_version)
        self.conn_gen = 1
        self.kind = str(kind or "browser").strip().lower() or "browser"
        self.label = str(label or "").strip()[:120]
        self.ip = str(ip or "").strip()
        self.active_workspace_id = ""
        self.focused_group_id = ""
        self.actions: list[str] = []
        self.control_subscribed = False
        self.send_fn = None

    def to_public_dict(self) -> dict:
        return {
            "client_id": self.client_id,
            "kind": self.kind,
            "label": self.label,
            "state": self.state,
            "ip": self.ip,
            "protocol_version": self.protocol_version,
            "binary": self.binary,
            "connected_at": self.connected_at_wall,
            "last_seen": self.last_seen,
            "active_workspace_id": self.active_workspace_id,
            "focused_group_id": self.focused_group_id,
            "actions": list(self.actions),
        }


class _WsSessionManager:
    """REX-14/15 WS client session contexts, 60s abnormal-hold reconnect tokens, and 16B single-use tickets."""

    def __init__(self, *, default_ttl_s: float = WS_RECONNECT_TTL_S) -> None:
        self._mu = threading.Lock()
        self._default_ttl_s = float(default_ttl_s)
        self._by_id: dict[str, _WsClientCtx] = {}
        self._by_token: dict[str, str] = {}
        self._tickets: dict[bytes, dict] = {}  # 16B raw ticket -> {client_id, session_key, subprotocol, expires_at}

    def _prune_locked(self, now: float) -> None:
        for cid, ctx in list(self._by_id.items()):
            if ctx.state == "lost" and (now - ctx.disconnected_at) > ctx.ttl_s:
                self._by_id.pop(cid, None)
                self._by_token.pop(ctx.reconnect_token, None)
        for raw, rec in list(self._tickets.items()):
            if now > float(rec.get("expires_at") or 0):
                self._tickets.pop(raw, None)

    def create(
        self,
        *,
        binary: bool = False,
        zlib_on: bool = False,
        protocol_version: int = PROTOCOL_VERSION,
        ttl_s: float | None = None,
        kind: str = "browser",
        label: str = "",
        ip: str = "",
    ) -> _WsClientCtx:
        now = time.monotonic()
        cid = f"cli_{secrets.token_hex(8)}"
        tok = f"rk_{secrets.token_urlsafe(24)}"
        nonce = generate_apc_nonce()
        ctx = _WsClientCtx(
            cid,
            tok,
            nonce,
            ttl_s=self._default_ttl_s if ttl_s is None else float(ttl_s),
            binary=binary,
            zlib_on=zlib_on,
            protocol_version=protocol_version,
            kind=kind,
            label=label,
            ip=ip,
        )
        with self._mu:
            self._prune_locked(now)
            self._by_id[cid] = ctx
            self._by_token[tok] = cid
        return ctx

    def resume(self, reconnect_token: str) -> tuple[_WsClientCtx | None, bool]:
        """Resume a held WS session within its 60s TTL; rotates token while preserving client_id & apc_nonce."""
        tok = str(reconnect_token or "").strip()
        if not tok:
            return None, False
        now = time.monotonic()
        with self._mu:
            self._prune_locked(now)
            cid = self._by_token.get(tok)
            if not cid:
                return None, False
            ctx = self._by_id.get(cid)
            if ctx is None:
                self._by_token.pop(tok, None)
                return None, False
            # Prevent hijacking an actively connected WS session: only "lost" sessions may resume
            if ctx.state != "lost":
                return None, False
            if (now - ctx.disconnected_at) > ctx.ttl_s:
                self._by_id.pop(cid, None)
                self._by_token.pop(tok, None)
                return None, False
            # Rotate reconnect token while preserving client_id and apc_nonce
            self._by_token.pop(tok, None)
            new_tok = f"rk_{secrets.token_urlsafe(24)}"
            ctx.reconnect_token = new_tok
            ctx.state = "connected"
            ctx.connected_at = now
            ctx.last_seen = time.time()
            ctx.disconnected_at = 0.0
            ctx.conn_gen += 1
            self._by_token[new_tok] = cid
            return ctx, True

    def on_disconnect(
        self, client_id: str, *, clean_close: bool, expected_gen: int | None = None
    ) -> bool:
        now = time.monotonic()
        with self._mu:
            ctx = self._by_id.get(client_id)
            if ctx is None:
                return False
            if expected_gen is not None and ctx.conn_gen != expected_gen:
                return False
            ctx.send_fn = None
            ctx.control_subscribed = False
            if clean_close:
                self._by_id.pop(client_id, None)
                self._by_token.pop(ctx.reconnect_token, None)
            else:
                ctx.state = "lost"
                ctx.disconnected_at = now
            return True

    def update_meta(
        self,
        client_id: str,
        *,
        kind: str | None = None,
        label: str | None = None,
        ip: str | None = None,
        active_workspace_id: str | None = None,
        focused_group_id: str | None = None,
        actions: list | None = None,
    ) -> None:
        with self._mu:
            ctx = self._by_id.get(client_id)
            if ctx is None:
                return
            ctx.last_seen = time.time()
            if kind is not None and str(kind).strip():
                ctx.kind = str(kind).strip().lower()[:32]
            if label is not None:
                ctx.label = str(label).strip()[:120]
            if ip is not None and str(ip).strip():
                ctx.ip = str(ip).strip()
            if active_workspace_id is not None:
                ctx.active_workspace_id = str(active_workspace_id).strip()[:64]
            if focused_group_id is not None:
                ctx.focused_group_id = str(focused_group_id).strip()[:64]
            if isinstance(actions, list):
                cleaned: list[str] = []
                seen: set[str] = set()
                for item in actions[:128]:
                    aid = str(item.get("id") if isinstance(item, dict) else item or "").strip()
                    if aid and aid not in seen:
                        seen.add(aid)
                        cleaned.append(aid)
                ctx.actions = cleaned

    def touch(self, client_id: str) -> None:
        with self._mu:
            ctx = self._by_id.get(client_id)
            if ctx is not None:
                ctx.last_seen = time.time()

    def list_clients(self, *, include_lost: bool = True) -> list[dict]:
        now = time.monotonic()
        with self._mu:
            self._prune_locked(now)
            out = []
            for ctx in self._by_id.values():
                if not include_lost and ctx.state != "connected":
                    continue
                out.append(ctx.to_public_dict())
            out.sort(key=lambda c: (0 if c["state"] == "connected" else 1, -float(c.get("last_seen") or 0.0)))
            return out

    def pick_target_client(self, target: str = "") -> _WsClientCtx | None:
        """Resolve an explicit client_id/label/suffix or pick the most-recently-active browser client."""
        now = time.monotonic()
        want = str(target or "").strip()
        with self._mu:
            self._prune_locked(now)
            live = [c for c in self._by_id.values() if c.state == "connected"]
            if not live:
                return None
            if want:
                if want in self._by_id and self._by_id[want].state == "connected":
                    return self._by_id[want]
                by_label = [c for c in live if c.label and c.label.lower() == want.lower()]
                if len(by_label) == 1:
                    return by_label[0]
                by_suffix = [c for c in live if c.client_id.endswith(want)]
                if len(by_suffix) == 1:
                    return by_suffix[0]
                return None
            browsers = [c for c in live if c.kind == "browser"]
            pool = browsers if browsers else live
            pool.sort(key=lambda c: (1 if c.actions else 0, c.last_seen, c.connected_at), reverse=True)
            return pool[0]

    def get(self, client_id: str) -> _WsClientCtx | None:
        now = time.monotonic()
        with self._mu:
            self._prune_locked(now)
            return self._by_id.get(client_id)

    def issue_ticket(
        self,
        client_id: str,
        session_key: str,
        *,
        subprotocol: str = "rex.data.terminal.v1",
        ttl_s: float = WS_DATA_TICKET_TTL_S,
    ) -> str:
        """Issue a 16-byte base64url single-use ticket bound to `client_id` (REX-14)."""
        raw = secrets.token_bytes(16)
        b64 = base64.urlsafe_b64encode(raw).decode("ascii").rstrip("=")
        now = time.monotonic()
        with self._mu:
            self._prune_locked(now)
            self._tickets[raw] = {
                "client_id": str(client_id),
                "session_key": str(session_key),
                "subprotocol": str(subprotocol),
                "expires_at": now + max(1.0, float(ttl_s)),
            }
        return b64

    def redeem_ticket(
        self,
        ticket: str | bytes,
        caller_client_id: str,
    ) -> tuple[bool, int, dict | None]:
        """Redeem a single-use 16B ticket. Wrong principal burns ticket and returns REJECT 0x01."""
        if isinstance(ticket, bytes):
            raw = ticket
        else:
            pad = "=" * ((4 - len(ticket) % 4) % 4)
            try:
                raw = base64.urlsafe_b64decode((ticket + pad).encode("ascii"))
            except Exception:  # noqa: BLE001
                return False, 0x01, None
        if len(raw) != 16:
            return False, 0x01, None
        now = time.monotonic()
        with self._mu:
            self._prune_locked(now)
            rec = self._tickets.pop(raw, None)  # single-use: always burn on first attempt!
        if rec is None or now > float(rec.get("expires_at") or 0):
            return False, 0x01, None
        if not _ct_eq(str(rec.get("client_id") or ""), str(caller_client_id or "")):
            return False, 0x01, None  # wrong principal -> already burned above!
        return True, 0, rec


class _TermResumeBuffer:
    """Per-session bounded 60s tail buffer supporting seq & byte-offset resume + REJECT 3 detection."""

    def __init__(self, max_bytes: int = TERM_RESUME_BUF_MAX) -> None:
        self.max_bytes = max(4096, int(max_bytes))
        self.chunks: collections.deque[tuple[int, bytes, int, int]] = collections.deque()
        # (seq, data, start_byte_offset, end_byte_offset)
        self.total_bytes = 0
        self.base_seq = 0
        self.head_seq = 0
        self.base_byte_offset = 0
        self.head_byte_offset = 0
        self.cols = 120
        self.rows = 36
        self.updated_at = time.monotonic()

    def append(self, seq: int, data: bytes) -> int:
        if not data:
            return self.head_seq
        seq_i = int(seq or 0)
        if seq_i > 0:
            # Authoritative stream seq: deduplicate concurrent viewers instead of inflating head_seq.
            if seq_i <= self.head_seq:
                return seq_i
            eff_seq = seq_i
        else:
            eff_seq = self.head_seq + 1
        start_off = self.head_byte_offset
        end_off = start_off + len(data)
        self.chunks.append((eff_seq, data, start_off, end_off))
        self.total_bytes += len(data)
        self.head_seq = eff_seq
        self.head_byte_offset = end_off
        self.updated_at = time.monotonic()
        while len(self.chunks) > 1 and self.total_bytes > self.max_bytes:
            old_seq, old_data, _s, old_end = self.chunks.popleft()
            self.total_bytes -= len(old_data)
            self.base_seq = old_seq
            self.base_byte_offset = old_end
        return eff_seq

    def resume_from_seq(self, since_seq: int) -> tuple[bool, list[tuple[int, bytes]], int]:
        since = max(0, int(since_seq))
        if since == 0:
            return True, [(s, d) for s, d, _a, _b in self.chunks], self.base_seq
        if since < self.base_seq or since > self.head_seq:
            return False, [], self.base_seq
        return True, [(s, d) for s, d, _a, _b in self.chunks if s > since], self.base_seq

    def resume_from_bytes(self, received_bytes: int) -> tuple[bool, list[tuple[int, bytes]], int]:
        off = max(0, int(received_bytes))
        if off < self.base_byte_offset or off > self.head_byte_offset:
            return False, [], self.base_byte_offset
        out: list[tuple[int, bytes]] = []
        for s, d, start_o, end_o in self.chunks:
            if end_o <= off:
                continue
            if start_o < off:
                out.append((s, d[off - start_o:]))
            else:
                out.append((s, d))
        return True, out, self.base_byte_offset


class _TermResumeStore:
    def __init__(self, *, max_sessions: int = 256, idle_ttl_s: float = 600.0) -> None:
        self._mu = threading.Lock()
        self._bufs: dict[str, _TermResumeBuffer] = {}
        self._max_sessions = max(16, int(max_sessions))
        self._idle_ttl_s = max(60.0, float(idle_ttl_s))

    def _prune_locked(self, now: float) -> None:
        for skey, buf in list(self._bufs.items()):
            if (now - buf.updated_at) > self._idle_ttl_s:
                self._bufs.pop(skey, None)
        if len(self._bufs) > self._max_sessions:
            oldest = sorted(self._bufs.items(), key=lambda kv: kv[1].updated_at)
            for skey, _b in oldest[:len(self._bufs) - self._max_sessions]:
                self._bufs.pop(skey, None)

    def get_or_create(self, session_key: str) -> _TermResumeBuffer:
        now = time.monotonic()
        with self._mu:
            self._prune_locked(now)
            buf = self._bufs.get(session_key)
            if buf is None:
                buf = _TermResumeBuffer()
                self._bufs[session_key] = buf
            else:
                buf.updated_at = now
            return buf

    def record(self, session_key: str, seq: int, data: bytes, *, cols: int = 0, rows: int = 0) -> int:
        now = time.monotonic()
        with self._mu:
            self._prune_locked(now)
            buf = self._bufs.get(session_key)
            if buf is None:
                buf = _TermResumeBuffer()
                self._bufs[session_key] = buf
            if cols > 0 and rows > 0:
                buf.cols = int(cols)
                buf.rows = int(rows)
            return buf.append(seq, data)

    def resume_seq(self, session_key: str, since_seq: int) -> tuple[bool, list[tuple[int, bytes]], int, int, int]:
        with self._mu:
            buf = self._bufs.get(session_key)
            if buf is None:
                return False, [], 0, 120, 36
            ok, chunks, base_seq = buf.resume_from_seq(since_seq)
            return ok, chunks, base_seq, buf.cols, buf.rows

    def resume_bytes(self, session_key: str, received_bytes: int) -> tuple[bool, list[tuple[int, bytes]], int, int, int]:
        with self._mu:
            buf = self._bufs.get(session_key)
            if buf is None:
                return False, [], 0, 120, 36
            ok, chunks, base_off = buf.resume_from_bytes(received_bytes)
            return ok, chunks, base_off, buf.cols, buf.rows

    def head_seq(self, session_key: str) -> int:
        with self._mu:
            buf = self._bufs.get(session_key)
            return buf.head_seq if buf is not None else 0


class _BlockOwnershipManager:
    """Per-block size ownership queue (`take` preempts head, `request` queues behind takes, 60s reclaim)."""

    def __init__(self, *, grace_s: float = WS_RECONNECT_TTL_S) -> None:
        self._mu = threading.Lock()
        self._grace_s = float(grace_s)
        # session_key -> list of dicts {client_id, mode, cols, rows, pixel_w, pixel_h, lost_at}
        self._queues: dict[str, list[dict]] = {}
        # session_key -> (lost_client_id, expires_at, preempted)
        self._reclaim: dict[str, list] = {}

    def _prune_locked(self, now: float) -> None:
        for skey, slots in list(self._queues.items()):
            self._queues[skey] = [
                s for s in slots
                if not s.get("lost_at") or (now - float(s["lost_at"])) <= self._grace_s
            ]
            if not self._queues[skey]:
                self._queues.pop(skey, None)
        for skey, rec in list(self._reclaim.items()):
            if now > float(rec[1]):
                self._reclaim.pop(skey, None)

    def apply(
        self,
        session_key: str,
        client_id: str,
        action: str,
        *,
        cols: int = 0,
        rows: int = 0,
        pixel_w: int = 0,
        pixel_h: int = 0,
    ) -> dict:
        act = str(action or "request").strip().lower()
        if act not in ("take", "request", "disown"):
            raise ValueError(f"invalid own_block action: {action!r}")
        now = time.monotonic()
        with self._mu:
            self._prune_locked(now)
            prev_state = self._snapshot_locked(session_key)
            q = self._queues.setdefault(session_key, [])
            q = [s for s in q if s["client_id"] != client_id]
            slot = {
                "client_id": client_id,
                "mode": act,
                "cols": int(cols or 0),
                "rows": int(rows or 0),
                "pixel_w": int(pixel_w or 0),
                "pixel_h": int(pixel_h or 0),
                "lost_at": 0.0,
            }
            if act == "take":
                q.insert(0, slot)
                rec = self._reclaim.get(session_key)
                if rec and rec[0] != client_id:
                    rec[2] = True  # explicitly preempted
            elif act == "request":
                active_head = next((s for s in q if not s.get("lost_at")), None)
                if active_head is None:
                    q.insert(0, slot)
                else:
                    idx = 0
                    while idx < len(q) and q[idx]["mode"] == "take":
                        idx += 1
                    q.insert(idx, slot)
            if q:
                self._queues[session_key] = q
            else:
                self._queues.pop(session_key, None)
            state = self._snapshot_locked(session_key)
            changed = (
                prev_state["owner_client_id"] != state["owner_client_id"]
                or prev_state["queue"] != state["queue"]
                or prev_state["cols"] != state["cols"]
                or prev_state["rows"] != state["rows"]
                or prev_state["pixel_w"] != state["pixel_w"]
                or prev_state["pixel_h"] != state["pixel_h"]
            )
            state["changed"] = changed
        if changed:
            BROKER.publish_own_block(
                session_key,
                state["owner_client_id"],
                state["queue"],
                state["cols"],
                state["rows"],
            )
        return state

    def _snapshot_locked(self, session_key: str) -> dict:
        q = self._queues.get(session_key) or []
        active = [s for s in q if not s.get("lost_at")]
        head = active[0] if active else None
        return {
            "session_key": session_key,
            "owner_client_id": head["client_id"] if head else "",
            "queue": [s["client_id"] for s in active],
            "cols": head["cols"] if head else 0,
            "rows": head["rows"] if head else 0,
            "pixel_w": head["pixel_w"] if head else 0,
            "pixel_h": head["pixel_h"] if head else 0,
        }

    @staticmethod
    def _forward_pty_lifecycle(event_kind: str, client_id: str, st: dict, *, clean_close: bool = False) -> None:
        """Forward WS client disconnect/reconnect handoff to PtyDaemon and apply new owner geometry."""
        skey = str(st.get("session_key") or "")
        if "/" not in skey:
            return
        nip, full = skey.split("/", 1)
        forwarded = False
        try:
            br = state_mod.bridge()
            if nip == br._local_node_ip():
                if br._load_node_runtime().pty_has(full):
                    from kore.backends.native_pty import NativePtyClient  # noqa: PLC0415
                    ncli = NativePtyClient(runtime_dir=_canonical_pty_runtime_dir(), auto_start=False)
                    if event_kind == "disconnect" and hasattr(ncli, "client_disconnect"):
                        ncli.client_disconnect(client_id, grace_s=0.0 if clean_close else WS_RECONNECT_TTL_S)
                        forwarded = True
                    elif event_kind == "reconnect" and hasattr(ncli, "client_reconnect"):
                        ncli.client_reconnect(client_id)
                        forwarded = True
            else:
                op = "pty_client_disconnect" if event_kind == "disconnect" else "pty_client_reconnect"
                payload: dict = {"session": full, "client_id": client_id}
                if event_kind == "disconnect":
                    payload["grace_s"] = 0.0 if clean_close else WS_RECONNECT_TTL_S
                    payload["clean_close"] = bool(clean_close)
                r = br.node_runtime_call(nip, op, payload)
                if isinstance(r, dict) and r.get("ok"):
                    forwarded = True
        except Exception:  # noqa: BLE001
            forwarded = False
        if not forwarded and int(st.get("cols") or 0) > 0 and int(st.get("rows") or 0) > 0 and st.get("owner_client_id"):
            try:
                koreops.resize_window(
                    nip, full, cols=int(st["cols"]), rows=int(st["rows"]), who=f"own-handoff:{client_id}",
                )
            except Exception:  # noqa: BLE001
                pass

    def on_disconnect(self, client_id: str, *, clean_close: bool) -> None:
        now = time.monotonic()
        changed: list[dict] = []
        with self._mu:
            self._prune_locked(now)
            for skey, q in list(self._queues.items()):
                was_head = bool(q and not q[0].get("lost_at") and q[0]["client_id"] == client_id)
                if clean_close:
                    new_q = [s for s in q if s["client_id"] != client_id]
                    if len(new_q) != len(q):
                        if new_q:
                            self._queues[skey] = new_q
                        else:
                            self._queues.pop(skey, None)
                        changed.append(self._snapshot_locked(skey))
                else:
                    touched = False
                    for s in q:
                        if s["client_id"] == client_id:
                            s["lost_at"] = now
                            touched = True
                    if was_head:
                        self._reclaim[skey] = [client_id, now + self._grace_s, False]
                    if touched:
                        changed.append(self._snapshot_locked(skey))
        for st in changed:
            BROKER.publish_own_block(
                st["session_key"], st["owner_client_id"], st["queue"], st["cols"], st["rows"]
            )
            try:
                _WS_RPC_POOL.submit(
                    self._forward_pty_lifecycle, "disconnect", client_id, st, clean_close=clean_close
                )
            except Exception:  # noqa: BLE001
                pass

    def on_reconnect(self, client_id: str) -> None:
        now = time.monotonic()
        changed: list[dict] = []
        with self._mu:
            self._prune_locked(now)
            for skey, q in list(self._queues.items()):
                found = next((s for s in q if s["client_id"] == client_id), None)
                if found is None:
                    continue
                found["lost_at"] = 0.0
                rec = self._reclaim.get(skey)
                if rec and rec[0] == client_id and not rec[2] and now <= float(rec[1]):
                    q.remove(found)
                    q.insert(0, found)
                    self._reclaim.pop(skey, None)
                changed.append(self._snapshot_locked(skey))
        for st in changed:
            BROKER.publish_own_block(
                st["session_key"], st["owner_client_id"], st["queue"], st["cols"], st["rows"]
            )
            try:
                _WS_RPC_POOL.submit(self._forward_pty_lifecycle, "reconnect", client_id, st)
            except Exception:  # noqa: BLE001
                pass

    def owned_blocks_by_client(self) -> dict[str, list[dict]]:
        """Return `{client_id: [{session_key, is_owner, mode, cols, rows, pixel_w, pixel_h}]}`."""
        now = time.monotonic()
        out: dict[str, list[dict]] = {}
        with self._mu:
            self._prune_locked(now)
            for skey, q in self._queues.items():
                active = [s for s in q if not s.get("lost_at")]
                head_cid = active[0]["client_id"] if active else ""
                for slot in q:
                    cid = str(slot.get("client_id") or "")
                    if not cid:
                        continue
                    out.setdefault(cid, []).append({
                        "session_key": skey,
                        "is_owner": (cid == head_cid and not slot.get("lost_at")),
                        "mode": str(slot.get("mode") or "request"),
                        "cols": int(slot.get("cols") or 0),
                        "rows": int(slot.get("rows") or 0),
                        "pixel_w": int(slot.get("pixel_w") or 0),
                        "pixel_h": int(slot.get("pixel_h") or 0),
                    })
        return out


class _UndoCloseManager:
    """REX-09/12 Server coordinator for live-PTY undo-close grace window (0..600s, default 60s)."""

    def __init__(self) -> None:
        self._mu = threading.Lock()
        self._entries: dict[str, dict] = {}
        self._timers: dict[str, threading.Timer] = {}
        self._gen = 0

    def _prune_locked(self, now_mono: float, now_wall: float) -> list[dict]:
        expired: list[dict] = []
        for uid, rec in list(self._entries.items()):
            exp_m = rec.get("_expires_mono")
            is_exp = (now_mono >= float(exp_m)) if exp_m is not None else (now_wall >= float(rec.get("expires_at") or 0))
            if is_exp:
                self._entries.pop(uid, None)
                t = self._timers.pop(uid, None)
                if t is not None:
                    t.cancel()
                expired.append(rec)
        return expired

    def _cancel_session_locked(self, session_key: str) -> None:
        """Cancel and remove any existing pending undo entries for `session_key` (prevents duplicate timers)."""
        for uid, rec in list(self._entries.items()):
            if rec.get("session_key") == session_key:
                self._entries.pop(uid, None)
                t = self._timers.pop(uid, None)
                if t is not None:
                    t.cancel()

    def _snapshot_locked(self, now_mono: float, now_wall: float) -> list[dict]:
        out: list[dict] = []
        for v in sorted(self._entries.values(), key=lambda x: -float(x["closed_at"])):
            rec = {k: val for k, val in v.items() if not k.startswith("_")}
            rec.setdefault("id", rec.get("undo_id") or "")
            if rec.get("node_ip") and rec.get("name"):
                rec.setdefault("session_key", f"{rec['node_ip']}/{rec['name']}")
            exp_m = v.get("_expires_mono")
            rem = (float(exp_m) - now_mono) if exp_m is not None else (float(v.get("expires_at") or now_wall) - now_wall)
            rec["ttl_remaining"] = max(0, int(round(rem)))
            out.append(rec)
        return out

    def _reap_records(self, expired: list[dict], *, snapshot: list[dict] | None = None) -> None:
        if not expired:
            return
        for rec in expired:
            try:
                koreops.submit("stop", rec["node_ip"], rec["name"], who="undo-close-reaper")
            except Exception:  # noqa: BLE001
                pass
            skey = f"{rec['node_ip']}/{rec['name']}"
            _orphan_session_tunnels(skey, rec["name"])
            _prune_upload_usage(skey, rec["name"])
        if snapshot is None:
            now_m, now_w = time.monotonic(), time.time()
            with self._mu:
                snapshot = self._snapshot_locked(now_m, now_w)
        try:
            BROKER.publish_undo_close(snapshot)
        except Exception:  # noqa: BLE001
            pass

    def soft_close(
        self,
        node_ip: str,
        name: str,
        *,
        undoable_for_secs: int = 60,
        who: str = "",
        meta: dict | None = None,
    ) -> dict:
        secs = _qint(undoable_for_secs, 60, 0, 600)
        full = koreops.full_name(name) if name else ""
        skey = f"{node_ip}/{full}"
        pol_uc = koreops.policy()
        koreops._validate(pol_uc, "stop", node_ip, full, {})
        ok_rate, recent_rate = koreops._rate_ok(int(pol_uc.get("max_per_minute", 120)))
        if not ok_rate:
            raise koreops.KoreOpsError(f"refused: rate limit — {recent_rate} kore writes in the last 60s")
        if secs == 0:
            now_m, now_w = time.monotonic(), time.time()
            with self._mu:
                expired = self._prune_locked(now_m, now_w)
                self._cancel_session_locked(skey)
            if expired:
                self._reap_records(expired)
            try:
                koreops.submit("stop", node_ip, full, who=who or "undo-close")
            except Exception:  # noqa: BLE001
                pass
            _orphan_session_tunnels(skey, full)
            _prune_upload_usage(skey, full)
            entries = self.list_entries()
            BROKER.publish_undo_close(entries)
            return {"ok": True, "closed_immediately": True, "undoable_for_secs": 0, "entries": entries}

        # Try local NativePtyClient.close_session or remote node_runtime_call("pty_close")
        daemon_undo_id = ""
        try:
            br = state_mod.bridge()
            if node_ip == br._local_node_ip():
                from kore.backends.native_pty import NativePtyClient  # noqa: PLC0415
                client = NativePtyClient(runtime_dir=_canonical_pty_runtime_dir(), auto_start=False)
                d_res = client.close_session(full, undoable_for_secs=secs)
                if isinstance(d_res, dict):
                    daemon_undo_id = str(d_res.get("undo_id") or "")
            else:
                d_res = br.node_runtime_call(node_ip, "pty_close", {"session": full, "undoable_for_secs": secs})
                if isinstance(d_res, dict):
                    daemon_undo_id = str(d_res.get("undo_id") or "")
        except Exception:  # noqa: BLE001
            pass

        now_w = time.time()
        now_m = time.monotonic()
        uid = daemon_undo_id or f"undo_{secrets.token_hex(6)}"
        m = meta if isinstance(meta, dict) else {}
        entry = {
            "id": uid,
            "undo_id": uid,
            "daemon_undo_id": daemon_undo_id,
            "node_ip": str(node_ip),
            "name": full,
            "session_key": skey,
            "entity_id": str(m.get("entity_id") or koreops.ensure_entity_id("session", skey)),
            "label": str(m.get("label") or ""),
            "provider": str(m.get("provider") or ""),
            "cwd": str(m.get("cwd") or ""),
            "closed_at": now_w,
            "expires_at": now_w + secs,
            "ttl_remaining": secs,
            "undoable_for_secs": secs,
            "_expires_mono": now_m + float(secs),
        }

        with self._mu:
            expired = self._prune_locked(now_m, now_w)
            self._cancel_session_locked(skey)
            self._gen += 1
            my_gen = self._gen
            entry["_gen"] = my_gen

            def _expire(expected_uid: str = uid, expected_gen: int = my_gen) -> None:
                with self._mu:
                    cur = self._entries.get(expected_uid)
                    if cur is None or cur.get("_gen") != expected_gen:
                        return
                    rec = self._entries.pop(expected_uid, None)
                    self._timers.pop(expected_uid, None)
                    snap = self._snapshot_locked(time.monotonic(), time.time())
                if rec is not None:
                    self._reap_records([rec], snapshot=snap)

            timer = threading.Timer(float(secs), _expire)
            timer.daemon = True
            self._entries[uid] = entry
            self._timers[uid] = timer
            entries = self._snapshot_locked(now_m, now_w)
        timer.start()
        if expired:
            self._reap_records(expired, snapshot=entries)
        BROKER.publish_undo_close(entries)
        pub_entry = {k: val for k, val in entry.items() if not k.startswith("_")}
        return {"ok": True, "entry": pub_entry, "entries": entries}

    def restore(self, undo_id: str) -> dict:
        uid = str(undo_id or "").strip()
        with self._mu:
            rec_peek = self._entries.get(uid)
        if rec_peek is None:
            return {"ok": False, "error": "undo entry not found or expired", "undo_id": uid}
        pol_r = koreops.policy()
        koreops.validate_node_gate(pol_r, str(rec_peek["node_ip"]))
        with self._mu:
            rec = self._entries.pop(uid, None)
            t = self._timers.pop(uid, None)
        if t is not None:
            t.cancel()
        if rec is None:
            return {"ok": False, "error": "undo entry not found or expired", "undo_id": uid}
        daemon_uid = str(rec.get("daemon_undo_id") or "")
        target_ref = daemon_uid or rec["name"]
        restore_err = ""
        try:
            br = state_mod.bridge()
            if rec["node_ip"] == br._local_node_ip():
                from kore.backends.native_pty import NativePtyClient  # noqa: PLC0415
                client = NativePtyClient(runtime_dir=_canonical_pty_runtime_dir(), auto_start=False)
                r_res = client.undo_close(target_ref)
            else:
                r_res = br.node_runtime_call(
                    rec["node_ip"],
                    "pty_undo_close",
                    {"action": "restore", "undo_id": target_ref, "session": rec["name"]},
                )
            if daemon_uid and isinstance(r_res, dict) and r_res.get("ok") is False:
                restore_err = str(r_res.get("error") or "daemon failed to restore session")
        except Exception as exc:  # noqa: BLE001
            if daemon_uid:
                restore_err = str(exc) or "daemon failed to restore session"
        entries = self.list_entries()
        BROKER.publish_undo_close(entries)
        pub_rec = {k: val for k, val in rec.items() if not k.startswith("_")}
        if restore_err:
            return {"ok": False, "error": restore_err, "undo_id": uid, "session": pub_rec, "entries": entries}
        return {"ok": True, "session": pub_rec, "entries": entries}

    def list_entries(self) -> list[dict]:
        now_m = time.monotonic()
        now_w = time.time()
        with self._mu:
            expired = self._prune_locked(now_m, now_w)
            out = self._snapshot_locked(now_m, now_w)
        if expired:
            self._reap_records(expired, snapshot=out)
        return out


class _ActivityAggregator:
    """REX-21 Cross-host activity aggregator merging OSC 7501, hooks, and projections."""

    MAX_RECORDS_PER_SESSION = 256
    MAX_SESSIONS = 512

    def __init__(self) -> None:
        self._mu = threading.Lock()
        # session_key -> OrderedDict {record_id -> ActivityRecord dict}
        self._records: collections.OrderedDict[str, collections.OrderedDict[str, dict]] = collections.OrderedDict()
        self._muted: set[str] = set()
        self._unread: set[str] = set()

    def _normalize_rec(self, node_ip: str, full: str, skey: str, raw: dict) -> dict | None:
        st = str(raw.get("state") or "idle").strip().lower()
        if st == "clear":
            return None
        if st not in ACTIVITY_PRIORITY_RANK:
            st = "idle"
        prog = raw.get("progress")
        try:
            prog_v = int(prog) if (prog is not None and st in ("working", "blocked")) else None
        except (TypeError, ValueError):
            prog_v = None
        return {
            "session_key": skey,
            "node_ip": str(node_ip),
            "name": full,
            "id": str(raw.get("id") or "default")[:128],
            "state": st,
            "kind": str(raw.get("kind") or "") if st == "blocked" else "",
            "progress": prog_v,
            "app": str(raw.get("app") or "")[:32],
            "title": str(raw.get("title") or "")[:192],
            "msg": str(raw.get("msg") or "")[:2048],
            "priority": int(ACTIVITY_PRIORITY_RANK.get(st, 10)),
            "updated_at": float(raw.get("updated_at") or time.time()),
        }

    def _touch_bucket_locked(self, skey: str) -> collections.OrderedDict[str, dict]:
        bucket = self._records.get(skey)
        if bucket is None:
            bucket = collections.OrderedDict()
            self._records[skey] = bucket
        else:
            self._records.move_to_end(skey)
        while len(self._records) > self.MAX_SESSIONS:
            old_k, _ = self._records.popitem(last=False)
            self._muted.discard(old_k)
            self._unread.discard(old_k)
        return bucket

    def sync_pty_records(
        self,
        node_ip: str,
        name: str,
        records: list[dict],
        *,
        broadcast: bool = True,
    ) -> list[dict]:
        """Synchronize live OSC 7501 records from PtyDaemon for one session (handles updates & clears)."""
        full = koreops.full_name(name)
        skey = f"{node_ip}/{full}"
        normed: list[dict] = []
        for raw in (records or []):
            if not isinstance(raw, dict):
                continue
            item = self._normalize_rec(node_ip, full, skey, raw)
            if item is not None:
                normed.append(item)
        with self._mu:
            if not normed:
                bucket = self._records.get(skey)
                if bucket is not None:
                    bucket.clear()
                self._unread.discard(skey)
                recs_for_session: list[dict] = []
            else:
                bucket = self._touch_bucket_locked(skey)
                bucket.clear()
                for item in normed[: self.MAX_RECORDS_PER_SESSION]:
                    bucket[item["id"]] = item
                    if item["state"] in ("blocked", "error", "done"):
                        self._unread.add(skey)
                recs_for_session = self._sorted_records(bucket.values())
        if broadcast:
            BROKER.publish_activity(skey, recs_for_session)
        return recs_for_session

    def report(
        self,
        node_ip: str,
        name: str,
        *,
        record_id: str = "default",
        state: str = "working",
        kind: str = "",
        progress: int | None = None,
        app: str = "",
        title: str = "",
        msg: str = "",
        broadcast: bool = True,
    ) -> dict:
        full = koreops.full_name(name)
        skey = f"{node_ip}/{full}"
        st = str(state or "idle").strip().lower()
        if st == "clear":
            self.clear(skey, record_id=record_id)
            return {"ok": True, "cleared": True, "session_key": skey}
        if st not in ACTIVITY_PRIORITY_RANK:
            st = "idle"
        prog_val: int | None = None
        if progress is not None and st in ("working", "blocked"):
            if isinstance(progress, bool):
                raise ValueError("progress must be an integer")
            try:
                prog_val = max(0, min(100, int(progress)))
            except (TypeError, ValueError) as exc:
                raise ValueError(f"invalid progress value: {progress!r}") from exc
        rec = {
            "session_key": skey,
            "node_ip": str(node_ip),
            "name": full,
            "id": str(record_id or "default")[:128],
            "state": st,
            "kind": str(kind or "") if st == "blocked" else "",
            "progress": prog_val,
            "app": str(app or "")[:32],
            "title": str(title or "")[:192],
            "msg": str(msg or "")[:2048],
            "priority": int(ACTIVITY_PRIORITY_RANK.get(st, 10)),
            "updated_at": time.time(),
        }
        with self._mu:
            bucket = self._touch_bucket_locked(skey)
            bucket[rec["id"]] = rec
            bucket.move_to_end(rec["id"])
            while len(bucket) > self.MAX_RECORDS_PER_SESSION:
                bucket.popitem(last=False)
            if st in ("blocked", "error", "done"):
                self._unread.add(skey)
            recs_for_session = self._sorted_records(bucket.values())
        if broadcast:
            BROKER.publish_activity(skey, recs_for_session)
        return rec

    @staticmethod
    def _sorted_records(items) -> list[dict]:
        return sorted(
            (dict(r) for r in items),
            key=lambda r: (-int(r.get("priority") or 0), -float(r.get("updated_at") or 0.0)),
        )

    @staticmethod
    def _forward_pty_ack(session_key: str, record_id: str = "") -> None:
        if "/" not in session_key:
            return
        nip, full = session_key.split("/", 1)
        try:
            br = state_mod.bridge()
            if nip == br._local_node_ip():
                rt_dir = _canonical_pty_runtime_dir()
                if os.path.exists(os.path.join(rt_dir, "daemon.sock")):
                    from kore.backends.native_pty import NativePtyClient  # noqa: PLC0415
                    ncli = NativePtyClient(runtime_dir=rt_dir, auto_start=False)
                    if hasattr(ncli, "activity_ack"):
                        ncli.activity_ack(full, record_id=(record_id or None))
            else:
                req: dict = {"session": full}
                if record_id:
                    req["record_id"] = record_id
                br.node_runtime_call(nip, "pty_activity_ack", req)
        except Exception:  # noqa: BLE001
            pass

    def ack(self, session_key: str, record_id: str = "") -> None:
        with self._mu:
            self._unread.discard(session_key)
            bucket = self._records.get(session_key)
            if bucket is not None:
                if record_id:
                    bucket.pop(record_id, None)
                else:
                    for rid, rec in list(bucket.items()):
                        if rec.get("state") in ("done", "error"):
                            bucket.pop(rid, None)
            recs = self._sorted_records(bucket.values()) if bucket else []
        try:
            _WS_RPC_POOL.submit(self._forward_pty_ack, session_key, record_id)
        except Exception:  # noqa: BLE001
            pass
        BROKER.publish_activity(session_key, recs)

    def clear(self, session_key: str, record_id: str = "") -> None:
        with self._mu:
            bucket = self._records.get(session_key)
            if bucket is not None:
                if record_id:
                    bucket.pop(record_id, None)
                else:
                    bucket.clear()
            recs = self._sorted_records(bucket.values()) if bucket else []
        try:
            _WS_RPC_POOL.submit(self._forward_pty_ack, session_key, record_id)
        except Exception:  # noqa: BLE001
            pass
        BROKER.publish_activity(session_key, recs)

    def set_muted(self, session_key: str, muted: bool) -> None:
        with self._mu:
            if muted:
                if len(self._muted) >= self.MAX_SESSIONS * 4:
                    self._muted.pop()
                self._muted.add(session_key)
            else:
                self._muted.discard(session_key)

    def set_unread(self, session_key: str, unread: bool) -> None:
        with self._mu:
            if unread:
                if len(self._unread) >= self.MAX_SESSIONS * 4:
                    self._unread.pop()
                self._unread.add(session_key)
            else:
                self._unread.discard(session_key)

    def list_records(self, *, session_key: str = "", include_idle: bool = True) -> list[dict]:
        merged: list[dict] = []
        seen_keys: set[tuple[str, str]] = set()
        with self._mu:
            muted_copy = set(self._muted)
            unread_copy = set(self._unread)
            for skey, bucket in self._records.items():
                if session_key and skey != session_key:
                    continue
                for rid, rec in bucket.items():
                    if not include_idle and rec.get("state") == "idle":
                        continue
                    item = dict(rec)
                    item["muted"] = skey in muted_copy
                    item["unread"] = skey in unread_copy
                    merged.append(item)
                    seen_keys.add((skey, rid))
        # Poll live OSC 7501 activity from local PtyDaemon (only when socket already exists)
        try:
            br = state_mod.bridge()
            self_ip = br._local_node_ip()
            rt_dir = _canonical_pty_runtime_dir()
            sock_path = os.path.join(rt_dir, "daemon.sock")
            if os.path.exists(sock_path) and (not session_key or session_key.startswith(self_ip + "/")):
                from kore.backends.native_pty import NativePtyClient  # noqa: PLC0415
                ncli = NativePtyClient(runtime_dir=rt_dir, auto_start=False)
                target_sess = session_key.split("/", 1)[1] if (session_key and "/" in session_key) else ""
                pty_res = ncli.activity(target_sess)
                pty_recs = pty_res.get("records") if isinstance(pty_res, dict) else []
                for raw in (pty_recs or []):
                    if not isinstance(raw, dict):
                        continue
                    r_name = koreops.full_name(str(raw.get("name") or raw.get("session") or target_sess or ""))
                    if not r_name:
                        continue
                    r_skey = f"{self_ip}/{r_name}"
                    if session_key and r_skey != session_key:
                        continue
                    item = self._normalize_rec(self_ip, r_name, r_skey, raw)
                    if item is None:
                        continue
                    if not include_idle and item["state"] == "idle":
                        continue
                    key_pair = (r_skey, item["id"])
                    if key_pair in seen_keys:
                        continue
                    item["muted"] = r_skey in muted_copy
                    item["unread"] = r_skey in unread_copy
                    merged.append(item)
                    seen_keys.add(key_pair)
        except Exception:  # noqa: BLE001
            pass
        # Poll live OSC 7501 activity from reverse-connected remote nodes concurrently (bounded total deadline)
        try:
            hub = _get_reverse_hub()
            if hub is not None:
                rem_targets: list[tuple[str, str]] = []
                for rec in list(hub.list_nodes()):
                    rem_ip = str(rec.get("node_ip") or "") if isinstance(rec, dict) else str(rec or "")
                    if not rem_ip:
                        continue
                    if session_key and not session_key.startswith(rem_ip + "/"):
                        continue
                    rem_sess = session_key.split("/", 1)[1] if (session_key and "/" in session_key) else ""
                    rem_targets.append((rem_ip, rem_sess))
                if rem_targets:
                    def _poll_rem(pair: tuple[str, str]) -> tuple[str, str, dict | None]:
                        rip, rsess = pair
                        try:
                            res = hub.rpc(
                                rip,
                                "runtime",
                                {"op": "pty_activity", "params": {"session": rsess}},
                                timeout=1.2,
                            )
                            return rip, rsess, (res if isinstance(res, dict) else None)
                        except Exception:  # noqa: BLE001
                            return rip, rsess, None

                    pool = concurrent.futures.ThreadPoolExecutor(max_workers=min(8, len(rem_targets)))
                    try:
                        futs = [pool.submit(_poll_rem, pair) for pair in rem_targets]
                        done_futs, _pending = concurrent.futures.wait(futs, timeout=1.5)
                        for fut in done_futs:
                            try:
                                rem_ip, rem_sess, r_act = fut.result(timeout=0)
                            except Exception:  # noqa: BLE001
                                continue
                            for raw in ((r_act.get("records") if isinstance(r_act, dict) else None) or []):
                                if not isinstance(raw, dict):
                                    continue
                                r_name = koreops.full_name(str(raw.get("name") or raw.get("session") or rem_sess or ""))
                                if not r_name:
                                    continue
                                r_skey = f"{rem_ip}/{r_name}"
                                if session_key and r_skey != session_key:
                                    continue
                                item = self._normalize_rec(rem_ip, r_name, r_skey, raw)
                                if item is None:
                                    continue
                                if not include_idle and item["state"] == "idle":
                                    continue
                                key_pair = (r_skey, item["id"])
                                if key_pair in seen_keys:
                                    continue
                                item["muted"] = r_skey in muted_copy
                                item["unread"] = r_skey in unread_copy
                                merged.append(item)
                                seen_keys.add(key_pair)
                    finally:
                        pool.shutdown(wait=False, cancel_futures=True)
        except Exception:  # noqa: BLE001
            pass
        # Merge durable session projections so busy/waiting sessions surface even without OSC 7501
        try:
            for proj in EVENT_STORE.list_projections(limit=200):
                skey = str(proj.get("session_key") or "")
                if not skey or (session_key and skey != session_key):
                    continue
                pst = str(proj.get("status") or "idle").strip().lower()
                mapped = {
                    "waiting": "blocked",
                    "busy": "working",
                    "running": "working",
                    "error": "error",
                    "done": "done",
                }.get(pst, "idle")
                if not include_idle and mapped == "idle":
                    continue
                if any(sk == skey for sk, _rid in seen_keys):
                    continue
                merged.append({
                    "session_key": skey,
                    "node_ip": str(proj.get("node_ip") or ""),
                    "name": str(proj.get("name") or ""),
                    "id": "projection",
                    "state": mapped,
                    "kind": "permission" if mapped == "blocked" else "",
                    "progress": None,
                    "app": str(proj.get("provider") or ""),
                    "title": str(proj.get("title") or proj.get("name") or ""),
                    "msg": "",
                    "priority": int(ACTIVITY_PRIORITY_RANK.get(mapped, 10)),
                    "updated_at": float(proj.get("updated_at") or 0.0),
                    "muted": skey in muted_copy,
                    "unread": skey in unread_copy,
                })
        except Exception:  # noqa: BLE001
            pass
        return self._sorted_records(merged)

    def close_check(self, node_ip: str, name: str) -> dict:
        full = koreops.full_name(name)
        skey = f"{node_ip}/{full}"
        recs = self.list_records(session_key=skey, include_idle=False)
        with self._mu:
            unread = skey in self._unread
        busy_items = [
            {
                "id": r["id"],
                "state": r["state"],
                "app": r.get("app") or "",
                "title": r.get("title") or "",
                "msg": r.get("msg") or "",
            }
            for r in recs
            if r.get("state") in ("working", "blocked", "error", "done")
        ]
        return {
            "ok": True,
            "session_key": skey,
            "node_ip": node_ip,
            "name": full,
            "busy": bool(busy_items or unread),
            "unread": unread,
            "items": busy_items,
        }


class _AudioRegistry:
    """REX-22 Remote audio block state & binary AUDIO_PCM (0x08) frame collector."""

    def __init__(self) -> None:
        self._mu = threading.Lock()
        self.enabled = False
        self.codec = "pcm16k_mono"
        self.frames_rx = 0
        self.bytes_rx = 0
        self.last_seq = 0
        self._recent: collections.deque[dict] = collections.deque(maxlen=64)

    def status(self) -> dict:
        with self._mu:
            return {
                "ok": True,
                "enabled": self.enabled,
                "codec": self.codec,
                "frames_rx": self.frames_rx,
                "bytes_rx": self.bytes_rx,
                "last_seq": self.last_seq,
            }

    def configure(self, *, enabled: bool | None = None, codec: str | None = None) -> dict:
        with self._mu:
            if enabled is not None:
                self.enabled = bool(enabled)
            if codec is not None:
                c = str(codec).strip().lower()
                if c not in ("pcm16k_mono", "pcm48k_stereo"):
                    raise ValueError(f"unsupported audio codec: {codec!r}")
                self.codec = c
            return {
                "ok": True,
                "enabled": self.enabled,
                "codec": self.codec,
                "frames_rx": self.frames_rx,
                "bytes_rx": self.bytes_rx,
            }

    def ingest_frame(self, sub_id: int, seq: int, payload: bytes) -> dict:
        if len(payload) < 2:
            return {"ok": False, "error": "audio frame too short"}
        codec_id = payload[0]
        direction = payload[1]
        pcm = payload[2:]
        with self._mu:
            self.frames_rx += 1
            self.bytes_rx += len(pcm)
            self.last_seq = int(seq)
            rec = {
                "sub_id": int(sub_id),
                "seq": int(seq),
                "codec_id": int(codec_id),
                "direction": int(direction),
                "bytes": len(pcm),
                "ts": time.time(),
            }
            self._recent.append(rec)
        return {"ok": True, **rec}


class _FallbackPortTunnelManager:
    """Stdlib fallback for `/api/kore/tunnels` when `kore.multihost.port_tunnel` isn't merged yet."""

    def __init__(self) -> None:
        self._mu = threading.Lock()
        self._tunnels: dict[str, dict] = {}

    def create_tunnel(
        self,
        node_ip: str,
        *,
        direction: str = "L",
        bind_port: int = 0,
        target_host: str = "127.0.0.1",
        target_port: int = 0,
        ephemeral_oauth: bool = False,
    ) -> dict:
        d = str(direction or "L").upper()
        if d not in ("L", "R"):
            raise ValueError("direction must be 'L' or 'R'")
        tport = int(target_port)
        if not (1 <= tport <= 65535):
            raise ValueError("target_port must be 1..65535")
        bport = int(bind_port or 0)
        if bport == 0:
            with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
                s.bind(("127.0.0.1", 0))
                bport = int(s.getsockname()[1])
        tid = f"tun_{'oauth_' if ephemeral_oauth else ''}{secrets.token_hex(5)}"
        rec = {
            "tunnel_id": tid,
            "node_ip": str(node_ip),
            "direction": d,
            "bind_host": "127.0.0.1",
            "bind_port": bport,
            "target_host": str(target_host or "127.0.0.1"),
            "target_port": tport,
            "state": "active",
            "created_at": time.time(),
            "ephemeral_oauth": bool(ephemeral_oauth),
        }
        with self._mu:
            self._tunnels[tid] = rec
        return dict(rec)

    def close_tunnel(self, tunnel_id: str) -> bool:
        with self._mu:
            return self._tunnels.pop(str(tunnel_id or ""), None) is not None

    def list_tunnels(self) -> list[dict]:
        with self._mu:
            return [dict(v) for v in self._tunnels.values()]


WS_SESSIONS = _WsSessionManager()
TERM_RESUME_BUFFERS = _TermResumeStore()
OWNERSHIP = _BlockOwnershipManager()
UNDO_MANAGER = _UndoCloseManager()
ACTIVITY = _ActivityAggregator()
AUDIO = _AudioRegistry()
PORT_TUNNELS = _PortTunnelManager() if _PortTunnelManager is not None else _FallbackPortTunnelManager()
try:
    from kore.multihost.kore_open import OAuthTunnelCoordinator as _OAuthTunnelCoordinator
except Exception:  # noqa: BLE001
    _OAuthTunnelCoordinator = None
OAUTH_COORDINATOR = _OAuthTunnelCoordinator(PORT_TUNNELS) if _OAuthTunnelCoordinator is not None else None
try:
    _init_hub = _get_reverse_hub()
    if _init_hub is not None and hasattr(PORT_TUNNELS, "attach_reverse_hub"):
        PORT_TUNNELS.attach_reverse_hub(_init_hub)
except Exception:  # noqa: BLE001
    pass
_UPLOAD_QUOTA_MU = threading.Lock()
_UPLOAD_USAGE: dict[str, int] = {}  # session_key -> cumulative bytes uploaded
_UPLOAD_USAGE_MAX_KEYS = 4096
_LAYOUT_OP_MU = threading.Lock()

_SERVER_ID_MU = threading.Lock()
_SERVER_ID_CACHE: str = ""
_ENTITY_REG_MU = threading.Lock()
_ENTITY_REG_CACHE: tuple[str, int, int, object] | None = None


def _get_server_id() -> str:
    global _SERVER_ID_CACHE
    with _SERVER_ID_MU:
        if _SERVER_ID_CACHE:
            return _SERVER_ID_CACHE
        state_home = os.path.expanduser(os.environ.get("KORE_STATE_HOME") or _STATE_HOME or "~/.kore")
        sid_path = os.path.join(state_home, "server_id")
        try:
            if os.path.isfile(sid_path):
                val = open(sid_path, encoding="utf-8").read().strip()
                if val:
                    _SERVER_ID_CACHE = val
                    return val
        except OSError:
            pass
        val = f"srv_{secrets.token_hex(8)}"
        try:
            os.makedirs(state_home, exist_ok=True)
            tmp = f"{sid_path}.tmp.{os.getpid()}"
            with open(tmp, "w", encoding="utf-8") as fh:
                fh.write(val + "\n")
            os.chmod(tmp, 0o600)
            os.replace(tmp, sid_path)
        except OSError:
            pass
        _SERVER_ID_CACHE = val
        return val


def _get_entity_registry():
    """Load/reload the host-local EntityRegistry (mtime-checked so cross-process writes are visible)."""
    global _ENTITY_REG_CACHE
    from kore.protocols.entity_ids import (  # noqa: PLC0415
        EntityRegistry,
        default_local_entity_registry_path,
    )
    path = default_local_entity_registry_path()
    try:
        st = os.stat(path)
        mtime_ns, size = st.st_mtime_ns, st.st_size
    except OSError:
        mtime_ns, size = -1, -1
    with _ENTITY_REG_MU:
        if _ENTITY_REG_CACHE is not None:
            c_path, c_mtime, c_size, c_reg = _ENTITY_REG_CACHE
            if c_path == path and c_mtime == mtime_ns and c_size == size:
                return c_reg
        reg = EntityRegistry(path)
        _ENTITY_REG_CACHE = (path, mtime_ns, size, reg)
        return reg


_SERVER_ACTIONS_CATALOG: tuple[dict, ...] = (
    {
        "id": "layout.split",
        "scope": "server",
        "summary": "Split an anchor pane in the workspace layout and sync live to browsers.",
        "schema": {
            "type": "object",
            "properties": {
                "direction": {"type": "string", "enum": ["right", "left", "above", "below"]},
                "ratio": {"type": "number"},
                "anchor_group_id": {"type": "string"},
                "anchor_block_id": {"type": "string"},
                "tab": {"type": "object"},
                "focus": {"type": "boolean"},
            },
        },
    },
    {
        "id": "layout.focus",
        "scope": "server",
        "summary": "Focus a pane by direction, index, group_id, block_id, or session_key.",
        "schema": {
            "type": "object",
            "properties": {
                "direction": {"type": "string", "enum": ["left", "right", "up", "down", "next", "prev"]},
                "group_id": {"type": "string"},
                "block_id": {"type": "string"},
                "session_key": {"type": "string"},
                "index": {"type": "integer"},
                "wrap": {"type": "boolean"},
            },
        },
    },
    {
        "id": "layout.zoom",
        "scope": "server",
        "summary": "Toggle or explicitly set pane zoom state.",
        "schema": {
            "type": "object",
            "properties": {
                "group_id": {"type": "string"},
                "block_id": {"type": "string"},
                "mode": {"type": "string", "enum": ["toggle", "on", "off"]},
            },
        },
    },
    {
        "id": "layout.move",
        "scope": "server",
        "summary": "Move a pane beside an anchor pane without restarting its process.",
        "schema": {
            "type": "object",
            "properties": {
                "source_group_id": {"type": "string"},
                "source_block_id": {"type": "string"},
                "direction": {"type": "string", "enum": ["right", "left", "above", "below"]},
                "anchor_group_id": {"type": "string"},
                "anchor_block_id": {"type": "string"},
                "ratio": {"type": "number"},
            },
        },
    },
    {
        "id": "layout.swap",
        "scope": "server",
        "summary": "Swap two panes in place.",
        "schema": {
            "type": "object",
            "properties": {
                "a_group_id": {"type": "string"},
                "a_block_id": {"type": "string"},
                "b_group_id": {"type": "string"},
                "b_block_id": {"type": "string"},
            },
        },
    },
    {
        "id": "layout.resize",
        "scope": "server",
        "summary": "Resize a pane's split ratio by explicit ratio, delta, or direction+step.",
        "schema": {
            "type": "object",
            "properties": {
                "group_id": {"type": "string"},
                "block_id": {"type": "string"},
                "ratio": {"type": "number"},
                "delta": {"type": "number"},
                "direction": {"type": "string", "enum": ["left", "right", "up", "down"]},
                "step": {"type": "number"},
            },
        },
    },
    {
        "id": "layout.balance",
        "scope": "server",
        "summary": "Equalize split ratios across the active workspace.",
        "schema": {"type": "object", "properties": {"force": {"type": "boolean"}, "workspace_id": {"type": "string"}}},
    },
    {
        "id": "layout.close_group",
        "scope": "server",
        "summary": "Close a pane group in the active workspace.",
        "schema": {"type": "object", "properties": {"group_id": {"type": "string"}, "block_id": {"type": "string"}}},
    },
    {
        "id": "layout.window.new",
        "scope": "server",
        "summary": "Create a new workspace/window tab.",
        "schema": {"type": "object", "properties": {"label": {"type": "string"}, "tab": {"type": "object"}, "focus": {"type": "boolean"}}},
    },
    {
        "id": "layout.window.close",
        "scope": "server",
        "summary": "Close a workspace/window tab.",
        "schema": {"type": "object", "properties": {"workspace_id": {"type": "string"}, "index": {"type": "integer"}, "label": {"type": "string"}}},
    },
    {
        "id": "layout.window.rename",
        "scope": "server",
        "summary": "Rename a workspace/window tab.",
        "schema": {
            "type": "object",
            "properties": {"workspace_id": {"type": "string"}, "index": {"type": "integer"}, "label": {"type": "string"}},
            "required": ["label"],
        },
    },
    {
        "id": "layout.window.move",
        "scope": "server",
        "summary": "Reorder a workspace/window tab.",
        "schema": {"type": "object", "properties": {"workspace_id": {"type": "string"}, "index": {"type": "integer"}, "before": {"type": "string"}, "after": {"type": "string"}}},
    },
    {
        "id": "layout.window.focus",
        "scope": "server",
        "summary": "Switch active workspace/window tab.",
        "schema": {"type": "object", "properties": {"workspace_id": {"type": "string"}, "index": {"type": "integer"}, "label": {"type": "string"}, "direction": {"type": "string"}}},
    },
    {
        "id": "session.list",
        "scope": "server",
        "summary": "List managed sessions across the cluster.",
        "schema": {"type": "object", "properties": {"scan": {"type": "string", "enum": ["registry", "cluster"]}}},
    },
    {
        "id": "session.status",
        "scope": "server",
        "summary": "Inspect live status of one session.",
        "schema": {"type": "object", "properties": {"node_ip": {"type": "string"}, "name": {"type": "string"}}},
    },
    {
        "id": "session.rename",
        "scope": "server",
        "summary": "Set user display title for a session.",
        "schema": {"type": "object", "properties": {"session_key": {"type": "string"}, "label": {"type": "string"}}, "required": ["label"]},
    },
    {
        "id": "cluster.status",
        "scope": "server",
        "summary": "Cluster roster and host system metrics snapshot.",
        "schema": {"type": "object", "properties": {}},
    },
    {
        "id": "cluster.hosts",
        "scope": "server",
        "summary": "Merged cluster worker nodes and saved HostRegistry entries.",
        "schema": {"type": "object", "properties": {}},
    },
    {
        "id": "ui.prompt",
        "scope": "server",
        "summary": "Broadcast cross-client interactive modal prompt (input|pick|confirm).",
        "schema": {
            "type": "object",
            "properties": {
                "mode": {"type": "string", "enum": ["input", "pick", "confirm"]},
                "title": {"type": "string"},
                "options": {"type": "array"},
                "timeout_s": {"type": "number"},
            },
            "required": ["title"],
        },
    },
)

_BLOCK_METHODS_CATALOG: tuple[dict, ...] = (
    {
        "id": "terminal.clear",
        "scope": "block",
        "summary": "Clear terminal viewport and scrollback.",
        "schema": {"type": "object", "properties": {}},
    },
    {
        "id": "terminal.reset",
        "scope": "block",
        "summary": "Send full terminal reset (RIS).",
        "schema": {"type": "object", "properties": {}},
    },
    {
        "id": "terminal.process",
        "scope": "block",
        "summary": "Inspect foreground process name and PID of a terminal block.",
        "schema": {"type": "object", "properties": {}},
    },
    {
        "id": "terminal.ports",
        "scope": "block",
        "summary": "List listening TCP ports on the terminal block's host.",
        "schema": {"type": "object", "properties": {}},
    },
    {
        "id": "terminal.modes",
        "scope": "block",
        "summary": "Inspect terminal dimensions and alt-screen/cursor/bracketed-paste modes.",
        "schema": {"type": "object", "properties": {}},
    },
    {
        "id": "terminal.format",
        "scope": "block",
        "summary": "Capture formatted terminal output (viewport/plain/ansi/html/json).",
        "schema": {
            "type": "object",
            "properties": {
                "mode": {"type": "string", "enum": ["viewport", "plain", "ansi", "html", "json"]},
                "lines": {"type": "integer"},
                "ansi": {"type": "boolean"},
            },
        },
    },
    {
        "id": "terminal.program_status",
        "scope": "block",
        "summary": "Inspect OSC 7501/hook activity and agent program status for a terminal block.",
        "schema": {"type": "object", "properties": {}},
    },
    {
        "id": "terminal.pwd",
        "scope": "block",
        "summary": "Inspect live working directory (OSC 7 / procfs) of a terminal block.",
        "schema": {"type": "object", "properties": {}},
    },
)

_DEFAULT_CLIENT_ACTIONS_CATALOG: tuple[dict, ...] = (
    {"id": "session.select", "scope": "client", "summary": "Select a session in the browser workbench.", "schema": {"type": "object", "properties": {"session_key": {"type": "string"}, "node_ip": {"type": "string"}, "name": {"type": "string"}}}},
    {"id": "pane.split.right", "scope": "client", "summary": "Split focused pane horizontally to the right.", "schema": {"type": "object", "properties": {"ratio": {"type": "number"}}}},
    {"id": "pane.split.down", "scope": "client", "summary": "Split focused pane vertically downward.", "schema": {"type": "object", "properties": {"ratio": {"type": "number"}}}},
    {"id": "pane.split.auto", "scope": "client", "summary": "Auto-split focused pane along its longer axis.", "schema": {"type": "object", "properties": {}}},
    {"id": "pane.zoom", "scope": "client", "summary": "Toggle or set zoom on a browser pane.", "schema": {"type": "object", "properties": {"group_id": {"type": "string"}, "mode": {"type": "string", "enum": ["toggle", "on", "off"]}}}},
    {"id": "pane.float", "scope": "client", "summary": "Pop focused pane out into a floating overlay.", "schema": {"type": "object", "properties": {"group_id": {"type": "string"}}}},
    {"id": "pane.balance", "scope": "client", "summary": "Balance split sizes in the active browser workspace.", "schema": {"type": "object", "properties": {}}},
    {"id": "pane.focus", "scope": "client", "summary": "Focus a pane by direction or group_id in the browser.", "schema": {"type": "object", "properties": {"direction": {"type": "string"}, "group_id": {"type": "string"}}}},
    {"id": "pane.close", "scope": "client", "summary": "Close a pane in the browser workbench.", "schema": {"type": "object", "properties": {"group_id": {"type": "string"}}}},
    {"id": "pane.swap", "scope": "client", "summary": "Swap two browser panes.", "schema": {"type": "object", "properties": {"a": {"type": "string"}, "b": {"type": "string"}}}},
    {"id": "pane.move", "scope": "client", "summary": "Move a browser pane relative to an anchor.", "schema": {"type": "object", "properties": {"source": {"type": "string"}, "direction": {"type": "string"}, "anchor": {"type": "string"}, "ratio": {"type": "number"}}}},
    {"id": "chrome.toggle_sidebar", "scope": "client", "summary": "Toggle the browser workbench left sidebar.", "schema": {"type": "object", "properties": {"open": {"type": "boolean"}}}},
    {"id": "activity.toggle", "scope": "client", "summary": "Toggle the activity drawer in the browser.", "schema": {"type": "object", "properties": {}}},
    {"id": "palette.open", "scope": "client", "summary": "Open the command palette in the browser.", "schema": {"type": "object", "properties": {"query": {"type": "string"}}}},
    {"id": "client.url.open", "scope": "client", "summary": "Open a URL in the browser client.", "schema": {"type": "object", "properties": {"url": {"type": "string"}}, "required": ["url"]}},
    {"id": "quick_terminal.toggle", "scope": "client", "summary": "Toggle quick terminal drawer.", "schema": {"type": "object", "properties": {}}},
    {"id": "nav.back", "scope": "client", "summary": "Navigate back in focus history.", "schema": {"type": "object", "properties": {}}},
    {"id": "nav.forward", "scope": "client", "summary": "Navigate forward in focus history.", "schema": {"type": "object", "properties": {}}},
)


def _local_pty_socket_path() -> str:
    try:
        from kore.backends.native_pty import default_pty_socket_path  # noqa: PLC0415
        return default_pty_socket_path(_canonical_pty_runtime_dir())
    except Exception:  # noqa: BLE001
        return os.path.join(_canonical_pty_runtime_dir(), "pty-daemon.sock")


def _local_pty_list_sessions() -> list[dict]:
    """Fast read of live local PtyDaemon sessions without ever auto-starting the daemon."""
    sock_p = _local_pty_socket_path()
    if not sock_p or not os.path.exists(sock_p):
        return []
    try:
        from kore.backends.native_pty import NativePtyClient  # noqa: PLC0415
        client = NativePtyClient(runtime_dir=_canonical_pty_runtime_dir(), auto_start=False)
        rows = client.list_sessions()
        return [r for r in rows if isinstance(r, dict)]
    except Exception:  # noqa: BLE001
        return []


def _local_pty_session_info(name: str) -> dict | None:
    """Fast read of a single local PtyDaemon session's live metadata (never auto-starts)."""
    nm = str(name or "").strip()
    if not nm:
        return None
    sock_p = _local_pty_socket_path()
    if not sock_p or not os.path.exists(sock_p):
        return None
    try:
        from kore.backends.native_pty import NativePtyClient  # noqa: PLC0415
        client = NativePtyClient(runtime_dir=_canonical_pty_runtime_dir(), auto_start=False)
        info = client.info(nm)
        return info if isinstance(info, dict) else None
    except Exception:  # noqa: BLE001
        return None


def _upsert_session_into_roster_cache(session_rec: dict) -> None:
    """Optimistically insert/update a newly started session in BROKER's roster cache (zero-lag)."""
    nip = str(session_rec.get("node_ip") or "").strip()
    nm = str(session_rec.get("name") or "").strip()
    if not (nip and nm):
        return
    try:
        cur = BROKER.latest_roster()
        if not isinstance(cur, dict):
            cur = {"ok": True, "nodes": [{"node_ip": nip}], "sessions": [], "labels": _labels_load()}
        existing = [dict(s) for s in (cur.get("sessions") or []) if isinstance(s, dict)]
        skey = f"{nip}/{nm}"
        merged_entry = {
            "node_ip": nip,
            "name": nm,
            "session_key": skey,
            "entity_id": str(session_rec.get("session_id") or session_rec.get("entity_id") or ""),
            "session_id": str(session_rec.get("session_id") or session_rec.get("entity_id") or ""),
            "block_id": str(session_rec.get("block_id") or ""),
            "provider": str(session_rec.get("provider") or "shell"),
            "runtime": str(session_rec.get("runtime") or "native-pty"),
            "cwd": str(session_rec.get("cwd") or "~"),
            "alive": True,
            "state": "running",
        }
        replaced = False
        for i, s in enumerate(existing):
            if str(s.get("node_ip") or "") == nip and str(s.get("name") or "") == nm:
                existing[i] = {**s, **{k: v for k, v in merged_entry.items() if v != ""}}
                replaced = True
                break
        if not replaced:
            existing.append(merged_entry)
        BROKER.publish_roster({**cur, "sessions": existing}, force=True)
    except Exception:  # noqa: BLE001
        pass


def _enrich_layout_op_params(params: dict) -> dict:
    """Pre-resolve block:/session:/name targets to canonical (session_key, block_id, session_id)
    and stamp block_id/session_id onto newly created tabs before invoking layout_ops."""
    out = dict(params) if isinstance(params, dict) else {}

    target_slots = (
        (("anchor_group_id", "anchor_block_id", "anchor_session_key", "anchor_session", "anchor_session_id"),
         "anchor_block_id", "anchor_session_key", "anchor_session_id"),
        (("group_id", "target", "block_id", "session_key", "session_id"),
         "block_id", "session_key", "session_id"),
        (("source_group_id", "source_block_id", "source_session_key", "source_session_id"),
         "source_block_id", "source_session_key", "source_session_id"),
        (("target_group_id", "target_block_id", "target_session_key", "target_session_id"),
         "target_block_id", "target_session_key", "target_session_id"),
        (("a_group_id", "a", "a_block_id", "a_session_key", "a_session_id"),
         "a_block_id", "a_session_key", "a_session_id"),
        (("b_group_id", "b", "b_block_id", "b_session_key", "b_session_id"),
         "b_block_id", "b_session_key", "b_session_id"),
    )

    for probe_keys, dst_blk, dst_skey, dst_sid in target_slots:
        if out.get(dst_skey) and out.get(dst_blk) and out.get(dst_sid):
            continue
        query = ""
        for pk in probe_keys:
            val = str(out.get(pk) or "").strip()
            if val:
                query = val
                break
        if not query:
            continue
        try:
            st_r, r_doc = _resolve_targets([query])
        except Exception:  # noqa: BLE001
            continue
        if st_r == 200 and isinstance(r_doc, dict) and r_doc.get("resolved"):
            hit = r_doc["resolved"][0]
            if hit.get("session_key") and not out.get(dst_skey):
                out[dst_skey] = str(hit["session_key"])
            if hit.get("block_id") and not out.get(dst_blk):
                out[dst_blk] = str(hit["block_id"])
            if hit.get("session_id") and not out.get(dst_sid):
                out[dst_sid] = str(hit["session_id"])

    # Stamp block_id / session_id / entity_id onto tab created by split / window.new
    tab = out.get("tab")
    if isinstance(tab, dict):
        tab_copy = dict(tab)
        t_skey = str(tab_copy.get("session_key") or "").strip()
        t_nip = str(tab_copy.get("node_ip") or "").strip()
        t_nm = str(tab_copy.get("name") or "").strip()
        if t_skey and "/" in t_skey and not (t_nip and t_nm):
            p_nip, p_nm = t_skey.split("/", 1)
            t_nip = t_nip or p_nip
            t_nm = t_nm or p_nm
            tab_copy["node_ip"] = t_nip
            tab_copy["name"] = t_nm
        if t_nip and t_nm:
            full_t = koreops.full_name(t_nm) if koreops.NAME_RE.match(t_nm) else t_nm
            tab_copy["name"] = full_t
            skey_t = f"{t_nip}/{full_t}"
            if not tab_copy.get("block_id") or not tab_copy.get("session_id"):
                ereg = _get_entity_registry()
                sid = str(tab_copy.get("session_id") or tab_copy.get("entity_id") or ereg.key_to_id("session", skey_t) or "")
                bid = str(
                    tab_copy.get("block_id")
                    or ereg.key_to_id("block", f"{skey_t}/0")
                    or ereg.key_to_id("block", skey_t)
                    or ""
                )
                if (not sid or not bid) and t_nip == str(state_mod.bridge()._local_node_ip() or ""):
                    pinfo = _local_pty_session_info(full_t)
                    if isinstance(pinfo, dict):
                        sid = sid or str(pinfo.get("entity_id") or "")
                        bid = bid or str(pinfo.get("block_id") or "")
                if sid:
                    tab_copy["session_id"] = sid
                    tab_copy.setdefault("entity_id", sid)
                if bid:
                    tab_copy["block_id"] = bid
        out["tab"] = tab_copy
    return out


def _apply_layout_op_atomic(
    op: str,
    params: dict | None = None,
    *,
    profile: str = "default",
    origin_client_id: str = "",
) -> dict:
    """Serialize layout read -> apply_layout_op -> save -> publish_layout_sync atomically."""
    prof = str(profile or "default").strip() or "default"
    enriched_params = _enrich_layout_op_params(params or {})
    with _LAYOUT_OP_MU:
        cur = EVENT_STORE.get_layout(prof)
        cur_payload = cur.get("payload") if isinstance(cur, dict) and isinstance(cur.get("payload"), dict) else {}
        sessions: list[dict] = []
        if not cur_payload or not isinstance(cur_payload.get("workspaces"), dict) or not cur_payload.get("workspaces"):
            roster = BROKER.latest_roster()
            if not isinstance(roster, dict):
                try:
                    roster = _build_roster_snapshot(scan="registry", force=False)
                except Exception:  # noqa: BLE001
                    roster = {}
            seen_skeys: set[str] = set()
            ereg = _get_entity_registry()
            if isinstance(roster, dict) and isinstance(roster.get("sessions"), list):
                for s in roster["sessions"]:
                    if not isinstance(s, dict):
                        continue
                    snip = str(s.get("node_ip") or "").strip()
                    snm = str(s.get("name") or "").strip()
                    if not (snip and snm):
                        continue
                    skey = f"{snip}/{snm}"
                    seen_skeys.add(skey)
                    sc = dict(s)
                    if not sc.get("session_id"):
                        sc["session_id"] = str(sc.get("entity_id") or ereg.key_to_id("session", skey) or "")
                    if not sc.get("block_id"):
                        sc["block_id"] = str(ereg.key_to_id("block", f"{skey}/0") or ereg.key_to_id("block", skey) or "")
                    sessions.append(sc)
            local_ip = str(state_mod.bridge()._local_node_ip() or "127.0.0.1")
            for ps in _local_pty_list_sessions():
                pnm = str(ps.get("name") or "").strip()
                pnip = str(ps.get("node_ip") or local_ip).strip() or local_ip
                if not pnm:
                    continue
                skey = f"{pnip}/{pnm}"
                if skey in seen_skeys:
                    continue
                seen_skeys.add(skey)
                sessions.append({
                    "node_ip": pnip,
                    "name": pnm,
                    "entity_id": str(ps.get("entity_id") or ""),
                    "session_id": str(ps.get("entity_id") or ""),
                    "block_id": str(ps.get("block_id") or ""),
                    "provider": str(ps.get("provider") or "shell"),
                    "runtime": "native-pty",
                    "cwd": str(ps.get("live_cwd") or ps.get("cwd") or "~"),
                    "label": str(ps.get("label") or ps.get("title") or pnm),
                })
        new_payload, meta = layout_ops_mod.apply_layout_op(
            cur_payload,
            op,
            enriched_params,
            sessions=sessions,
        )
        cur_rev = int(cur.get("revision") or 0) if isinstance(cur, dict) else 0
        saved = EVENT_STORE.save_layout(
            new_payload,
            profile=prof,
            expected_revision=cur_rev,
            strict=True,
            updated_by=origin_client_id or "server",
        )
    if saved.get("ok"):
        BROKER.publish_layout_sync(
            saved["profile"],
            saved["revision"],
            saved["payload"],
            origin_client_id=origin_client_id,
        )
    return {
        "ok": bool(saved.get("ok", True)),
        "revision": int(saved.get("revision") or 0),
        "profile": str(saved.get("profile") or prof),
        **meta,
        "payload": saved.get("payload", new_payload),
    }


def _merge_hosts_view() -> list[dict]:
    """Merge HostRegistry + live cluster worker nodes + labels with server_id deduplication."""
    br = state_mod.bridge()
    self_ip = str(br._local_node_ip() or "127.0.0.1")
    self_sid = _get_server_id()
    labels = _labels_load().get("nodes") or {}
    hreg = br.host_registry() if hasattr(br, "host_registry") else None
    reg_entries = hreg.deduplicated_view() if hreg is not None else []
    if hasattr(br, "agents_prune"):
        agents = br.agents_prune()
    elif hasattr(br, "agents_load"):
        agents = br.agents_load()
    else:
        agents = {}
    if not isinstance(agents, dict):
        agents = {}
    def _agent_is_online(ip: str) -> bool:
        if ip == self_ip:
            return True
        rec_a = agents.get(ip)
        return isinstance(rec_a, dict) and (rec_a.get("reachable", True) is not False)
    roster = BROKER.latest_roster()
    sess_counts: dict[str, int] = {}
    if isinstance(roster, dict):
        for s in roster.get("sessions") or []:
            if isinstance(s, dict) and s.get("node_ip"):
                nip = str(s["node_ip"])
                sess_counts[nip] = sess_counts.get(nip, 0) + 1

    rows_by_key: dict[str, dict] = {}
    ip_to_alias: dict[str, str] = {}

    # 1. Saved HostRegistry entries
    for ent in reg_entries:
        alias = str(ent.get("alias") or "").strip()
        if not alias:
            continue
        nip = str(ent.get("node_ip") or "").strip()
        lbl_rec = labels.get(nip) if nip else None
        lbl_name = str(lbl_rec.get("name") or "") if isinstance(lbl_rec, dict) else ""
        row = {
            "alias": alias,
            "label": lbl_name or alias,
            "node_ip": nip,
            "endpoints": list(ent.get("endpoints") or []),
            "server_id": str(ent.get("server_id") or ""),
            "source": "registry",
            "online": bool(nip and _agent_is_online(nip) and not ent.get("suspended", False)),
            "suspended": bool(ent.get("suspended", False)),
            "last_endpoint": str(ent.get("last_endpoint") or ""),
            "duplicate_of": str(ent.get("duplicate_of") or ""),
            "note": str(ent.get("note") or ""),
            "sessions_count": sess_counts.get(nip, 0) if nip else 0,
            "updated_at": float(ent.get("updated_at") or 0.0),
        }
        rows_by_key[alias] = row
        if nip and nip not in ip_to_alias:
            ip_to_alias[nip] = alias

    # 2. Local node + live cluster worker agents
    cluster_ips = [self_ip] + [ip for ip in sorted(agents.keys()) if ip != self_ip]
    for nip in cluster_ips:
        ag = agents.get(nip) if isinstance(agents.get(nip), dict) else {}
        lbl_rec = labels.get(nip) if isinstance(labels.get(nip), dict) else {}
        lbl_name = str(lbl_rec.get("name") or "").strip()
        is_local = nip == self_ip
        susp = bool(hreg.is_suspended(nip)) if hreg is not None else False
        ag_url = str(ag.get("agent_url") or "")
        ag_sessions = ag.get("sessions") if isinstance(ag.get("sessions"), list) else None
        scount = len(ag_sessions) if ag_sessions is not None else sess_counts.get(nip, 0)
        if nip in ip_to_alias:
            existing = rows_by_key[ip_to_alias[nip]]
            existing["source"] = "local+registry" if is_local else "cluster+registry"
            existing["online"] = _agent_is_online(nip) and not susp
            existing["suspended"] = existing["suspended"] or susp
            existing["sessions_count"] = scount
            if is_local and not existing["server_id"]:
                existing["server_id"] = self_sid
            if ag_url and ag_url not in existing["endpoints"]:
                existing["endpoints"].append(ag_url)
            if lbl_name:
                existing["label"] = lbl_name
            continue
        alias = lbl_name or ("local" if is_local else nip)
        if alias in rows_by_key:
            alias = nip
        eps = [f"http://{self_ip}:{PORT}"] if is_local else ([ag_url] if ag_url else [])
        rows_by_key[alias] = {
            "alias": alias,
            "label": lbl_name or (socket.gethostname() if is_local else nip),
            "node_ip": nip,
            "endpoints": eps,
            "server_id": self_sid if is_local else str(ag.get("server_id") or ""),
            "source": "local" if is_local else "cluster",
            "online": _agent_is_online(nip) and not susp,
            "suspended": susp,
            "last_endpoint": eps[0] if eps else "",
            "duplicate_of": "",
            "note": "",
            "sessions_count": scount,
            "updated_at": float(ag.get("last_seen") or time.time()),
        }
        ip_to_alias[nip] = alias

    # 3. Cross-source server_id deduplication
    seen_sid: dict[str, str] = {}
    ordered = sorted(
        rows_by_key.values(),
        key=lambda r: (0 if r["node_ip"] == self_ip else 1, 0 if r["online"] else 1, r["alias"]),
    )
    for row in ordered:
        sid = str(row.get("server_id") or "").strip()
        if not sid:
            continue
        primary = seen_sid.get(sid)
        if primary is None:
            seen_sid[sid] = row["alias"]
            row["duplicate_of"] = ""
            row["note"] = ""
        elif primary != row["alias"]:
            row["duplicate_of"] = primary
            row["note"] = f"Same server as {primary}"
    return ordered


def _is_loopback_ip(ip: str) -> bool:
    """Return True for loopback/unspecified host addresses that should normalize to local_node_ip."""
    return str(ip or "").strip().lower() in ("127.0.0.1", "localhost", "::1", "0.0.0.0")


def _resolve_targets(
    queries: list[str],
    *,
    kinds: list[str] | None = None,
    context: dict | None = None,
    roster: dict | None = None,
) -> tuple[int, dict]:
    """Polymorphic target resolver for `POST /api/kore/resolve`."""
    ctx = context if isinstance(context, dict) else {}
    local_ip = str(state_mod.bridge()._local_node_ip() or "127.0.0.1")
    ctx_node = str(ctx.get("node_ip") or "").strip()
    if _is_loopback_ip(ctx_node) and not _is_loopback_ip(local_ip):
        ctx_node = local_ip
    strict_context = bool(ctx.get("strict_context") or ctx.get("strict"))
    want_kinds = {str(k).strip().lower() for k in (kinds or []) if str(k).strip()}

    if roster is None:
        roster = BROKER.latest_roster()
        if not isinstance(roster, dict):
            try:
                roster = _build_roster_snapshot(scan="registry", force=False)
            except Exception:  # noqa: BLE001
                roster = {"sessions": [], "nodes": [], "labels": _labels_load()}

    sessions_raw = [s for s in (roster.get("sessions") or []) if isinstance(s, dict)]
    labels_all = _labels_load()
    sess_labels = labels_all.get("sessions") or {}
    node_labels = labels_all.get("nodes") or {}
    sess_titles = _session_titles_load()
    ereg = _get_entity_registry()
    entities = ereg.list_entities()

    # Load saved layout for workspace/window lookup and block->window mapping
    lay_doc = EVENT_STORE.get_layout("default")
    lay_payload = lay_doc.get("payload") if isinstance(lay_doc, dict) and isinstance(lay_doc.get("payload"), dict) else {}
    workspaces = lay_payload.get("workspaces") if isinstance(lay_payload.get("workspaces"), dict) else {}

    # Map session_key -> window_id (workspace_id) from layout
    skey_to_wid: dict[str, str] = {}
    block_to_wid: dict[str, str] = {}
    for wid, ws in workspaces.items():
        if not isinstance(ws, dict):
            continue
        wlay = ws.get("layout") if isinstance(ws.get("layout"), dict) else {}
        for tab in (wlay.get("tabs") or {}).values():
            if not isinstance(tab, dict):
                continue
            tnip = str(tab.get("node_ip") or "")
            tnm = str(tab.get("name") or "")
            if tnip and tnm:
                skey_to_wid.setdefault(f"{tnip}/{tnm}", str(wid))
            for bk in ("block_id", "entity_id"):
                if tab.get(bk):
                    block_to_wid.setdefault(str(tab[bk]), str(wid))

    # Build canonical session records keyed by session_key
    by_skey: dict[str, dict] = {}
    for s in sessions_raw:
        nip = str(s.get("node_ip") or "").strip()
        nm = str(s.get("name") or "").strip()
        if not (nip and nm):
            continue
        skey = f"{nip}/{nm}"
        lbl_r = sess_labels.get(skey) if isinstance(sess_labels.get(skey), dict) else {}
        tit_r = sess_titles.get(skey) if isinstance(sess_titles.get(skey), dict) else {}
        label = str(lbl_r.get("name") or tit_r.get("title") or s.get("label") or s.get("title") or nm)
        sess_eid = str(s.get("session_id") or s.get("entity_id") or ereg.key_to_id("session", skey) or "")
        blk_eid = str(
            s.get("block_id")
            or ereg.key_to_id("block", f"{skey}/0")
            or ereg.key_to_id("block", skey)
            or ereg.key_to_id("block", nm)
            or ""
        )
        by_skey[skey] = {
            "kind": "session",
            "id": sess_eid or skey,
            "entity_id": sess_eid,
            "session_id": sess_eid,
            "block_id": blk_eid,
            "window_id": skey_to_wid.get(skey) or block_to_wid.get(blk_eid, ""),
            "node_ip": nip,
            "name": nm,
            "session_key": skey,
            "label": label,
            "backend": str(s.get("runtime") or s.get("backend") or ""),
            "provider": str(s.get("detected_provider") or s.get("provider") or ""),
        }

    # Merge live local NativePtyBackend sessions for zero-lag resolution before roster poll
    for ps in _local_pty_list_sessions():
        p_nm = str(ps.get("name") or "").strip()
        if not p_nm:
            continue
        p_nip = str(ps.get("node_ip") or "").strip()
        if not p_nip or (_is_loopback_ip(p_nip) and not _is_loopback_ip(local_ip)):
            p_nip = local_ip
        skey = f"{p_nip}/{p_nm}"
        p_eid = str(ps.get("entity_id") or ereg.key_to_id("session", skey) or "")
        p_bid = str(
            ps.get("block_id")
            or ereg.key_to_id("block", f"{skey}/0")
            or ereg.key_to_id("block", skey)
            or ""
        )
        p_prov = str(ps.get("detected_provider") or ps.get("provider") or "")
        if skey in by_skey:
            cur_rec = by_skey[skey]
            if p_eid and not cur_rec["session_id"]:
                cur_rec["session_id"] = p_eid
                cur_rec["entity_id"] = p_eid
                cur_rec["id"] = p_eid
            if p_bid and not cur_rec["block_id"]:
                cur_rec["block_id"] = p_bid
            if not cur_rec["backend"]:
                cur_rec["backend"] = "native-pty"
            if not cur_rec["provider"] and p_prov:
                cur_rec["provider"] = p_prov
        else:
            lbl_r = sess_labels.get(skey) if isinstance(sess_labels.get(skey), dict) else {}
            tit_r = sess_titles.get(skey) if isinstance(sess_titles.get(skey), dict) else {}
            label = str(lbl_r.get("name") or tit_r.get("title") or ps.get("label") or ps.get("title") or p_nm)
            by_skey[skey] = {
                "kind": "session",
                "id": p_eid or skey,
                "entity_id": p_eid,
                "session_id": p_eid,
                "block_id": p_bid,
                "window_id": skey_to_wid.get(skey) or block_to_wid.get(p_bid, ""),
                "node_ip": p_nip,
                "name": p_nm,
                "session_key": skey,
                "label": label,
                "backend": "native-pty",
                "provider": p_prov or "shell",
            }

    # Index EntityRegistry records (including block:<hex>, session:<hex>, window:<hex>, node:<hex>)
    ent_by_id: dict[str, dict] = {}
    for rec in entities:
        eid = str(rec.get("entity_id") or "")
        if not eid:
            continue
        ekind = str(rec.get("kind") or "")
        ekey = str(rec.get("key") or "")
        emeta = rec.get("meta") if isinstance(rec.get("meta"), dict) else {}
        elabel = str(rec.get("label") or ekey)
        # Try to link entity to owning session (handling both `<node_ip>/<name>` and `<node_ip>/<name>/<pane>`)
        skey = ""
        nip = str(emeta.get("node_ip") or "")
        nm = str(emeta.get("name") or emeta.get("session") or "")
        if "/" in ekey:
            parts = ekey.split("/")
            if len(parts) >= 2 and parts[0] and parts[1]:
                p_nip, p_nm = parts[0], parts[1]
                skey = f"{p_nip}/{p_nm}"
                nip = nip or p_nip
                nm = nm or p_nm
            else:
                skey = ekey
                p_nip, p_nm = ekey.split("/", 1)
                nip = nip or p_nip
                nm = nm or p_nm
        elif emeta.get("session_key"):
            skey = str(emeta["session_key"])
            if "/" in skey:
                parts = skey.split("/")
                p_nip, p_nm = parts[0], parts[1]
                skey = f"{p_nip}/{p_nm}"
                nip = nip or p_nip
                nm = nm or p_nm
        elif nm and nip:
            skey = f"{nip}/{nm}"
        else:
            # Match by session name alone if unique in roster
            name_hits = [k for k, v in by_skey.items() if v["name"] == ekey or v["name"] == nm]
            if len(name_hits) == 1:
                skey = name_hits[0]
                nip = by_skey[skey]["node_ip"]
                nm = by_skey[skey]["name"]

        # Normalize loopback keys minted by NativePtyBackend (`127.0.0.1/<name>`) to `local_ip`
        if _is_loopback_ip(nip) and not _is_loopback_ip(local_ip):
            nip = local_ip
        if skey and not _is_loopback_ip(local_ip):
            sk_head, _, sk_tail = skey.partition("/")
            if _is_loopback_ip(sk_head) and sk_tail:
                skey = f"{local_ip}/{sk_tail}"
        elif not skey and nip and nm:
            skey = f"{nip}/{nm}"

        owner = by_skey.get(skey) if skey else None
        if owner is not None:
            if ekind == "block" and not owner["block_id"]:
                owner["block_id"] = eid
            elif ekind == "session" and not owner["session_id"]:
                owner["session_id"] = eid
                owner["entity_id"] = eid
                owner["id"] = eid

        sess_id_resolved = (
            owner["session_id"]
            if owner is not None
            else (eid if ekind == "session" else str(emeta.get("session_id") or (ereg.key_to_id("session", skey) if skey else "") or ""))
        )
        blk_id_resolved = (
            eid
            if ekind == "block"
            else (
                owner["block_id"]
                if owner is not None
                else str(
                    emeta.get("block_id")
                    or (ereg.key_to_id("block", f"{skey}/0") if skey else "")
                    or (ereg.key_to_id("block", skey) if skey else "")
                    or ""
                )
            )
        )
        win_id_resolved = (
            eid
            if ekind == "window"
            else (block_to_wid.get(blk_id_resolved) or (skey_to_wid.get(skey) if skey else "") or str(emeta.get("window_id") or ""))
        )
        ent_by_id[eid] = {
            "kind": ekind,
            "id": eid,
            "entity_id": eid,
            "session_id": sess_id_resolved,
            "block_id": blk_id_resolved,
            "window_id": win_id_resolved,
            "node_ip": owner["node_ip"] if owner is not None else nip,
            "name": owner["name"] if owner is not None else nm,
            "session_key": skey,
            "label": owner["label"] if (owner is not None and owner["label"]) else elabel,
            "backend": owner["backend"] if owner is not None else str(emeta.get("backend") or emeta.get("runtime") or ""),
            "provider": owner["provider"] if owner is not None else str(emeta.get("provider") or ""),
        }

    # Window records from layout workspaces
    win_records: dict[str, dict] = {}
    for wid, ws in workspaces.items():
        if not isinstance(ws, dict):
            continue
        win_records[str(wid)] = {
            "kind": "window",
            "id": str(wid),
            "entity_id": str(wid),
            "session_id": "",
            "block_id": "",
            "window_id": str(wid),
            "node_ip": str(ws.get("node_ip") or ""),
            "name": str(ws.get("title") or wid),
            "session_key": "",
            "label": str(ws.get("title") or wid),
            "backend": "",
            "provider": "",
        }

    def _dedup_candidates(cands: list[dict]) -> list[dict]:
        seen_keys: set[tuple[str, str]] = set()
        out: list[dict] = []
        for c in cands:
            dk = (str(c.get("session_key") or c.get("id") or ""), str(c.get("block_id") or c.get("window_id") or c.get("id") or ""))
            if dk not in seen_keys:
                seen_keys.add(dk)
                out.append(c)
        return out

    def _resolve_one(raw_q: str) -> tuple[str, list[dict]]:
        q = str(raw_q or "").strip()
        if not q:
            return "not_found", []
        q_low = q.lower()

        # 1. Exact full entity_id (block:<hex>, session:<hex>, window:<hex>, node:<hex>)
        if ":" in q and q in ent_by_id:
            rec = dict(ent_by_id[q])
            # Full block:<hex> ALWAYS resolves its owning session even when kinds=["session"]!
            if rec["kind"] == "block" and want_kinds and "block" not in want_kinds and "session" in want_kinds:
                if rec.get("session_key") or rec.get("session_id"):
                    rec = {**rec, "resolved_from": "block", "kind": "session", "id": rec.get("session_id") or rec.get("session_key") or rec["id"]}
                else:
                    return "not_found", []
            # Full session:<hex> ALSO resolves its primary block/pane when kinds=["block"]!
            elif rec["kind"] == "session" and want_kinds and "session" not in want_kinds and "block" in want_kinds:
                if rec.get("block_id") or rec.get("session_key"):
                    rec = {**rec, "resolved_from": "session", "kind": "block", "id": rec.get("block_id") or rec["id"]}
                else:
                    return "not_found", []
            elif want_kinds and rec["kind"] not in want_kinds:
                return "not_found", []
            return "exact_entity_id", [rec]

        # 2. Exact workspace/window ID (e.g. ws-1)
        if q in win_records and (not want_kinds or "window" in want_kinds):
            return "exact_window_id", [dict(win_records[q])]

        # 3. Exact <node_ip>/<name> (or <node_ip>/<short_name> -> kore-<short_name>)
        if "/" in q and (not want_kinds or "session" in want_kinds or "block" in want_kinds):
            q_nip, q_nm = q.split("/", 1)
            q_full = koreops.full_name(q_nm) if q_nm else ""
            for cand_key in (q, f"{q_nip}/{q_full}"):
                if cand_key in by_skey:
                    return "exact_session_key", [dict(by_skey[cand_key])]
            # Check EntityRegistry keys too
            for rec in ent_by_id.values():
                if rec["session_key"] in (q, f"{q_nip}/{q_full}"):
                    if not want_kinds or rec["kind"] in want_kinds or (
                        rec["kind"] in ("session", "block") and ("session" in want_kinds or "block" in want_kinds)
                    ):
                        return "exact_session_key", [dict(rec)]

        # 4. Exact full name or short name (`api` -> `kore-api`)
        if not want_kinds or "session" in want_kinds or "block" in want_kinds:
            prefixed = koreops.full_name(q) if koreops.NAME_RE.match(q) else q
            name_hits = [
                dict(v)
                for v in by_skey.values()
                if v["name"] == q or v["name"] == prefixed
            ]
            if strict_context and ctx_node:
                name_hits = [h for h in name_hits if h["node_ip"] == ctx_node]
            if len(name_hits) > 1 and ctx_node:
                local_hits = [h for h in name_hits if h["node_ip"] == ctx_node]
                if len(local_hits) == 1:
                    return "name_context_node", local_hits
            if len(name_hits) == 1:
                return "exact_name", name_hits
            if len(name_hits) > 1:
                return "ambiguous", _dedup_candidates(name_hits)

        # 5. Label / title match (sessions, entities, windows)
        label_hits: list[dict] = []
        if not want_kinds or "session" in want_kinds or "block" in want_kinds:
            for v in by_skey.values():
                if v["label"].strip().lower() == q_low:
                    label_hits.append(dict(v))
        if not want_kinds or "window" in want_kinds:
            for w in win_records.values():
                if w["label"].strip().lower() == q_low:
                    label_hits.append(dict(w))
        for rec in ent_by_id.values():
            if want_kinds and rec["kind"] not in want_kinds:
                continue
            if rec["label"].strip().lower() == q_low:
                label_hits.append(dict(rec))
        label_hits = _dedup_candidates(label_hits)
        if strict_context and ctx_node:
            label_hits = [h for h in label_hits if h["node_ip"] == ctx_node]
        if len(label_hits) > 1 and ctx_node:
            local_hits = [h for h in label_hits if h["node_ip"] == ctx_node]
            if len(local_hits) == 1:
                return "label_context_node", local_hits
        if len(label_hits) == 1:
            return "label", label_hits
        if len(label_hits) > 1:
            return "ambiguous", label_hits

        # 6. Node label / IP / HostRegistry alias / cluster node match when kind includes node
        if not want_kinds or "node" in want_kinds:
            node_cands: dict[str, dict] = {}
            q_norm_ip = local_ip if (_is_loopback_ip(q) and not _is_loopback_ip(local_ip)) else q

            def _add_node_cand(nip_v: str, *, alias_v: str = "", label_v: str = "", hostname_v: str = "") -> None:
                key_k = nip_v or alias_v
                if not key_k:
                    return
                lrec_n = node_labels.get(nip_v) if (nip_v and isinstance(node_labels.get(nip_v), dict)) else {}
                lbl_from_map = str(lrec_n.get("name") or "").strip()
                eff_label = lbl_from_map or label_v or alias_v or hostname_v or nip_v
                cur_n = node_cands.get(key_k)
                if cur_n is None:
                    cur_n = {
                        "kind": "node",
                        "id": (ereg.key_to_id("node", nip_v) if nip_v else "") or nip_v or alias_v,
                        "entity_id": (ereg.key_to_id("node", nip_v) if nip_v else "") or "",
                        "session_id": "",
                        "block_id": "",
                        "window_id": "",
                        "node_ip": nip_v,
                        "name": eff_label,
                        "session_key": "",
                        "label": eff_label,
                        "backend": "",
                        "provider": "",
                        "_tokens": set(),
                    }
                    node_cands[key_k] = cur_n
                for tok in (nip_v, alias_v, label_v, hostname_v, lbl_from_map):
                    t_clean = str(tok or "").strip().lower()
                    if t_clean:
                        cur_n["_tokens"].add(t_clean)
                if lbl_from_map:
                    cur_n["label"] = lbl_from_map
                    cur_n["name"] = lbl_from_map

            # Populate from merged hosts view (local, cluster agents, HostRegistry aliases)
            try:
                for hrow in _merge_hosts_view():
                    if isinstance(hrow, dict):
                        _add_node_cand(
                            str(hrow.get("node_ip") or "").strip(),
                            alias_v=str(hrow.get("alias") or "").strip(),
                            label_v=str(hrow.get("label") or "").strip(),
                        )
            except Exception:  # noqa: BLE001
                pass
            # Populate from roster nodes
            for rn in (roster.get("nodes") or []):
                if isinstance(rn, dict):
                    _add_node_cand(
                        str(rn.get("node_ip") or rn.get("ip") or "").strip(),
                        label_v=str(rn.get("label") or "").strip(),
                        hostname_v=str(rn.get("hostname") or "").strip(),
                    )
            # Populate from labels.json nodes
            for nip_l, lrec_l in node_labels.items():
                lname_l = str(lrec_l.get("name") or "").strip() if isinstance(lrec_l, dict) else ""
                _add_node_cand(str(nip_l or "").strip(), label_v=lname_l)
            # Ensure local host is always discoverable by IP or hostname
            _add_node_cand(local_ip, hostname_v=socket.gethostname())

            node_hits: list[dict] = []
            for cand in node_cands.values():
                if (q_norm_ip and cand["node_ip"] == q_norm_ip) or (q_low in cand["_tokens"]):
                    node_hits.append({k: v for k, v in cand.items() if k != "_tokens"})
            if len(node_hits) == 1:
                return "node", node_hits
            if len(node_hits) > 1:
                return "ambiguous", node_hits

        # 7. Unambiguous hex suffix (>= 4 hex chars, optional `kind:` prefix)
        suf_kind = ""
        suf_hex = q_low
        if ":" in q_low:
            suf_kind, suf_hex = q_low.split(":", 1)
        if len(suf_hex) >= 4 and re.fullmatch(r"[0-9a-f]+", suf_hex):
            suf_hits: list[dict] = []
            for eid, rec in ent_by_id.items():
                if ":" not in eid:
                    continue
                ek, ebody = eid.split(":", 1)
                if suf_kind and ek != suf_kind:
                    continue
                if want_kinds and ek not in want_kinds:
                    if not (
                        (ek == "block" and suf_kind == "block" and "session" in want_kinds)
                        or (ek == "session" and suf_kind == "session" and "block" in want_kinds)
                    ):
                        continue
                if ebody.endswith(suf_hex):
                    suf_hits.append(dict(rec))
            suf_hits = _dedup_candidates(suf_hits)
            if len(suf_hits) == 1:
                return "hex_suffix", suf_hits
            if len(suf_hits) > 1:
                return "ambiguous", suf_hits

        return "not_found", []

    resolved: list[dict] = []
    for raw_q in queries:
        mtype, cands = _resolve_one(raw_q)
        if mtype == "not_found" or not cands:
            return 404, {
                "ok": False,
                "code": "not_found",
                "query": str(raw_q),
                "error": f"target not found: {raw_q!r}",
                "candidates": [],
            }
        if mtype == "ambiguous" or len(cands) > 1:
            return 409, {
                "ok": False,
                "code": "ambiguous",
                "query": str(raw_q),
                "error": f"ambiguous target {raw_q!r} ({len(cands)} matches)",
                "candidates": cands,
            }
        resolved.append({"query": str(raw_q), "match_type": mtype, **cands[0]})
    return 200, {"ok": True, "resolved": resolved}


_TAR_MAX_MEMBERS = 20000
_TAR_MAX_BYTES = 256 * 1024 * 1024  # 256 MiB uncompressed archive cap
_TAR_POST_MAX_BYTES = int(os.environ.get("KORE_TAR_MAX_BODY", str(_TAR_MAX_BYTES)))

_FALLBACK_TAR_DENIED_DIRS = frozenset({
    ".ssh", ".aws", ".kore", ".cc-bridge-dsh", ".gnupg", ".kube", ".docker",
})
_FALLBACK_TAR_DENIED_SUBPATHS = (
    (".config", "systemd"),
    (".config", "gh"),
    (".config", "gcloud"),
)
_FALLBACK_TAR_DENIED_FILES = frozenset({
    ".token", ".netrc", ".git-credentials", "id_rsa", "id_dsa", "id_ecdsa", "id_ed25519",
    "authorized_keys", "known_hosts", "credentials", "wb.token", "agent.token", "agent.env",
})
_FALLBACK_TAR_SECRET_RE = re.compile(
    r"^(?:id_(?:rsa|dsa|ecdsa|ed25519)(?:\.pub)?|.*\.(?:pem|key|p12|pfx|jks|keystore)|\.env(?:\..*)?)$",
    re.IGNORECASE,
)


def _tar_policy_tables():
    """Load shared upload/tar denylist tables from `kore.multihost.kore_open` with safe fallbacks."""
    try:
        from kore.multihost import kore_open as _ko  # noqa: PLC0415

        denied_dirs = frozenset(getattr(_ko, "_DENIED_DIR_SEGMENTS", _FALLBACK_TAR_DENIED_DIRS)) | _FALLBACK_TAR_DENIED_DIRS
        denied_subpaths = tuple(getattr(_ko, "_DENIED_SUBPATHS", _FALLBACK_TAR_DENIED_SUBPATHS))
        denied_files = frozenset(getattr(_ko, "_DENIED_FILENAMES", _FALLBACK_TAR_DENIED_FILES)) | _FALLBACK_TAR_DENIED_FILES
        secret_re = getattr(_ko, "_SECRET_FILE_RE", _FALLBACK_TAR_SECRET_RE)
        denied_sys = tuple(getattr(_ko, "_DENIED_SYSTEM_ROOTS", ("/etc", "/proc", "/sys", "/dev", "/boot")))
        deny_pats = list(_ko._parse_fs_deny_patterns()) if hasattr(_ko, "_parse_fs_deny_patterns") else []
        return denied_dirs, denied_subpaths, denied_files, secret_re, denied_sys, deny_pats
    except Exception:  # noqa: BLE001
        return (
            _FALLBACK_TAR_DENIED_DIRS,
            _FALLBACK_TAR_DENIED_SUBPATHS,
            _FALLBACK_TAR_DENIED_FILES,
            _FALLBACK_TAR_SECRET_RE,
            ("/etc", "/proc", "/sys", "/dev", "/boot"),
            [],
        )


def _is_tar_denied_path(path_str: str, *, is_dir: bool = False) -> bool:
    """Return True if a relative or absolute path hits Kore secret dirs/files or KORE_FS_DENY."""
    raw = str(path_str or "").replace("\\", "/")
    if "\x00" in raw:
        return True
    denied_dirs, denied_subpaths, denied_files, secret_re, denied_sys, deny_pats = _tar_policy_tables()
    norm = posixpath.normpath(raw)
    if norm.startswith("/"):
        for root in denied_sys:
            r = posixpath.normpath(root)
            if norm == r or (r != "/" and norm.startswith(r + "/")):
                return True
    parts = [p for p in norm.split("/") if p and p != "."]
    lower_parts = [p.lower() for p in parts]
    for seg in lower_parts:
        if seg in denied_dirs:
            return True
    for sub in denied_subpaths:
        n_sub = len(sub)
        for i in range(len(lower_parts) - n_sub + 1):
            if tuple(lower_parts[i:i + n_sub]) == sub:
                return True
    if not is_dir and parts:
        base_low = lower_parts[-1]
        if base_low in denied_files or secret_re.match(base_low):
            return True
        wb_tok = (os.environ.get("WB_TOKEN_FILE") or "").strip()
        if wb_tok and norm.startswith("/"):
            wb_norms = {os.path.normpath(wb_tok), os.path.realpath(wb_tok)}
            if norm in wb_norms:
                return True
    for pat in deny_pats:
        if any(ch in pat for ch in "*?["):
            if fnmatch.fnmatch(norm, pat) or any(fnmatch.fnmatch(p, pat) for p in parts):
                return True
        else:
            pnorm = posixpath.normpath(pat)
            if norm == pnorm or (pnorm == "/" and norm.startswith("/")) or norm.startswith(pnorm + "/"):
                return True
    return False


def _validate_remote_tar_path(dest_dir: str, filename: str = "") -> str:
    """Validate remote tar destination syntax & secret/system denylist WITHOUT local cwd_roots/realpath."""
    raw_dir = str(dest_dir or "").strip()
    raw_fn = str(filename or "").strip()
    if not raw_dir:
        raise PermissionError("remote destination path is empty")
    if "\x00" in raw_dir or "\x00" in raw_fn:
        raise PermissionError("remote path denied (null byte in path)")
    if ".." in raw_dir.replace("\\", "/").split("/") or ".." in raw_fn.replace("\\", "/").split("/"):
        raise PermissionError(f"remote path denied (traversal '..'): {raw_dir!r}")
    norm_dir = posixpath.normpath(raw_dir.replace("\\", "/"))
    if _is_tar_denied_path(norm_dir, is_dir=True):
        raise PermissionError(f"remote destination denied by security policy: {norm_dir}")
    if raw_fn:
        full_cand = f"{norm_dir.rstrip('/')}/{raw_fn.lstrip('/')}"
        if _is_tar_denied_path(full_cand, is_dir=False):
            raise PermissionError(f"remote filename denied by security policy: {raw_fn!r}")
    return norm_dir


def _build_tar_bytes(src_path: str, *, use_gzip: bool = True) -> tuple[bytes, int]:
    """Create an in-memory tar (or tar.gz) archive of a local file or directory safely."""
    from kore.multihost.kore_open import validate_upload_destination  # noqa: PLC0415

    raw_src = os.path.abspath(os.path.expanduser(str(src_path or "").strip()))
    if not os.path.exists(raw_src):
        raise FileNotFoundError(f"path not found: {src_path!r}")
    real_src = os.path.realpath(raw_src)
    is_dir_src = os.path.isdir(real_src)
    check_dir = real_src if is_dir_src else os.path.dirname(real_src)
    check_file = "" if is_dir_src else os.path.basename(real_src)
    validate_upload_destination(check_dir, check_file)
    if _is_tar_denied_path(real_src, is_dir=is_dir_src):
        raise PermissionError(f"tar source denied by security policy: {real_src}")

    bio = io.BytesIO()
    mode = "w:gz" if use_gzip else "w"
    count = 0
    total_sz = 0
    with tarfile.open(fileobj=bio, mode=mode) as tf:
        if not is_dir_src:
            st = os.stat(real_src)
            if not stat.S_ISREG(st.st_mode):
                raise PermissionError(f"tar source is not a regular file: {src_path!r}")
            if int(st.st_size) > _TAR_MAX_BYTES:
                raise ValueError("tar archive exceeds 256 MiB uncompressed limit")
            tf.add(real_src, arcname=os.path.basename(real_src), recursive=False)
            count = 1
        else:
            root_real = real_src
            for dirpath, dirnames, filenames in os.walk(root_real, followlinks=False):
                # Never archive protected credential directories or denied subpaths
                kept_dirs: list[str] = []
                for d in sorted(dirnames):
                    sub_p = os.path.join(dirpath, d)
                    if _is_tar_denied_path(sub_p, is_dir=True):
                        continue
                    try:
                        sub_st = os.lstat(sub_p)
                    except OSError:
                        continue
                    if stat.S_ISLNK(sub_st.st_mode):
                        link_target = os.path.realpath(sub_p)
                        if not (link_target == root_real or link_target.startswith(root_real + os.sep)):
                            continue
                        if _is_tar_denied_path(link_target, is_dir=True):
                            continue
                        continue  # don't recurse into directory symlinks
                    try:
                        validate_upload_destination(sub_p)
                    except PermissionError:
                        continue
                    kept_dirs.append(d)
                dirnames[:] = kept_dirs
                rel_dir = os.path.relpath(dirpath, root_real)
                if rel_dir != ".":
                    count += 1
                    if count > _TAR_MAX_MEMBERS:
                        raise ValueError("tar archive exceeds max member count")
                    tf.add(dirpath, arcname=rel_dir, recursive=False)
                for fn in sorted(filenames):
                    full_p = os.path.join(dirpath, fn)
                    rel_p = os.path.relpath(full_p, root_real)
                    if _is_tar_denied_path(full_p, is_dir=False):
                        continue
                    try:
                        validate_upload_destination(dirpath, fn)
                    except PermissionError:
                        continue
                    try:
                        st = os.lstat(full_p)
                    except OSError:
                        continue
                    if stat.S_ISLNK(st.st_mode):
                        link_target = os.path.realpath(full_p)
                        if not (link_target == root_real or link_target.startswith(root_real + os.sep)):
                            continue  # skip symlinks escaping root
                        if _is_tar_denied_path(link_target, is_dir=os.path.isdir(link_target)):
                            continue
                    elif stat.S_ISREG(st.st_mode):
                        total_sz += int(st.st_size)
                        if total_sz > _TAR_MAX_BYTES:
                            raise ValueError("tar archive exceeds 256 MiB uncompressed limit")
                    else:
                        continue  # skip FIFOs, Unix sockets, device nodes
                    count += 1
                    if count > _TAR_MAX_MEMBERS:
                        raise ValueError("tar archive exceeds max member count")
                    tf.add(full_p, arcname=rel_p, recursive=False)
    return bio.getvalue(), count


def _validate_tar_members(
    tf: tarfile.TarFile,
    real_dest: str,
    *,
    validate_local: bool = True,
) -> tuple[list[tuple[tarfile.TarInfo, str]], int]:
    """Strictly validate EVERY tar member BEFORE extracting a single byte."""
    from kore.multihost.kore_open import validate_upload_destination  # noqa: PLC0415

    members = tf.getmembers()
    if len(members) > _TAR_MAX_MEMBERS:
        raise ValueError(f"tar archive has too many entries ({len(members)} > {_TAR_MAX_MEMBERS})")

    dest_norm = posixpath.normpath(real_dest.replace("\\", "/")) if not validate_local else os.path.normpath(real_dest)
    validated: list[tuple[tarfile.TarInfo, str]] = []
    symlink_paths: set[str] = set()
    all_member_parts: list[tuple[str, list[str]]] = []
    total_bytes = 0

    def _under_dest(cand: str) -> bool:
        c = posixpath.normpath(cand) if not validate_local else os.path.normpath(cand)
        sep = "/" if not validate_local else os.sep
        return c == dest_norm or (dest_norm == sep and c.startswith(sep)) or c.startswith(dest_norm + sep)

    def _check_policy(path_val: str, is_dir: bool) -> None:
        if validate_local:
            if is_dir:
                validate_upload_destination(path_val)
            else:
                validate_upload_destination(os.path.dirname(path_val), os.path.basename(path_val))
            if _is_tar_denied_path(path_val, is_dir=is_dir):
                raise PermissionError(f"tar entry denied by security policy: {path_val}")
        else:
            if is_dir:
                _validate_remote_tar_path(path_val)
            else:
                _validate_remote_tar_path(posixpath.dirname(path_val), posixpath.basename(path_val))

    for m in members:
        raw_name = str(m.name or "")
        if "\x00" in raw_name:
            raise PermissionError("tar entry rejected: null byte in path")
        if raw_name.startswith(("/", "\\")) or re.match(r"^[A-Za-z]:", raw_name):
            raise PermissionError(f"tar entry rejected (absolute path): {raw_name!r}")
        if m.isdev() or m.ischr() or m.isblk() or m.isfifo():
            raise PermissionError(f"tar entry rejected (special device/fifo node): {raw_name!r}")
        if not (m.isreg() or m.isdir() or m.issym() or m.islnk()):
            raise PermissionError(f"tar entry rejected (unsupported member type): {raw_name!r}")

        parts = [seg for seg in raw_name.replace("\\", "/").split("/") if seg and seg != "."]
        if any(seg == ".." for seg in parts):
            raise PermissionError(f"tar entry rejected (path traversal '..'): {raw_name!r}")
        if not parts:
            continue

        rel_clean = "/".join(parts) if not validate_local else os.path.join(*parts)
        # Prevent symlink-chain traversal through an earlier symlink directory entry
        for k in range(1, len(parts)):
            anc = "/".join(parts[:k]) if not validate_local else os.path.join(*parts[:k])
            if anc in symlink_paths:
                raise PermissionError(f"tar entry rejected (traverses symlink): {raw_name!r}")

        target_path = (
            posixpath.normpath(f"{dest_norm.rstrip('/')}/{rel_clean}")
            if not validate_local
            else os.path.normpath(os.path.join(dest_norm, rel_clean))
        )
        if not _under_dest(target_path):
            raise PermissionError(f"tar entry rejected (escapes destination): {raw_name!r}")

        # Enforce Kore protected dir & sensitive filename denylist on every member
        _check_policy(target_path, is_dir=m.isdir())

        if m.issym():
            lname = str(m.linkname or "")
            if "\x00" in lname or lname.startswith(("/", "\\")) or re.match(r"^[A-Za-z]:", lname):
                raise PermissionError(f"tar symlink rejected (absolute target): {raw_name!r} -> {lname!r}")
            lsegs = [seg for seg in lname.replace("\\", "/").split("/") if seg and seg != "."]
            # Reject '..' in symlink targets to defeat both 2-entry intra-tar and cross-tar symlink chains!
            if any(seg == ".." for seg in lsegs):
                raise PermissionError(f"tar symlink rejected (traversal '..' in linkname): {raw_name!r} -> {lname!r}")
            parent_dir = posixpath.dirname(target_path) if not validate_local else os.path.dirname(target_path)
            resolved_link = (
                posixpath.normpath(f"{parent_dir.rstrip('/')}/{lname}")
                if not validate_local
                else os.path.normpath(os.path.join(parent_dir, lname))
            )
            if not _under_dest(resolved_link):
                raise PermissionError(f"tar symlink rejected (escapes destination): {raw_name!r} -> {lname!r}")
            _check_policy(resolved_link, is_dir=False)
            symlink_paths.add(rel_clean)
        elif m.islnk():
            lname = str(m.linkname or "")
            if "\x00" in lname or lname.startswith(("/", "\\")) or re.match(r"^[A-Za-z]:", lname):
                raise PermissionError(f"tar hardlink rejected (absolute target): {raw_name!r} -> {lname!r}")
            lparts = [seg for seg in lname.replace("\\", "/").split("/") if seg and seg != "."]
            if any(seg == ".." for seg in lparts):
                raise PermissionError(f"tar hardlink rejected (traversal '..'): {raw_name!r} -> {lname!r}")
            resolved_link = (
                posixpath.normpath(f"{dest_norm.rstrip('/')}/{'/'.join(lparts)}")
                if not validate_local
                else (os.path.normpath(os.path.join(dest_norm, *lparts)) if lparts else dest_norm)
            )
            if not _under_dest(resolved_link):
                raise PermissionError(f"tar hardlink rejected (escapes destination): {raw_name!r} -> {lname!r}")
            _check_policy(resolved_link, is_dir=False)

        if m.isreg():
            total_bytes += max(0, int(m.size))
            if total_bytes > _TAR_MAX_BYTES:
                raise ValueError("tar archive exceeds 256 MiB uncompressed limit")

        all_member_parts.append((raw_name, parts))
        validated.append((m, rel_clean))

    # Second pass: catch out-of-order entries where a file/dir under `s/x` appeared BEFORE symlink `s`
    if symlink_paths:
        for raw_name, parts in all_member_parts:
            for k in range(1, len(parts)):
                anc = "/".join(parts[:k]) if not validate_local else os.path.join(*parts[:k])
                if anc in symlink_paths:
                    raise PermissionError(f"tar entry rejected (traverses symlink): {raw_name!r}")
    return validated, total_bytes


def _extract_tar_atomic(raw_bytes: bytes, dest_dir: str) -> dict:
    """Validate all tar entries first, stage into a temp dir in dest parent, verify & commit atomically."""
    from kore.multihost.kore_open import validate_upload_destination  # noqa: PLC0415

    abs_dest = validate_upload_destination(dest_dir)
    dest_existed = os.path.exists(abs_dest)
    os.makedirs(abs_dest, exist_ok=True)
    real_dest = os.path.realpath(abs_dest)
    dest_parent = os.path.dirname(real_dest)

    bio = io.BytesIO(raw_bytes)
    with tarfile.open(fileobj=bio, mode="r:*") as tf:
        validated, total_bytes = _validate_tar_members(tf, real_dest, validate_local=True)
        # Stage extraction in a private sibling dir inside real_dest's parent (falls back to inside real_dest)
        stage_name = f".kore-tar-stage.{secrets.token_hex(8)}"
        stage_dir = os.path.join(dest_parent, stage_name)
        try:
            os.makedirs(stage_dir, mode=0o700, exist_ok=False)
        except OSError:
            stage_dir = os.path.join(real_dest, stage_name)
            os.makedirs(stage_dir, mode=0o700, exist_ok=False)
        real_stage = os.path.realpath(stage_dir)
        extracted_files: list[str] = []
        staged_symlinks: list[tuple[str, str]] = []
        try:
            for member, rel_clean in validated:
                st_target = os.path.join(stage_dir, rel_clean)
                # Ensure no symlink exists on any ancestor path inside stage_dir
                rel_parts = rel_clean.split(os.sep)
                cur_s = stage_dir
                for seg in rel_parts[:-1]:
                    cur_s = os.path.join(cur_s, seg)
                    if os.path.islink(cur_s):
                        raise PermissionError(f"tar entry rejected (staged ancestor symlink): {rel_clean!r}")
                if member.isdir():
                    if os.path.lexists(st_target) and (os.path.islink(st_target) or not os.path.isdir(st_target)):
                        raise ValueError(f"tar conflict: directory collides with non-directory {rel_clean!r}")
                    os.makedirs(st_target, exist_ok=True)
                elif member.isreg():
                    os.makedirs(os.path.dirname(st_target), exist_ok=True)
                    if os.path.isdir(st_target) and not os.path.islink(st_target):
                        raise ValueError(f"tar conflict: file collides with directory {rel_clean!r}")
                    src_f = tf.extractfile(member)
                    if src_f is None:
                        continue
                    flags = os.O_WRONLY | os.O_CREAT | os.O_TRUNC | getattr(os, "O_NOFOLLOW", 0)
                    if os.path.islink(st_target):
                        os.unlink(st_target)
                    fd = os.open(st_target, flags, (int(member.mode) & 0o777) or 0o644)
                    with os.fdopen(fd, "wb") as out_f:
                        shutil.copyfileobj(src_f, out_f, 65536)
                    os.chmod(st_target, (int(member.mode) & 0o777) or 0o644)
                    extracted_files.append(rel_clean)
                elif member.issym():
                    os.makedirs(os.path.dirname(st_target), exist_ok=True)
                    if os.path.isdir(st_target) and not os.path.islink(st_target):
                        raise ValueError(f"tar conflict: symlink collides with directory {rel_clean!r}")
                    if os.path.lexists(st_target):
                        os.unlink(st_target)
                    os.symlink(member.linkname, st_target)
                    staged_symlinks.append((rel_clean, st_target))
                    extracted_files.append(rel_clean)
                elif member.islnk():
                    os.makedirs(os.path.dirname(st_target), exist_ok=True)
                    lparts = [seg for seg in member.linkname.replace("\\", "/").split("/") if seg and seg != "."]
                    link_src = os.path.join(stage_dir, *lparts)
                    if os.path.exists(link_src) and not os.path.islink(link_src):
                        real_lsrc = os.path.realpath(link_src)
                        if not (real_lsrc == real_stage or real_lsrc.startswith(real_stage + os.sep)):
                            raise PermissionError(f"tar hardlink rejected (escapes stage): {rel_clean!r}")
                        if os.path.lexists(st_target):
                            os.unlink(st_target)
                        os.link(link_src, st_target)
                        extracted_files.append(rel_clean)

            # Post-stage verification: every staged symlink must resolve strictly inside real_stage!
            for rel_clean, st_target in staged_symlinks:
                res_s = os.path.realpath(st_target)
                if not (res_s == real_stage or res_s.startswith(real_stage + os.sep)):
                    raise PermissionError(f"tar symlink rejected (resolved target escapes destination): {rel_clean!r}")

            # Pre-flight validation against real_dest BEFORE committing a single entry (no partial commit!):
            # 1) Reject extracting through ANY pre-existing symlink in real_dest
            # 2) Reject file/dir type collisions before mutating real_dest
            for member, rel_clean in validated:
                rel_parts = rel_clean.split(os.sep)
                cur_d = real_dest
                for seg in rel_parts[:-1]:
                    cur_d = os.path.join(cur_d, seg)
                    if os.path.islink(cur_d):
                        raise PermissionError(f"tar extraction rejected (pre-existing symlink ancestor): {rel_clean!r}")
                    if os.path.lexists(cur_d) and not os.path.isdir(cur_d):
                        raise ValueError(f"tar conflict: ancestor {cur_d!r} is not a directory")
                dst_leaf = os.path.join(real_dest, rel_clean)
                if member.isdir():
                    if os.path.islink(dst_leaf):
                        raise PermissionError(f"tar extraction rejected (pre-existing symlink at directory): {rel_clean!r}")
                    if os.path.lexists(dst_leaf) and not os.path.isdir(dst_leaf):
                        raise ValueError(f"tar conflict: cannot replace existing file with directory {rel_clean!r}")
                else:
                    if os.path.isdir(dst_leaf) and not os.path.islink(dst_leaf):
                        raise ValueError(f"tar conflict: cannot replace existing directory with file {rel_clean!r}")
                    if os.path.islink(dst_leaf):
                        lt = os.path.realpath(dst_leaf)
                        if not (lt == real_dest or lt.startswith(real_dest + os.sep)):
                            raise PermissionError(f"tar extraction rejected (pre-existing escaping symlink): {rel_clean!r}")

            # Fast atomic swap when destination was newly created and empty (stage_dir in parent)
            can_swap = (
                not dest_existed
                and os.path.dirname(stage_dir) == dest_parent
                and not os.listdir(real_dest)
            )
            if can_swap:
                try:
                    os.rmdir(real_dest)
                    os.replace(stage_dir, real_dest)
                    os.chmod(real_dest, 0o755)
                except OSError:
                    os.makedirs(real_dest, exist_ok=True)
                    can_swap = False

            if not can_swap:
                # Commit staged tree into real_dest (all pre-flight checks already passed)
                for dirpath, dirnames, filenames in os.walk(stage_dir):
                    rel_d = os.path.relpath(dirpath, stage_dir)
                    dst_d = real_dest if rel_d == "." else os.path.join(real_dest, rel_d)
                    if rel_d != ".":
                        cur_chk = real_dest
                        for seg in rel_d.split(os.sep):
                            cur_chk = os.path.join(cur_chk, seg)
                            if os.path.islink(cur_chk):
                                raise PermissionError(f"tar extraction rejected (symlink in commit path): {rel_d!r}")
                        os.makedirs(dst_d, exist_ok=True)
                    for fn in filenames:
                        s_file = os.path.join(dirpath, fn)
                        d_file = os.path.join(dst_d, fn)
                        os.replace(s_file, d_file)
                    for dn in list(dirnames):
                        s_sub = os.path.join(dirpath, dn)
                        if os.path.islink(s_sub):
                            d_sub = os.path.join(dst_d, dn)
                            os.replace(s_sub, d_sub)
                            dirnames.remove(dn)
        finally:
            if os.path.exists(stage_dir):
                shutil.rmtree(stage_dir, ignore_errors=True)

    return {
        "ok": True,
        "dest": real_dest,
        "extracted": len(validated),
        "files": extracted_files,
        "bytes": total_bytes,
    }


def _parse_finite_float(raw, default: float, *, field: str = "value") -> float:
    """Coerce optional JSON numeric field to a finite float, raising ValueError on bad input."""
    if raw is None or raw == "":
        return float(default)
    if isinstance(raw, bool):
        raise ValueError(f"invalid {field}: expected number, got bool")
    try:
        v = float(raw)
    except (TypeError, ValueError) as exc:
        raise ValueError(f"invalid {field}: {raw!r}") from exc
    if not math.isfinite(v):
        raise ValueError(f"invalid {field}: must be finite")
    return v


def _parse_strict_int(raw, default: int, *, field: str = "value") -> int:
    """Coerce optional JSON numeric field to int, raising ValueError on bad input."""
    if raw is None or raw == "":
        return int(default)
    if isinstance(raw, bool):
        raise ValueError(f"invalid {field}: expected integer, got bool")
    try:
        return int(raw)
    except (TypeError, ValueError) as exc:
        raise ValueError(f"invalid {field}: {raw!r}") from exc


def _reserve_upload_quota(skey: str, nbytes: int) -> bool:
    """Atomically reserve upload quota bytes; bounds dict size against arbitrary session headers."""
    with _UPLOAD_QUOTA_MU:
        if skey not in _UPLOAD_USAGE and len(_UPLOAD_USAGE) >= _UPLOAD_USAGE_MAX_KEYS:
            # Evict oldest zero/non-zero entry to prevent unbounded memory growth
            oldest = next(iter(_UPLOAD_USAGE))
            _UPLOAD_USAGE.pop(oldest, None)
        used = _UPLOAD_USAGE.get(skey, 0)
        if used + nbytes > UPLOAD_MAX_TERM_BYTES:
            return False
        _UPLOAD_USAGE[skey] = used + nbytes
        return True


def _release_upload_quota(skey: str, nbytes: int, *, prune_if_zero: bool = True) -> None:
    """Release reserved upload quota bytes and remove zeroed entries."""
    with _UPLOAD_QUOTA_MU:
        cur = _UPLOAD_USAGE.get(skey, 0)
        nxt = max(0, cur - max(0, int(nbytes)))
        if nxt == 0 and prune_if_zero:
            _UPLOAD_USAGE.pop(skey, None)
        else:
            _UPLOAD_USAGE[skey] = nxt


def _prune_upload_usage(session_key: str, full_name: str = "") -> None:
    """Release per-session upload quota tracking when a session stops or exits."""
    with _UPLOAD_QUOTA_MU:
        if session_key:
            _UPLOAD_USAGE.pop(session_key, None)
        if full_name:
            suffix = "/" + full_name
            for k in [k for k in _UPLOAD_USAGE if k == full_name or k.endswith(suffix)]:
                _UPLOAD_USAGE.pop(k, None)


def _validate_upload_node(node_ip: str) -> None:
    """Enforce koreops node-write + fs.put policy on `/api/kore/upload` before touching disk or forwarding."""
    pol = koreops.policy()
    koreops.validate_node_gate(pol, node_ip)
    fs = pol.get("fs") or {}
    if not fs.get("enabled", True):
        raise koreops.KoreOpsError("refused: 文件写操作在 allowlist 里被关掉了（kore.fs.enabled=false）")
    if not (fs.get("ops") or {}).get("put", False):
        raise koreops.KoreOpsError("refused: 文件写操作 'put' 在 allowlist 里被关掉了")


def _orphan_session_tunnels(session_key: str, full_name: str = "") -> None:
    fn = getattr(PORT_TUNNELS, "orphan_session_tunnels", None)
    if not callable(fn):
        return
    try:
        if session_key:
            fn(session_key)
        if full_name and full_name != session_key:
            fn(full_name)
    except Exception:  # noqa: BLE001
        pass


def _list_tunnels_serialized() -> list[dict]:
    items = PORT_TUNNELS.list_tunnels()
    out: list[dict] = []
    for it in items:
        if isinstance(it, dict):
            out.append(it)
        elif hasattr(it, "to_dict"):
            out.append(it.to_dict())
        else:
            out.append({k: getattr(it, k) for k in dir(it) if not k.startswith("_") and not callable(getattr(it, k))})
    return out


def _list_ports_for_node(node_ip: str = "") -> dict:
    """REX-28 Discover listening dev-server ports on self or any remote node."""
    br = state_mod.bridge()
    self_ip = br._local_node_ip()
    target = (node_ip or "").strip() or self_ip
    koreops.validate_node_gate(koreops.policy(), target)
    if target == self_ip:
        return {"ok": True, "node_ip": self_ip, "ports": _list_local_listening_ports()}
    hub = _get_reverse_hub()
    if hub is not None and hub.has_node(target):
        try:
            res = hub.rpc(target, "ports", {}, timeout=10.0)
            if isinstance(res, dict) and res.get("ok"):
                return {"ok": True, "node_ip": target, "ports": list(res.get("ports") or [])}
        except Exception as exc:  # noqa: BLE001
            return {"ok": False, "node_ip": target, "ports": [], "error": str(exc)}
    try:
        res = br.node_runtime_call(target, "ports_list", {})
        if isinstance(res, dict) and res.get("ok"):
            return {"ok": True, "node_ip": target, "ports": list(res.get("ports") or [])}
    except Exception:  # noqa: BLE001
        pass
    try:
        # Fallback: query /runtime via koreops read agent or direct sh
        out = br.sh(target, "python3 -c 'import json; from kore.workbench.server import _list_local_listening_ports; print(json.dumps(_list_local_listening_ports()))'")
        if isinstance(out, dict) and out.get("ok") and out.get("stdout"):
            ports = json.loads(out["stdout"])
            if isinstance(ports, list):
                return {"ok": True, "node_ip": target, "ports": ports}
    except Exception:  # noqa: BLE001
        pass
    return {"ok": True, "node_ip": target, "ports": []}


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


def _resolve_start_profile_defaults(params: dict) -> dict:
    """Hydrate start launch defaults from `agent_profiles` when `profile_id` is supplied.

    Explicit non-empty fields in *params* always take precedence over profile defaults.
    Profile `env` entries are merged underneath caller-provided `env`.
    """
    out = dict(params) if isinstance(params, dict) else {}
    pid = str(out.get("profile_id") or "").strip()
    if not pid:
        return out
    try:
        profiles = _config_load().get("agent_profiles") or []
    except Exception:  # noqa: BLE001
        profiles = []
    if not isinstance(profiles, list):
        return out
    matched: dict | None = None
    pid_low = pid.lower()
    for item in profiles:
        if not isinstance(item, dict):
            continue
        item_id = str(item.get("id") or "").strip()
        if item_id == pid:
            matched = item
            break
        if matched is None and item_id.lower() == pid_low:
            matched = item
    if matched is None:
        return out

    if not str(out.get("provider") or "").strip():
        drv = str(matched.get("driver") or "").strip()
        if drv:
            out["provider"] = drv
    if not str(out.get("binary") or "").strip():
        b = str(matched.get("binary") or "").strip()
        if b:
            out["binary"] = b
    if not out.get("extra_args"):
        p_args = matched.get("args")
        if isinstance(p_args, list) and p_args:
            out["extra_args"] = list(p_args)
    p_env = matched.get("env")
    if isinstance(p_env, dict) and p_env:
        caller_env = out.get("env") if isinstance(out.get("env"), dict) else {}
        out["env"] = {**p_env, **caller_env}
    if not str(out.get("runtime") or "").strip():
        rt = str(matched.get("default_runtime") or "").strip()
        if rt:
            out["runtime"] = rt
    if not str(out.get("view") or "").strip():
        vw = str(matched.get("default_view") or "").strip()
        if vw:
            out["view"] = vw
    return out


def _invalidate_koreops_roster_cache() -> None:
    """Invalidate BOTH `scan='cluster'` and `scan='registry'` roster caches in `koreops`."""
    inv = getattr(koreops, "invalidate_roster_cache", None)
    if callable(inv):
        try:
            inv()
        except Exception:  # noqa: BLE001
            pass
    cache = getattr(koreops, "_roster_cache", None)
    lock = getattr(koreops, "_roster_lock", None)
    if isinstance(cache, dict):
        if lock is not None:
            try:
                with lock:
                    cache.clear()
                return
            except Exception:  # noqa: BLE001
                pass
        try:
            cache.clear()
        except Exception:  # noqa: BLE001
            pass


def _trigger_roster_broadcast(*, delay_s: float = 0.0, force: bool = True, invalidate: bool = True) -> None:
    """Schedule a non-blocking cluster roster refresh and force-broadcast via BROKER."""
    if invalidate:
        _invalidate_koreops_roster_cache()

    def _run() -> None:
        if delay_s > 0:
            time.sleep(delay_s)
        try:
            if invalidate:
                _invalidate_koreops_roster_cache()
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


def _schedule_post_job_roster_refresh(job_res: Any, *, verb: str = "") -> None:
    """Invalidate roster caches and broadcast fresh roster AFTER a lifecycle job completes.

    For already-settled jobs (e.g. `wait_ready=True`), invalidates synchronously before
    the HTTP response is sent and triggers an immediate broadcast.
    For async jobs still `queued`/`running`, watches `koreops.job(id)` until completion,
    then invalidates both `cluster` and `registry` caches and fires `_trigger_roster_broadcast`.
    """
    _invalidate_koreops_roster_cache()
    if isinstance(job_res, dict):
        state = str(job_res.get("state") or "").strip().lower()
        jid = str(job_res.get("id") or "").strip()
        if state in ("queued", "running") and jid:
            def _watch() -> None:
                deadline = time.monotonic() + 90.0
                settled: dict | None = None
                while time.monotonic() < deadline:
                    try:
                        cur = koreops.job(jid)
                    except Exception:  # noqa: BLE001
                        cur = None
                    if cur is None:
                        break
                    cur_state = str(cur.get("state") or "").strip().lower()
                    if cur_state not in ("queued", "running"):
                        settled = cur
                        break
                    time.sleep(0.1)
                _invalidate_koreops_roster_cache()
                if verb == "start" and isinstance(settled, dict) and settled.get("ok") is not False and settled.get("state") == "done":
                    try:
                        _upsert_session_into_roster_cache({**job_res, **settled})
                    except Exception:  # noqa: BLE001
                        pass
                _trigger_roster_broadcast(delay_s=0.0, force=True, invalidate=True)

            threading.Thread(
                target=_watch,
                name=f"wb-job-roster-{verb or 'op'}",
                daemon=True,
            ).start()
            return
    _trigger_roster_broadcast(delay_s=0.0, force=True, invalidate=True)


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
            pane=str(payload.get("pane") or ""),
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
            pane=str(payload.get("pane") or ""),
            provider=str(payload.get("provider") or ""),
            binary=str(payload.get("binary") or ""),
            extra_args=payload.get("extra_args") if isinstance(payload.get("extra_args"), list) else None,
            env=payload.get("env") if isinstance(payload.get("env"), dict) else None,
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
                pane=str(payload.get("pane") or ""),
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
                pane=str(payload.get("pane") or ""),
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
                attachments=payload.get("attachments"),
                pane=str(payload.get("pane") or ""),
                who=who,
            )
        if payload.get("interrupt"):
            try:
                _call_supported(
                    koreops.chat_cancel,
                    node_ip,
                    name,
                    pane=str(payload.get("pane") or ""),
                    who=who,
                )
                time.sleep(0.35)
            except Exception:  # noqa: BLE001
                pass
        return _call_supported(
            koreops.chat_send,
            node_ip,
            name,
            str(payload.get("text") or ""),
            attachments=payload.get("attachments"),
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


_REMOTE_NO_PTY_OWN_BLOCK_MU = threading.Lock()
_REMOTE_NO_PTY_OWN_BLOCK: dict[str, float] = {}
_REMOTE_NO_PTY_OWN_BLOCK_TTL_S = 300.0


def _is_session_native_pty(
    node_ip: str,
    full_nm: str,
    *,
    window: int | None = None,
    pane: int | None = None,
) -> bool | None:
    """Return True if `(node_ip, full_nm)` is known `native-pty`, False if known `tmux`, None if unknown."""
    if window is not None or pane is not None:
        return False
    try:
        br = state_mod.bridge()
        if node_ip == br._local_node_ip():
            return bool(br._load_node_runtime().pty_has(full_nm))
    except Exception:  # noqa: BLE001
        pass
    try:
        roster = BROKER.latest_roster()
        if isinstance(roster, dict):
            for s in roster.get("sessions") or ():
                if not isinstance(s, dict):
                    continue
                if str(s.get("node_ip") or "") == node_ip and str(s.get("name") or "") == full_nm:
                    rt = str(s.get("runtime") or "").strip().lower()
                    if rt == "native-pty":
                        return True
                    if rt:
                        return False
    except Exception:  # noqa: BLE001
        pass
    return None


def _is_known_tmux_session(node_ip: str, full_nm: str) -> bool:
    """Fast check against the latest cached roster so `own_block` skips wasted `/runtime` RPCs on tmux."""
    return _is_session_native_pty(node_ip, full_nm) is False


_PTY_BIND_FWD_LOCK = threading.Lock()
_PTY_BIND_FWD_PENDING: dict[str, dict] = {}
_PTY_BIND_FWD_TIMER: threading.Timer | None = None
_PTY_BIND_FWD_LAST: dict[str, str] = {}
_PTY_BIND_FWD_LOCAL: dict[str, bool] = {}


def _pty_bind_fwd_flush() -> None:
    global _PTY_BIND_FWD_TIMER
    with _PTY_BIND_FWD_LOCK:
        pending = dict(_PTY_BIND_FWD_PENDING)
        _PTY_BIND_FWD_PENDING.clear()
        _PTY_BIND_FWD_TIMER = None
    if not pending:
        return
    try:
        local_ip = ""
        try:
            local_ip = str(state_mod.bridge()._local_node_ip() or "")
        except Exception:  # noqa: BLE001
            local_ip = ""
        local_client = None
        local_client_inited = False

        def _ok_result(res: object) -> bool:
            if res is False:
                return False
            if isinstance(res, dict) and res.get("ok") is False:
                return False
            return True

        for skey, rec_raw in pending.items():
            if not isinstance(rec_raw, dict):
                continue
            rec = dict(rec_raw)
            name = str(rec.get("name") or rec.get("session") or "").strip()
            if not name:
                name = skey.split("/", 1)[-1]
            node_ip = str(rec.pop("node_ip", "") or "")
            fingerprint = json.dumps(rec_raw, sort_keys=True, default=str)
            with _PTY_BIND_FWD_LOCK:
                is_local = _PTY_BIND_FWD_LOCAL.pop(skey, None)
            if is_local is None:
                is_local = (not node_ip) or (not local_ip) or (node_ip == local_ip)
            ok = False
            try:
                if not is_local and node_ip:
                    payload = {
                        **rec,
                        "session": rec.get("session", name),
                        "name": name,
                    }
                    res = state_mod.bridge().node_runtime_call(
                        node_ip, "pty_update_binding", payload, timeout=5.0
                    )
                    ok = _ok_result(res)
                else:
                    if not local_client_inited:
                        local_client_inited = True
                        try:
                            from kore.backends.native_pty import NativePtyClient  # noqa: PLC0415
                            local_client = NativePtyClient(
                                runtime_dir=_canonical_pty_runtime_dir(), auto_start=False
                            )
                        except Exception:  # noqa: BLE001
                            local_client = None
                    if local_client is None:
                        ok = False
                    else:
                        upd_fn = getattr(local_client, "update_binding", None)
                        rpc_fn = getattr(local_client, "_rpc", None)
                        res = None
                        if callable(upd_fn):
                            kw = {k: v for k, v in rec.items() if k not in ("session", "name")}
                            try:
                                res = upd_fn(name, **kw)
                            except TypeError:
                                res = upd_fn(name, kw)
                            ok = _ok_result(res)
                        elif callable(rpc_fn):
                            res = rpc_fn({"op": "update_binding", **rec}, timeout=2.0)
                            ok = _ok_result(res)
                        else:
                            ok = False
            except Exception:  # noqa: BLE001
                ok = False
            if ok:
                with _PTY_BIND_FWD_LOCK:
                    _PTY_BIND_FWD_LAST[skey] = fingerprint
    except Exception:  # noqa: BLE001
        pass


def _forward_pty_bindings_to_daemon(sessions: list) -> None:
    """Best-effort, debounced SessionBinder -> PtyDaemon update_binding forwarder."""
    global _PTY_BIND_FWD_TIMER
    try:
        local_ip = str(state_mod.bridge()._local_node_ip() or "")
        updates: dict[str, dict] = {}
        for s in sessions:
            if not isinstance(s, dict):
                continue
            if str(s.get("runtime") or "").strip().lower() != "native-pty":
                continue
            nip = str(s.get("node_ip") or "").strip()
            if str(s.get("status") or "").strip().lower() == "dormant" or bool(s.get("dormant")):
                continue
            name = str(s.get("name") or "").strip()
            if not name:
                continue
            skey = f"{nip}/{name}"
            prov = str(s.get("detected_provider") or s.get("provider") or "").strip().lower()
            bsid = str(s.get("bound_session_id") or s.get("provider_session_id") or "")
            fp = str(s.get("first_prompt") or "")
            gt = str(s.get("generated_title") or "")
            if not (bsid or (prov and prov != "shell") or fp or gt):
                continue
            rec: dict = {"session": name, "name": name}
            for k in (
                "detected_provider", "provider", "bound_session_id",
                "provider_session_id", "bound_transcript_path", "binding_confidence",
                "first_prompt", "generated_title", "title_source", "fg_process",
                "cwd", "live_cwd", "title",
            ):
                val = s.get(k)
                if val not in (None, ""):
                    rec[k] = val
            if bsid and not rec.get("bound_session_id"):
                rec["bound_session_id"] = bsid
            if "provider" in rec and "detected_provider" not in rec:
                rec["detected_provider"] = rec["provider"]
            if nip:
                rec["node_ip"] = nip
            fingerprint = json.dumps(rec, sort_keys=True, default=str)
            is_local = (not nip) or (not local_ip) or (nip == local_ip)
            with _PTY_BIND_FWD_LOCK:
                if _PTY_BIND_FWD_LAST.get(skey) == fingerprint:
                    continue
                updates[skey] = rec
                _PTY_BIND_FWD_LOCAL[skey] = bool(is_local)
        if not updates:
            return
        with _PTY_BIND_FWD_LOCK:
            for skey, rec in updates.items():
                _PTY_BIND_FWD_PENDING[skey] = rec
            if _PTY_BIND_FWD_TIMER is None:
                t = threading.Timer(0.8, _pty_bind_fwd_flush)
                t.daemon = True
                _PTY_BIND_FWD_TIMER = t
                t.start()
    except Exception:  # noqa: BLE001
        pass


def _build_roster_snapshot(scan: str = "cluster", force: bool = False) -> dict:
    r = koreops.roster(scan, force=force)
    if isinstance(r, dict):
        r.setdefault("prefix", getattr(state_mod.bridge(), "TMUX_PREFIX", "kore-"))
        r.setdefault("version", KORE_VERSION)
        lbls = _labels_load()
        titles = _session_titles_load()
        if titles and isinstance(r.get("sessions"), list):
            enriched_sessions = []
            for s in r["sessions"]:
                if isinstance(s, dict) and s.get("node_ip") and s.get("name"):
                    skey = f"{s['node_ip']}/{s['name']}"
                    trec = titles.get(skey)
                    if isinstance(trec, dict) and trec.get("title"):
                        s = {
                            **s,
                            "generated_title": str(trec["title"]),
                            "title_source": str(trec.get("source") or "user"),
                        }
                enriched_sessions.append(s)
            r = {**r, "sessions": enriched_sessions, "labels": lbls}
        else:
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
        if isinstance(r.get("sessions"), list):
            _forward_pty_bindings_to_daemon(r["sessions"])
    return r if isinstance(r, dict) else {"ok": False, "error": "roster unavailable"}

_SEARCH_SKIP_DIRS = frozenset({
    ".git", "node_modules", ".venv", "venv", "__pycache__", ".pytest_cache",
    ".mypy_cache", ".ruff_cache", "dist", "build", ".next", ".turbo", ".cache",
    ".kore-uploads", "target", ".hg", ".svn",
    ".ssh", ".kore", ".cc-bridge-dsh", ".gnupg", ".aws",
})
_SEARCH_SECRET_DIR_NAMES = frozenset({".ssh", ".kore", ".cc-bridge-dsh", ".gnupg", ".aws"})
_SEARCH_SECRET_FILE_RE = re.compile(
    r"^(id_(rsa|dsa|ecdsa|ed25519).*|.*\.pem|.*\.key|\.?[A-Za-z0-9_-]*\.token"
    r"|\.netrc|\.git-credentials|\.pgpass)$"
)


def _search_deny_prefixes() -> tuple[list[str], set[str]]:
    dirs: list[str] = []
    for raw in (os.environ.get("KORE_FS_DENY") or "").split(os.pathsep):
        p = raw.strip()
        if p.startswith("/"):
            dirs.append(os.path.normpath(p))
            try:
                dirs.append(os.path.realpath(p))
            except OSError:
                pass
    files: set[str] = set()
    for p in (os.environ.get("WB_TOKEN_FILE") or "", os.path.join(HERE, ".token")):
        if p and p.startswith("/"):
            files.add(os.path.normpath(p))
            try:
                files.add(os.path.realpath(p))
            except OSError:
                pass
    return dirs, files


def _search_path_denied(abs_path: str, deny_dirs: list[str], deny_files: set[str]) -> bool:
    norm_p = os.path.normpath(abs_path)
    cands = [norm_p]
    try:
        rp = os.path.realpath(norm_p)
        if rp != norm_p:
            cands.append(rp)
    except OSError:
        pass
    for c in cands:
        if any(part in _SEARCH_SECRET_DIR_NAMES for part in c.split("/")):
            return True
        if c in deny_files or _SEARCH_SECRET_FILE_RE.match(os.path.basename(c)):
            return True
        for d in deny_dirs:
            if c == d or c.startswith(d.rstrip("/") + "/"):
                return True
    return False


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
    deny_dirs, deny_files = _search_deny_prefixes()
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
        real_root = os.path.realpath(clean_root)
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
                        if ename in _SEARCH_SECRET_DIR_NAMES:
                            continue
                        if ename.startswith(".") and not q.startswith("."):
                            continue
                        if _search_path_denied(entry.path, deny_dirs, deny_files):
                            continue
                        try:
                            is_link = entry.is_symlink()
                            is_dir = entry.is_dir(follow_symlinks=False)
                        except OSError:
                            continue
                        if is_link:
                            try:
                                target_rp = os.path.realpath(entry.path)
                                if os.path.commonpath([real_root, target_rp]) != real_root:
                                    continue
                            except (OSError, ValueError):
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
            if not ename or ename in _SEARCH_SECRET_DIR_NAMES or (ename.startswith(".") and not q.startswith(".")):
                continue
            if ekind == "dir" and ename in _SEARCH_SKIP_DIRS:
                continue
            full_p = clean_root.rstrip("/") + "/" + ename
            if _search_path_denied(full_p, deny_dirs, deny_files):
                continue
            sc = _score(ename, ename)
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
                    if not ename or ename in _SEARCH_SECRET_DIR_NAMES or (ekind == "dir" and ename in _SEARCH_SKIP_DIRS):
                        continue
                    cand_p = sub_abs + "/" + ename
                    if _search_path_denied(cand_p, deny_dirs, deny_files):
                        continue
                    rel = f"{sd}/{ename}"
                    sc = _score(rel, ename)
                    if sc is not None:
                        matches.append((
                            sc,
                            rel,
                            {"path": cand_p, "rel": rel, "name": ename, "kind": ekind},
                        ))

    # Prefer files over directories on equal score, then shorter paths
    matches.sort(key=lambda item: (item[0], 1 if item[2]["kind"] == "dir" else 0, len(item[1]), item[1]))
    return {"ok": True, "node_ip": node_ip, "root": clean_root, "items": [m[2] for m in matches[:lim]]}


def _refresh_reverse_node_registration(info: dict, *, check_policy: bool = True) -> bool:
    """Refresh one live reverse-WS node's `agents.json` record (`last_seen` + `sessions`).

    Returns True iff node membership/sessions changed.
    """
    nip = str(info.get("node_ip") or "").strip()
    if not _IP_RE.match(nip):
        return False
    if check_policy:
        node_refuse = _enforce_device_policy("agent", node_ip=nip)
        if node_refuse:
            hub_r = _get_reverse_hub()
            if hub_r is not None:
                conn_r = hub_r.get(nip)
                if conn_r is not None:
                    try:
                        conn_r.close()
                    except Exception:  # noqa: BLE001
                        pass
            return False
    _rec_reg, changed_reg = _agents_register_with_diff(
        nip,
        f"reverse://{nip}",
        info.get("sessions") if isinstance(info.get("sessions"), list) else [],
        {
            "reachable": True,
            "reach_error": "",
            "reverse": True,
            "hostname": str(info.get("hostname") or "")[:64],
            "server_id": str(info.get("server_id") or "")[:64],
            "pid": info.get("pid"),
            "started_at": info.get("started_at"),
        },
    )
    if changed_reg:
        if hasattr(koreops, "invalidate_alive_cache"):
            koreops.invalidate_alive_cache()
        _trigger_roster_broadcast(delay_s=0.0, force=True)
    return changed_reg


def _refresh_all_reverse_nodes() -> int:
    """Refresh `agents.json` (`last_seen` + `sessions`) for every live reverse-WS connection."""
    hub = _get_reverse_hub()
    if hub is None:
        return 0
    count = 0
    for rec in hub.list_nodes():
        if isinstance(rec, dict) and rec.get("node_ip"):
            try:
                _refresh_reverse_node_registration(rec, check_policy=True)
                count += 1
            except Exception:  # noqa: BLE001
                continue
    return count


def _background_supervisor_loop() -> None:
    """Background daemon that dispatches pending queued messages when sessions become idle,
    keeps live reverse-WS nodes fresh in agents.json, broadcasts live cluster roster
    projections over WS, and evaluates offline notifications."""
    last_roster_push = 0.0
    last_notify_poll = 0.0
    last_reverse_refresh = 0.0
    cursors: dict[str, tuple[int, int, int]] = {}  # session_key -> (offset, inode, after_seq)
    while True:
        time.sleep(1.5)
        # 0) Keep live reverse-WS client nodes fresh in agents.json every ~10s (< KORE_AGENT_TTL 45s)
        now_rev = time.monotonic()
        if now_rev - last_reverse_refresh >= 10.0:
            last_reverse_refresh = now_rev
            try:
                _refresh_all_reverse_nodes()
            except Exception:  # noqa: BLE001
                pass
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
_SHARE_MSGS_MU = threading.Lock()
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
_sysinfo_cache: dict = {"at": 0.0, "gpu": False, "data": None}
_sysinfo_lock = threading.Lock()


def _sysinfo(force: bool = False, gpu: bool | None = None) -> dict:
    now = time.time()
    want_gpu = (_config_load().get("sysinfo_gpu") == "1") if gpu is None else bool(gpu)
    with _sysinfo_lock:
        c = _sysinfo_cache
        if (
            not force
            and c["data"] is not None
            and now - c["at"] < SYSINFO_TTL
            and (not want_gpu or c.get("gpu"))
        ):
            return c["data"]
    eng = state_mod.bridge()
    ips = list(eng.alive_ips())
    nodes: dict = {}
    if ips:
        with concurrent.futures.ThreadPoolExecutor(max_workers=min(8, len(ips))) as ex:
            futs = {ip: ex.submit(eng.node_system_metrics, ip, want_gpu) for ip in ips}
            for ip, fut in futs.items():
                try:
                    nodes[ip] = fut.result(timeout=16)
                except Exception:  # noqa: BLE001 - one slow node yields {}, never a 500
                    nodes[ip] = {}
    data = {"ok": True, "at": now, "server_version": KORE_VERSION, "nodes": nodes}
    with _sysinfo_lock:
        _sysinfo_cache.update(at=now, gpu=want_gpu, data=data)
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
        try:
            self.end_headers()
            self.wfile.write(out)
        except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
            self.close_connection = True
            return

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
            try:
                self.send_response(304)
                self.send_header("ETag", etag)
                self.send_header("Cache-Control", cache)
                self.end_headers()
            except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
                self.close_connection = True
            return
        self._send(200, body, ctype, cache=cache, etag=etag, gz=gz, headers=hdrs or None)

    def _json(self, code: int, obj) -> None:
        self._send(code, json.dumps(obj, ensure_ascii=False).encode(),
                   "application/json; charset=utf-8")

    def _read_body(self, max_bytes: int | None = None) -> bytes:
        """Read the body, capped at cap+1 so do_POST can detect overflow.

        An over-cap body cannot be fully read without either draining
        attacker-controlled volume (a DoS surface) or leaving leftover bytes in
        the socket, which would desync the next request on a keep-alive
        connection. So when Content-Length declares an over-cap body, mark the
        connection to close: the leftover bytes die with the connection instead
        of being parsed as the next request."""
        cap = MAX_BODY if max_bytes is None else max(1, int(max_bytes))
        try:
            n = int(self.headers.get("Content-Length") or 0)
        except ValueError:
            n = 0
        if n <= 0:
            return b""
        if n > cap:
            self.close_connection = True
        return self.rfile.read(min(n, cap + 1))

    # ------------------------------------------------------------------ GET

    def _get_api(self, path: str, q: dict[str, list[str]]) -> bool:
        one = lambda k, d="": (q.get(k) or [d])[0]  # noqa: E731
        if path == "/api/state":
            # Lean kore-only snapshot: the effective write policy + the live kore roster +
            # how many pane feeds are open. Serialized so concurrent browser polls collapse
            # into one roster refresh instead of each paying its own node round trips.
            with _state_lock:
                roster = _build_roster_snapshot(
                    scan=one("scan", "registry"),
                    force=one("force") == "1" or one("fresh") == "1",
                )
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
        elif path == "/api/help":
            self._json(200, help_schema_mod.build_api_help_schema(
                version=KORE_VERSION,
                protocol_version=PROTOCOL_VERSION,
                endpoint_filter=one("endpoint", ""),
            ))
        elif path == "/api/kore/ports":
            try:
                self._json(200, _list_ports_for_node(one("node_ip") or one("node")))
            except koreops.KoreOpsError as exc:
                self._json(403, {"ok": False, "refused": str(exc)})
        elif path == "/api/kore/layout":
            prof = one("profile", "default") or "default"
            lay = EVENT_STORE.get_layout(prof)
            self._json(200, {"ok": True, **lay})
        elif path == "/api/kore/whoami":
            self._whoami_endpoint(one)
        elif path == "/api/kore/hosts":
            self._hosts_get_endpoint()
        elif path == "/api/kore/clients":
            self._clients_endpoint(one)
        elif path == "/api/kore/entities":
            self._entities_endpoint(one)
        elif path == "/api/kore/actions":
            self._actions_endpoint(one)
        elif path == "/api/kore/fs/tar":
            self._fs_tar_get_endpoint(one)
        elif path == "/api/kore/tunnels":
            self._json(200, {"ok": True, "tunnels": _list_tunnels_serialized()})
        elif path == "/api/kore/undo-close":
            self._json(200, {"ok": True, "entries": UNDO_MANAGER.list_entries()})
        elif path == "/api/kore/activity":
            inc_idle = one("include_idle", "1") not in ("0", "false", "no")
            self._json(200, {
                "ok": True,
                "records": ACTIVITY.list_records(
                    session_key=one("session_key", ""),
                    include_idle=inc_idle,
                ),
            })
        elif path == "/api/kore/audio":
            self._json(200, AUDIO.status())
        elif path == "/api/kore/pty/format":
            try:
                res_fmt = koreops.pty_format_slice(
                    one("node_ip") or state_mod.bridge()._local_node_ip(),
                    one("name"),
                    mode=one("mode") or one("fmt") or "viewport",
                    lines=_qint(one("lines"), 120, 1, 50000),
                    ansi=one("ansi", "0") in ("1", "true", "yes"),
                    max_bytes=_qint(one("max_bytes"), 262144, 4096, 8 * 1024 * 1024),
                    inline_limit=_qint(one("inline_limit"), 524288, 4096, 8 * 1024 * 1024),
                )
                self._json(200, res_fmt)
            except koreops.KoreOpsError as exc:
                self._json(403, {"ok": False, "refused": str(exc)})
        elif path == "/api/kore/pty/blob":
            try:
                res_blob = koreops.pty_blob_read(
                    one("node_ip") or state_mod.bridge()._local_node_ip(),
                    one("blob_id") or one("id"),
                    offset=_qint(one("offset"), 0, 0, 1 << 50),
                    max_bytes=_qint(one("max_bytes") or one("length") or one("len"), 65536, 1, 1048576),
                )
                self._json(200, res_blob)
            except koreops.KoreOpsError as exc:
                self._json(403, {"ok": False, "refused": str(exc)})
        elif path == "/api/kore/policy":
            dpol_obj = _load_device_policy()
            dpol_dict = None
            if dpol_obj is not None:
                dpol_dict = {
                    "enforced": bool(getattr(dpol_obj, "enforced", False)),
                    "allow_remote_access": bool(getattr(dpol_obj, "allow_remote_access", True)),
                    "allow_anonymous": bool(getattr(dpol_obj, "allow_anonymous", False)),
                    "allow_resume_trust": bool(getattr(dpol_obj, "allow_resume_trust", True)),
                    "min_version": str(getattr(dpol_obj, "min_version", "") or ""),
                    "allowed_nodes": list(getattr(dpol_obj, "allowed_nodes", ()) or ()),
                    "error": str(getattr(dpol_obj, "error", "") or ""),
                }
            self._json(200, {"ok": True, "policy": koreops.policy(), "device_policy": dpol_dict})
        elif path == "/api/kore/roster":
            force_roster = one("force") == "1" or one("fresh") == "1"
            r = _build_roster_snapshot(scan=one("scan", "registry"), force=force_roster)
            if force_roster and r.get("ok") is not False:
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
            req_nip = one("node_ip")
            req_name = one("name")
            if verb == "read":
                kw = {
                    "lines": _qint(one("lines"), 120, 1, 5000),
                    # ROUND8: same read verb, ANSI left in (capture-pane -e) plus the
                    # geometry and cursor the emulator needs. Here so the exact payload the
                    # stream pushes can be fetched once, by hand, with curl — a frame shape
                    # you can only see by holding an SSE connection open is a frame shape
                    # nobody checks.
                    "ansi": one("ansi", "") in ("1", "true", "yes"),
                    "screen": one("screen", "") in ("1", "true", "yes"),
                    "window": one("window"),
                    "pane": one("pane"),
                }
            else:
                kw = {"max_age": 0.0} if one("fresh", "") in ("1", "true", "yes") else {}
            res = koreops.read_verb(verb, req_nip, req_name, who=self._who(), **kw)
            # Zero-lag live exit_code & alive enrichment from local NativePtyDaemon
            if (
                verb == "status"
                and isinstance(res, dict)
                and res.get("ok") is True
                and res.get("exit_code") is None
            ):
                try:
                    local_ip = str(state_mod.bridge()._local_node_ip() or "")
                    if req_nip == local_ip and req_name:
                        full_nm = koreops.full_name(req_name)
                        pinfo = _local_pty_session_info(full_nm)
                        if isinstance(pinfo, dict):
                            p_status = str(pinfo.get("status") or "").strip().lower()
                            p_rc = pinfo.get("exit_code")
                            if p_status == "dormant":
                                res = {
                                    **res,
                                    "runtime": "native-pty",
                                    "tmux": False,
                                    "alive": False,
                                    "dormant": True,
                                    "status": "dormant",
                                    "exit_code": p_rc,
                                    "state": "dormant",
                                    "provider": str(pinfo.get("detected_provider") or pinfo.get("provider") or res.get("provider") or ""),
                                    "bound_session_id": str(pinfo.get("bound_session_id") or res.get("bound_session_id") or ""),
                                    "bound_transcript_path": str(pinfo.get("bound_transcript_path") or res.get("bound_transcript_path") or ""),
                                    "cwd": str(pinfo.get("cwd") or pinfo.get("live_cwd") or res.get("cwd") or ""),
                                    "first_prompt": str(pinfo.get("first_prompt") or res.get("first_prompt") or ""),
                                    "generated_title": str(pinfo.get("generated_title") or res.get("generated_title") or ""),
                                    "entity_id": str(pinfo.get("entity_id") or res.get("entity_id") or ""),
                                    "block_id": str(pinfo.get("block_id") or res.get("block_id") or ""),
                                }
                            else:
                                p_alive = p_status == "running"
                                res = {
                                    **res,
                                    "runtime": "native-pty",
                                    "tmux": False,
                                    "alive": p_alive,
                                    "exit_code": p_rc,
                                    "state": "exited" if (not p_alive or p_rc is not None) else (res.get("state") or "running"),
                                    "entity_id": str(pinfo.get("entity_id") or res.get("entity_id") or ""),
                                    "block_id": str(pinfo.get("block_id") or res.get("block_id") or ""),
                                }
                except Exception:  # noqa: BLE001
                    pass
            self._json(200, res)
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
        elif path == "/api/kore/telemetry":
            from kore.telemetry import get_telemetry_store  # noqa: PLC0415
            self._json(
                200,
                get_telemetry_store().query(
                    limit=_qint(one("limit"), 100, 1, 500),
                    event_type=one("type", ""),
                    tab_id=one("tab_id", ""),
                    include_summary=one("summary", "1") not in ("0", "false", "no"),
                ),
            )
        elif path == "/api/kore/sysinfo":
            # Per-node load / cpu / mem / disk (+ gpu if `?gpu=1` or `sysinfo_gpu`) for the overview.
            # Short-TTL cached; ?force=1 recollects. Never 500s — an unreachable node is just {}.
            q_gpu = str(one("gpu", "") or "").strip().lower()
            gpu_arg = True if q_gpu in ("1", "true", "yes") else (False if q_gpu in ("0", "false", "no") else None)
            self._json(200, _sysinfo(force=one("force") == "1", gpu=gpu_arg))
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
            cmd = (f"kore client --server {shlex.quote(server)} --token {shlex.quote(KORE_AGENT_TOKEN)}"
                   if KORE_AGENT_TOKEN else "")
            self._json(200, {"ok": True, "server": server, "self_node": ip,
                             "install": f"curl -fsSL {INSTALL_URL} | sh",
                             "command": cmd, "enabled": bool(KORE_AGENT_TOKEN),
                             "agent_port": 8199, "ttl_s": int(ttl), "clients": clients})
        elif path == "/api/kore/jobs":
            self._json(200, {"ok": True, "jobs": koreops.jobs(_qint(one("limit"), 30, 1, 500))})
        elif path.startswith("/api/kore/jobs/"):
            jid = path[len("/api/kore/jobs/"):].strip()
            j = koreops.job(jid) if jid else None
            self._json(200 if j else 404, j or {"ok": False, "error": "no such job"})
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
            last_ping = time.time()
            while True:
                # 0.5s is not a cadence — nothing is fetched here. It is how often this
                # thread gets to ask whether the viewer is still there, which it cannot do
                # while blocked on a queue.
                if self._sse_peer_gone():
                    return
                try:
                    raw = lines.get(timeout=0.5)
                except queue.Empty:
                    if time.time() - last_ping >= STREAM_PING_S:
                        self.wfile.write(b": ping\n\n")
                        self.wfile.flush()
                        last_ping = time.time()
                    continue
                if not raw:
                    _log_tap_end(node_ip, name, f"tap 子进程 stdout 到头，没有 e 行（rc={child.poll()}）")
                    self._sse_frame("err", {"error": "tap 子进程没了（看板子的 stderr）"})
                    return
                if raw.startswith(b"e"):
                    _log_tap_end(node_ip, name, raw[1:].strip().decode("utf8", "replace"))
                if not self._tap_relay(raw):
                    return
                last_ping = time.time()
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
                    try:
                        child.wait(timeout=2.0)
                    except (OSError, subprocess.TimeoutExpired):
                        pass
                try:
                    if child.stdout is not None:
                        child.stdout.close()
                except (OSError, ValueError):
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
    def _ws_agent_serve(self) -> None:
        """GET /ws/agent — outbound reverse-connected client agent WS (REX-23).

        Fenced strictly by KORE_AGENT_TOKEN (separate trust domain from WB_TOKEN).
        """
        if not KORE_AGENT_TOKEN:
            self._json(503, {"ok": False, "error": "agent ws disabled: set KORE_AGENT_TOKEN"})
            return
        dpol_refuse = _enforce_device_policy("agent")
        if dpol_refuse:
            self._json(403, {"ok": False, "refused": dpol_refuse})
            return
        if _handle_agent_ws_upgrade is not None:
            def _on_reg(info: dict) -> None:
                _refresh_reverse_node_registration(info, check_policy=True)

            _call_supported(
                _handle_agent_ws_upgrade,
                self,
                expected_token=KORE_AGENT_TOKEN,
                hub=_get_reverse_hub(),
                on_register=_on_reg,
                on_heartbeat=_on_reg,
            )
            return
        hdr = self.headers.get("Authorization", "")
        if not (hdr.startswith("Bearer ") and _ct_eq(hdr[7:].strip(), KORE_AGENT_TOKEN)):
            self._json(401, {"ok": False, "error": "unauthorized: agent token required"})
            return
        key = self.headers.get("Sec-WebSocket-Key", "")
        if self.headers.get("Upgrade", "").lower() != "websocket" or not key:
            self._send(400, b'{"error":"expected a websocket upgrade"}', "application/json")
            return
        self.close_connection = True
        sock = self.connection
        try:
            sock.sendall(
                b"HTTP/1.1 101 Switching Protocols\r\n"
                b"Upgrade: websocket\r\nConnection: Upgrade\r\n"
                b"Sec-WebSocket-Accept: " + _ws_accept(key).encode() + b"\r\n\r\n"
            )
            self._ws_upgraded = True
        except OSError:
            return
        hub = _get_reverse_hub()
        if hub is not None and hasattr(hub, "handle_server_ws"):
            try:
                hub.handle_server_ws(sock, self.rfile, self.client_address)
                return
            except Exception:  # noqa: BLE001
                pass
        # Fallback handler when multihost.reverse_ws is not installed yet: accept agent_hello + ping/pong
        try:
            while True:
                fr = _ws_read_frame(self.rfile)
                if fr is None:
                    break
                _fin, opcode, payload = fr
                if opcode == 0x8:
                    break
                if opcode == 0x9:
                    sock.sendall(_ws_build(0xA, payload))
                    continue
                if opcode == 0x1:
                    try:
                        msg = json.loads(payload.decode("utf-8"))
                    except (UnicodeDecodeError, ValueError):
                        continue
                    if isinstance(msg, dict) and msg.get("t") == "agent_hello":
                        nip = str(msg.get("node_ip") or "")
                        if _IP_RE.match(nip):
                            _rec_reg, changed_reg = _agents_register_with_diff(
                                nip,
                                f"reverse://{nip}",
                                msg.get("sessions") if isinstance(msg.get("sessions"), list) else [],
                                {
                                    "reachable": True,
                                    "reach_error": "",
                                    "reverse": True,
                                    "hostname": str(msg.get("hostname") or "")[:64],
                                    "server_id": str(msg.get("server_id") or "")[:64],
                                    "pid": msg.get("pid"),
                                    "started_at": msg.get("started_at"),
                                },
                            )
                            sock.sendall(_ws_build(0x1, json.dumps({"t": "agent_welcome", "ok": True, "node_ip": nip}).encode("utf-8")))
                            if changed_reg:
                                _trigger_roster_broadcast(delay_s=0.0, force=True)
        except OSError:
            pass
        finally:
            try:
                sock.close()
            except OSError:
                pass

    def _ws_serve(self, query: str = "", *, channel: str = "mux") -> None:
        """GET /ws, /ws/control, /ws/data — priority-outbox WebSocket gateway (PROTOCOL_VERSION = 3).

        Uses a dedicated non-blocking 4-tier `WsOutbox` writer thread per connection so
        `P0` heartbeats (`pong`) and interactive ACKs are never starved by terminal stdout
        bursts, and slow terminal streams coalesce into `recovery_paint` instead of closing WS.
        Backward-compatible with v2 clients (plain JSON text frames when binary is not requested).
        """
        origin_hdr = self.headers.get("Origin", "")
        host_hdr = self.headers.get("Host", "")
        qs = parse_qs(query or "")
        client_ver = (qs.get("version") or [self.headers.get("X-Kore-Version", "")])[0].strip()
        dpol_refuse = _enforce_device_policy("ws", origin=origin_hdr, client_version=client_ver)
        if dpol_refuse:
            self._json(403, {"ok": False, "refused": dpol_refuse})
            return
        if not _ws_origin_allowed(origin_hdr, host_hdr):
            self._json(403, {"ok": False, "error": f"forbidden: WebSocket Origin rejected ({origin_hdr!r})"})
            return
        key = self.headers.get("Sec-WebSocket-Key", "")
        if self.headers.get("Upgrade", "").lower() != "websocket" or not key:
            self._send(400, b'{"error":"expected a websocket upgrade"}', "application/json")
            return
        self.close_connection = True
        sock = self.connection
        configure_ws_socket(sock, send_timeout_s=STREAM_WRITE_TIMEOUT_S, user_timeout_ms=20000)
        try:
            sock.sendall(b"HTTP/1.1 101 Switching Protocols\r\n"
                         b"Upgrade: websocket\r\nConnection: Upgrade\r\n"
                         b"Sec-WebSocket-Accept: " + _ws_accept(key).encode() + b"\r\n\r\n")
            self._ws_upgraded = True
        except OSError:
            return

        q_reconnect = (qs.get("reconnect_token") or [""])[0].strip()
        q_kind = (qs.get("kind") or ["browser"])[0].strip().lower() or "browser"
        q_label = (qs.get("label") or [""])[0].strip()
        q_proto_raw = (qs.get("proto") or [""])[0].strip()
        try:
            req_proto = int(q_proto_raw) if q_proto_raw else PROTOCOL_VERSION
        except ValueError:
            req_proto = PROTOCOL_VERSION
        negotiated_proto = 2 if req_proto == 2 else PROTOCOL_VERSION

        peer_ip = str(self.client_address[0]) if self.client_address else "unknown"
        ctx = None
        resumed_via_query = False
        if q_reconnect:
            ctx, _resumed_q = WS_SESSIONS.resume(q_reconnect)
            if ctx is not None:
                resumed_via_query = bool(_resumed_q)
                WS_SESSIONS.update_meta(ctx.client_id, ip=peer_ip)
                OWNERSHIP.on_reconnect(ctx.client_id)
        if ctx is None:
            ctx = WS_SESSIONS.create(
                protocol_version=negotiated_proto,
                kind=q_kind,
                label=q_label,
                ip=peer_ip,
            )
        conn_gen = ctx.conn_gen

        shutdown = threading.Event()
        ctrl_mu = threading.Lock()
        subs: dict = {}                     # sid -> sub record dict
        sub_num_map: dict[int, str] = {}    # sub_num -> sid
        subs_mu = threading.Lock()
        close_code_seen: list[int] = [0]
        close_reason_seen: list[str] = ["eof"]
        peer_addr = f"{self.client_address[0]}:{self.client_address[1]}" if self.client_address else "unknown"

        def _on_outbox_error(exc: BaseException) -> None:
            close_reason_seen[0] = f"write_err:{type(exc).__name__}"
            _force_close_ws_socket(sock)

        outbox = WsOutbox(
            sock,
            shutdown_ev=shutdown,
            client_id=ctx.client_id,
            on_error=_on_outbox_error,
        )

        _log_ws(
            "open",
            channel=channel,
            client=ctx.client_id,
            peer=peer_addr,
            proto=ctx.protocol_version,
            resumed=int(resumed_via_query),
        )

        def ws_send(opcode: int, payload: bytes, *, priority: int = PRIO_CRITICAL) -> bool:
            return outbox.enqueue_frame(opcode, payload, priority=priority)

        def ws_close(code: int, reason: str = "", *, force_socket_close: bool = False) -> None:
            if not close_code_seen[0]:
                close_code_seen[0] = int(code)
            if reason:
                close_reason_seen[0] = str(reason)
            outbox.close(code, reason, wait_s=0.5, force_socket_close=force_socket_close)

        def send_json(obj, *, priority: int | None = None) -> bool:
            return outbox.enqueue_json(obj, priority=priority)

        ctx.send_fn = lambda obj: send_json(obj, priority=PRIO_CRITICAL)

        def send_binary(
            ftype: int,
            sub_id: int,
            seq: int,
            payload: bytes = b"",
            *,
            sub_key: str = "",
            is_snapshot: bool = False,
            is_control_meta: bool = False,
        ) -> bool:
            framed = pack_frame(ftype, sub_id, seq, payload)
            if sub_key or ftype in (
                FTYPE_TERM_DATA,
                FTYPE_TERM_SNAPSHOT,
                FTYPE_TERM_RESUME_ACK,
                FTYPE_TERM_SEQ_GAP,
                FTYPE_TERM_APC_EVENT,
            ):
                eff_key = sub_key or f"sub:{sub_id}"
                meta = is_control_meta or ftype in (
                    FTYPE_TERM_RESUME_ACK,
                    FTYPE_TERM_SEQ_GAP,
                    FTYPE_TERM_APC_EVENT,
                )
                return outbox.enqueue_term(
                    eff_key,
                    framed,
                    opcode=0x2,
                    is_snapshot=bool(is_snapshot or ftype == FTYPE_TERM_SNAPSHOT),
                    is_control_meta=meta,
                )
            return outbox.enqueue_frame(0x2, framed, priority=PRIO_CRITICAL)

        # Immediately announce wire protocol version, 60s reconnect token, client_id, 64-bit apc_nonce
        send_json({
            "t": "hello",
            "protocol_version": ctx.protocol_version,
            "api_revision": API_REVISION,
            "channel": channel,
            "broker_seq": BROKER.current_seq,
            "version": KORE_VERSION,
            "reconnect_token": ctx.reconnect_token,
            "reconnect_ttl_s": int(ctx.ttl_s),
            "client_id": ctx.client_id,
            "apc_nonce": str(ctx.apc_nonce),
            "server_capabilities": ServerCapabilities().to_dict(),
        }, priority=PRIO_CRITICAL)

        control_sub_id: str | None = None

        def _make_drop_handler():
            def _on_drop(reason: str) -> None:
                if outbox.closed:
                    return
                if reason in ("byte_budget_exceeded", "queue_full"):
                    close_reason_seen[0] = f"broker_{reason}"
                    ws_close(SLOW_CONSUMER_CLOSE_CODE, SLOW_CONSUMER_CLOSE_REASON, force_socket_close=True)
                else:
                    close_reason_seen[0] = f"broker_{reason}"
                    outbox.abort(reason=str(reason))
                    _force_close_ws_socket(sock)
            return _on_drop

        def _on_control_frame(frame: dict) -> bool:
            if shutdown.is_set() or outbox.closed:
                return False
            if isinstance(frame, dict) and frame.get("t") == "client_action":
                target_cid = str(frame.get("target_client_id") or "").strip()
                if target_cid and target_cid != ctx.client_id:
                    return True
                return send_json(frame, priority=PRIO_CRITICAL)
            return send_json(frame)

        def start_control_sub(after_seq: int = 0) -> None:
            nonlocal control_sub_id
            with ctrl_mu:
                if control_sub_id is not None:
                    BROKER.unsubscribe(control_sub_id)
                    control_sub_id = None
                control_sub_id = BROKER.subscribe(
                    _on_control_frame,
                    replay_after_seq=after_seq,
                    on_drop=_make_drop_handler(),
                )
                ctx.control_subscribed = True
            send_json({
                "t": "capabilities",
                "seq": BROKER.current_seq,
                "manifest": _capabilities_manifest(),
            }, priority=PRIO_CRITICAL)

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

        def handle_session_bootstrap(msg: dict) -> None:
            """REX-13 1-RTT atomic subscribe-before-snapshot bootstrap."""
            nonlocal control_sub_id
            if shutdown.is_set():
                return
            req_id = str(msg.get("req_id") or "")
            after_seq = max(0, int(msg.get("after_seq") or 0))
            want_tickets = max(0, min(8, int(msg.get("want_tickets") or 0)))
            profile = str(msg.get("profile") or "default")

            with ctrl_mu:
                if control_sub_id is not None:
                    BROKER.unsubscribe(control_sub_id)
                    control_sub_id = None

            def _build_snapshot(snap_seq: int) -> dict:
                roster = BROKER.latest_roster()
                if not roster:
                    try:
                        roster = _build_roster_snapshot(scan="registry", force=False)
                    except Exception:  # noqa: BLE001
                        roster = {"ok": True, "nodes": [], "sessions": [], "labels": _labels_load()}
                tickets: dict[str, str] = {}
                if want_tickets > 0 and isinstance(roster, dict):
                    for s in (roster.get("sessions") or [])[:want_tickets]:
                        if isinstance(s, dict) and s.get("node_ip") and s.get("name"):
                            skey = f"{s['node_ip']}/{s['name']}"
                            tickets[skey] = WS_SESSIONS.issue_ticket(ctx.client_id, skey)
                return {
                    "t": "session.bootstrap_ok",
                    "req_id": req_id,
                    "seq": snap_seq,
                    "capabilities": _capabilities_manifest(),
                    "roster": roster,
                    "activities": ACTIVITY.list_records(include_idle=False),
                    "undoable": UNDO_MANAGER.list_entries(),
                    "layout": EVENT_STORE.get_layout(profile),
                    "tunnels": _list_tunnels_serialized(),
                    "data_tickets": tickets,
                }

            sub_id, _snap_seq, snap = BROKER.subscribe_with_snapshot(
                _on_control_frame,
                _build_snapshot,
                replay_after_seq=after_seq,
                on_drop=_make_drop_handler(),
                defer_start=True,
            )
            with ctrl_mu:
                if shutdown.is_set():
                    BROKER.unsubscribe(sub_id)
                    return
                control_sub_id = sub_id
                ctx.control_subscribed = True
            if isinstance(snap, dict):
                send_json(snap, priority=PRIO_CRITICAL)
            BROKER.start_subscriber(sub_id)

        def stop_control_sub() -> None:
            nonlocal control_sub_id
            with ctrl_mu:
                if control_sub_id is not None:
                    BROKER.unsubscribe(control_sub_id)
                    control_sub_id = None
                ctx.control_subscribed = False

        def _can_use_inproc_pty(node_ip: str, name: str, win: int | None, pane_i: int | None) -> bool:
            if win is not None or pane_i is not None:
                return False
            try:
                br = state_mod.bridge()
                if node_ip != br._local_node_ip():
                    return False
                sess = koreops.full_name(name)
                return bool(br._load_node_runtime().pty_has(sess))
            except Exception:  # noqa: BLE001
                return False

        def _try_direct_pty_input(
            nip_i: str,
            nm_i: str,
            raw_bytes_i: bytes,
            *,
            submit_i: bool,
            win_i,
            pane_i,
            who_i: str,
            cid_i: str,
            cseq_i: int | None,
        ) -> dict | None:
            """Direct 1-hop in-process input for local `native-pty` sessions.

            Bypasses hex-encoding + `WRITE` child process while preserving allowlist,
            protected_sessions, 64-entry `client_seq` dedup, rate limit, and async audit.
            Returns `None` to fall back to `koreops.input_raw_bytes` for non-local/tmux targets.
            """
            if not _can_use_inproc_pty(nip_i, nm_i, win_i, pane_i):
                return None
            pol = koreops.policy()
            raw_b = bytes(raw_bytes_i or b"")
            try:
                cp_count = len(raw_b.decode("utf-8"))
            except UnicodeDecodeError:
                cp_count = len(raw_b)
            if submit_i and (not raw_b or raw_b[-1:] not in (b"\r", b"\n")):
                cp_count += 1
            at_now = time.time()
            full_for_audit = koreops.full_name(nm_i) if koreops.NAME_RE.match(nm_i or "") else str(nm_i)[:64]
            base_audit = {
                "at": time.strftime("%Y-%m-%dT%H:%M:%S%z", time.localtime(at_now)),
                "at_epoch": at_now,
                "verb": "input",
                "who": who_i,
                "node_ip": nip_i,
                "name": full_for_audit,
                "codepoints": cp_count,
                "echo": False,
                "direct_pty": True,
                "sha256": hashlib.sha256(raw_b).hexdigest(),
            }
            if cseq_i is not None:
                base_audit["client_seq"] = int(cseq_i)

            def _refuse_direct(reason: str) -> None:
                rec_ref = {**base_audit, "action": "refused", "ok": False, "reason": reason}
                try:
                    koreops._audit_input(rec_ref)
                except Exception:  # noqa: BLE001
                    pass
                raise koreops.KoreOpsError(reason)

            try:
                koreops.validate_node_gate(pol, nip_i, require_routable=False)
            except koreops.KoreOpsError as exc:
                _refuse_direct(str(exc))
            if not (pol.get("verbs") or {}).get("input", False):
                _refuse_direct("refused: verb 'input' is disabled in the allowlist")
            if not koreops.NAME_RE.match(nm_i or ""):
                _refuse_direct(f"refused: session name {nm_i!r} must match {koreops.NAME_RE.pattern}")
            full_nm = koreops.full_name(nm_i)
            if full_nm in (pol.get("protected_sessions") or []):
                _refuse_direct(
                    f"refused: {full_nm!r} is in protected_sessions — somebody is working "
                    f"in it, so input from this workbench is never allowed (reads still are)"
                )
            max_cp = int(pol.get("max_input_codepoints", 4096))
            if cp_count > max_cp:
                _refuse_direct(f"refused: input batch has {cp_count} codepoints (max {max_cp})")
            try:
                koreops.validate_node_gate(pol, nip_i, require_routable=True)
            except koreops.KoreOpsError as exc:
                _refuse_direct(str(exc))

            skey_i = f"{nip_i}/{full_nm}"
            if koreops._dedup_try_reserve(cid_i, skey_i, cseq_i):
                return {
                    "ok": True,
                    "dedup": True,
                    "sent_bytes": 0,
                    "client_seq": int(cseq_i) if cseq_i is not None else None,
                    "node_ip": nip_i,
                    "name": full_nm,
                }
            committed_direct = False
            try:
                ok_r, recent_r = koreops._input_rate_ok(int(pol.get("max_input_per_minute", 2400)))
                if not ok_r:
                    _refuse_direct(
                        f"refused: input rate limit — {recent_r} keystroke batches in the last 60s"
                    )
                if not raw_b and not submit_i:
                    koreops._dedup_commit(cid_i, skey_i, cseq_i)
                    committed_direct = True
                    return {"ok": True, "dedup": False, "sent_bytes": 0, "node_ip": nip_i, "name": full_nm}
                try:
                    from kore.backends.native_pty import NativePtyClient  # noqa: PLC0415
                    ncli = NativePtyClient(runtime_dir=_canonical_pty_runtime_dir(), auto_start=False)
                    written = ncli.write_atomic(
                        full_nm,
                        raw_b,
                        submit=bool(submit_i),
                        bracketed_paste=False,
                    )
                except Exception:  # noqa: BLE001
                    return None

                koreops._dedup_commit(cid_i, skey_i, cseq_i)
                committed_direct = True
            finally:
                if not committed_direct:
                    koreops._dedup_release(cid_i, skey_i, cseq_i)

            audit_rec = {
                **base_audit,
                "name": full_nm,
                "bytes": int(written),
                "action": "accepted",
                "ok": True,
            }
            try:
                _WS_RPC_POOL.submit(koreops._audit_input, audit_rec)
            except Exception:  # noqa: BLE001
                pass
            return {
                "ok": True,
                "dedup": False,
                "sent_bytes": int(written),
                "direct": True,
                "client_seq": int(cseq_i) if cseq_i is not None else None,
                "node_ip": nip_i,
                "name": full_nm,
            }

        # Dual input queues: fast 1-hop local native-pty lane + standard remote/tmux lane.
        # One slow remote tmux pane can NEVER stall typing into a local native-pty pane.
        input_q: queue.Queue = queue.Queue(maxsize=256)
        fast_input_q: queue.Queue = queue.Queue(maxsize=512)

        def _dispatch_input_item(item: tuple, *, allow_direct: bool) -> None:
            sid_i, sub_num_i, nip_i, nm_i, cseq_i, raw_bytes_i, submit_i, win_i, pane_i = item
            try:
                res = None
                if allow_direct:
                    res = _try_direct_pty_input(
                        nip_i,
                        nm_i,
                        raw_bytes_i,
                        submit_i=bool(submit_i),
                        win_i=win_i,
                        pane_i=pane_i,
                        who_i=self._who(),
                        cid_i=ctx.client_id,
                        cseq_i=cseq_i,
                    )
                if res is None:
                    res = koreops.input_raw_bytes(
                        nip_i,
                        nm_i,
                        raw_bytes_i,
                        submit=bool(submit_i),
                        echo=False,
                        window=win_i,
                        pane=pane_i,
                        who=self._who(),
                        client_id=ctx.client_id,
                        client_seq=cseq_i,
                    )
                send_json({
                    "t": "term_input_ack",
                    "id": sid_i,
                    "sub_num": sub_num_i,
                    "client_seq": cseq_i,
                    "ok": bool(res.get("ok")),
                    "error": str(res.get("error") or ""),
                    "dedup": bool(res.get("dedup", False)),
                }, priority=PRIO_CRITICAL)
            except koreops.KoreOpsError as exc:
                send_json({
                    "t": "term_input_ack",
                    "id": sid_i,
                    "sub_num": sub_num_i,
                    "client_seq": cseq_i,
                    "ok": False,
                    "error": str(exc),
                }, priority=PRIO_CRITICAL)
            except Exception as exc:  # noqa: BLE001
                send_json({
                    "t": "term_input_ack",
                    "id": sid_i,
                    "sub_num": sub_num_i,
                    "client_seq": cseq_i,
                    "ok": False,
                    "error": f"{type(exc).__name__}: {exc}",
                }, priority=PRIO_CRITICAL)

        def _input_worker_loop(q_in: queue.Queue, *, allow_direct: bool) -> None:
            while not shutdown.is_set():
                try:
                    item = q_in.get(timeout=0.5)
                except queue.Empty:
                    continue
                if item is None:
                    return
                _dispatch_input_item(item, allow_direct=allow_direct)

        threading.Thread(
            target=_input_worker_loop, args=(input_q,), kwargs={"allow_direct": False},
            daemon=True, name="wb-ws-input",
        ).start()
        threading.Thread(
            target=_input_worker_loop, args=(fast_input_q,), kwargs={"allow_direct": True},
            daemon=True, name="wb-ws-input-fast",
        ).start()

        def _enqueue_ws_input(item: tuple) -> None:
            sid_i, sub_num_i, nip_i, nm_i, cseq_i, _raw_b, _sub_i, win_i, pane_i = item
            is_fast = _can_use_inproc_pty(nip_i, nm_i, win_i, pane_i)
            target_q = fast_input_q if is_fast else input_q
            try:
                target_q.put_nowait(item)
            except queue.Full:
                send_json({
                    "t": "term_input_ack",
                    "id": sid_i,
                    "sub_num": sub_num_i,
                    "client_seq": cseq_i,
                    "ok": False,
                    "error": "input queue full",
                }, priority=PRIO_CRITICAL)

        def _release_sub_slot(rec: dict | None) -> None:
            global _streams_open, _inproc_streams_open
            if not isinstance(rec, dict):
                return
            with _stream_mu:
                if rec.get("released"):
                    return
                rec["released"] = True
                if rec.get("inproc"):
                    _inproc_streams_open = max(0, _inproc_streams_open - 1)
                else:
                    _streams_open = max(0, _streams_open - 1)

        def _terminate_sub_record(rec: dict | None) -> None:
            """Immediately stop a subscription and unblock any parked `tap_spawn` pipe read."""
            if not isinstance(rec, dict):
                return
            stop_ev = rec.get("stop")
            if stop_ev is not None:
                stop_ev.set()
            res_ev = rec.get("resume_ev")
            if res_ev is not None:
                res_ev.set()
            tap_obj = rec.get("inproc_tap")
            if tap_obj is not None:
                try:
                    tap_obj.close()
                except Exception:  # noqa: BLE001
                    pass
            ch = rec.get("child")
            if ch is not None:
                try:
                    ch.terminate()
                except OSError:
                    pass

        def start_sub(sid, node_ip, name, window=None, pane=None, *, sub_num: int = 0,
                      since_seq: int = 0, binary: bool = False, ticket: str = "") -> None:
            global _streams_open, _inproc_streams_open
            if (not isinstance(sid, str) or not sid or not _IP_RE.match(str(node_ip))
                    or not _WS_NAME_RE.match(str(name))):
                send_json({"t": "err", "id": sid, "error": "bad subscription"}, priority=PRIO_CRITICAL)
                return
            if ticket:
                t_ok, t_code, t_rec = WS_SESSIONS.redeem_ticket(str(ticket), ctx.client_id)
                want_skey = f"{node_ip}/{koreops.full_name(str(name))}"
                if not t_ok or not isinstance(t_rec, dict) or (
                    t_rec.get("session_key") and t_rec.get("session_key") != want_skey
                ):
                    send_json({
                        "t": "err",
                        "id": sid,
                        "code": int(t_code or 0x01),
                        "error": "invalid or expired data ticket",
                    }, priority=PRIO_CRITICAL)
                    return

            def _idx(v):
                try:
                    iv = int(v) if v is not None and str(v) != "" else None
                except (TypeError, ValueError):
                    return None
                return iv if (iv is not None and 0 <= iv < 1000) else None

            win = _idx(window)
            pane_i = _idx(pane) if win is not None else None
            sub_num_i = max(0, min(65535, int(sub_num or 0)))
            use_binary = bool(binary or (ctx.binary and sub_num_i > 0)) and sub_num_i > 0
            inproc = _can_use_inproc_pty(str(node_ip), str(name), win, pane_i)
            cap = MAX_INPROC_STREAMS if inproc else min(MAX_STREAMS, int(koreops.policy().get("tap_max_streams", 32) or 32))
            over = False
            old_rec = None
            stop = threading.Event()
            resume_ev = threading.Event()
            new_rec: dict | None = None
            with subs_mu:
                # Kill zombie/stale sub on re-subscribe instead of silently dropping with dup=True!
                old_rec = subs.pop(sid, None)
                if old_rec is not None:
                    old_rec["replaced"] = True
                    old_num = int(old_rec.get("sub_num") or 0)
                    if old_num > 0 and sub_num_map.get(old_num) == sid:
                        sub_num_map.pop(old_num, None)
                    _release_sub_slot(old_rec)
                with _stream_mu:
                    if inproc:
                        if _inproc_streams_open >= cap:
                            over = True
                        else:
                            _inproc_streams_open += 1
                    else:
                        if _streams_open >= cap:
                            over = True
                        else:
                            _streams_open += 1
                if not over:
                    new_rec = {
                        "child": None,
                        "inproc_tap": None,
                        "stop": stop,
                        "resume_ev": resume_ev,
                        "sub_num": sub_num_i,
                        "node_ip": str(node_ip),
                        "name": str(name),
                        "window": win,
                        "pane": pane_i,
                        "binary": use_binary,
                        "inproc": inproc,
                        "paused": False,
                        "replaced": False,
                        "released": False,
                    }
                    subs[sid] = new_rec
                    if sub_num_i > 0:
                        sub_num_map[sub_num_i] = sid
            if old_rec is not None:
                outbox.remove_sub(sid)
                _terminate_sub_record(old_rec)
            if over or new_rec is None:
                send_json({"t": "err", "id": sid,
                           "error": f"too many open pane feeds ({cap})"}, priority=PRIO_CRITICAL)
                return
            outbox.set_focused(sid, True)
            try:
                threading.Thread(
                    target=self._ws_sub,
                    args=(sid, str(node_ip), str(name), win, pane_i, stop, subs, subs_mu, send_json),
                    kwargs={
                        "sub_num": sub_num_i,
                        "since_seq": max(0, int(since_seq or 0)),
                        "binary": use_binary,
                        "zlib_on": ctx.zlib,
                        "apc_nonce": ctx.apc_nonce,
                        "send_binary": send_binary,
                        "inproc": inproc,
                        "sub_num_map": sub_num_map,
                        "outbox": outbox,
                        "sub_rec": new_rec,
                        "release_slot": _release_sub_slot,
                    },
                    daemon=True,
                    name=f"wb-ws-{sid[:24]}",
                ).start()
            except RuntimeError:
                with subs_mu:
                    if subs.get(sid) is new_rec:
                        subs.pop(sid, None)
                    if sub_num_i > 0 and sub_num_map.get(sub_num_i) == sid:
                        sub_num_map.pop(sub_num_i, None)
                _release_sub_slot(new_rec)
                outbox.remove_sub(sid)
                send_json({"t": "err", "id": sid, "error": "cannot start pane feed"}, priority=PRIO_CRITICAL)

        def stop_sub(sid) -> None:
            with subs_mu:
                rec = subs.pop(sid, None)
                if rec is not None:
                    old_num = int(rec.get("sub_num") or 0)
                    if old_num > 0 and sub_num_map.get(old_num) == sid:
                        sub_num_map.pop(old_num, None)
            if rec is not None:
                _release_sub_slot(rec)
                outbox.remove_sub(str(sid))
                _terminate_sub_record(rec)

        chat_subs: dict = {}
        MAX_CHAT_SUBS = 64

        def start_chat_sub(sid, node_ip, name, pane="", offset=0, inode=0, after_seq=0) -> None:
            if not (isinstance(sid, str) and sid and len(sid) <= 128):
                send_json({"t": "chat_err", "id": sid, "error": "bad chat subscription id"}, priority=PRIO_CRITICAL)
                return
            if not (isinstance(node_ip, str) and isinstance(name, str)
                    and _IP_RE.match(node_ip) and _WS_NAME_RE.match(name)):
                send_json({"t": "chat_err", "id": sid, "error": "invalid node_ip or session name"}, priority=PRIO_CRITICAL)
                return
            try:
                off_i = _parse_strict_int(offset, 0, field="offset")
                ino_i = _parse_strict_int(inode, 0, field="inode")
                aseq_i = _parse_strict_int(after_seq, 0, field="after_seq")
            except ValueError as exc:
                send_json({"t": "chat_err", "id": sid, "error": str(exc)}, priority=PRIO_CRITICAL)
                return
            stop = threading.Event()
            new_rec = {"stop": stop, "replaced": False}
            old_rec = None
            with subs_mu:
                if sid not in chat_subs and len(chat_subs) >= MAX_CHAT_SUBS:
                    send_json({"t": "chat_err", "id": sid, "error": f"too many chat subscriptions (max {MAX_CHAT_SUBS})"}, priority=PRIO_CRITICAL)
                    return
                old_rec = chat_subs.pop(sid, None)
                if old_rec is not None:
                    old_rec["replaced"] = True
                chat_subs[sid] = new_rec
            if old_rec is not None:
                old_rec["stop"].set()
            try:
                threading.Thread(
                    target=self._ws_chat_sub,
                    args=(sid, node_ip, name, str(pane or ""), off_i,
                          ino_i, aseq_i, stop, chat_subs, subs_mu, send_json),
                    kwargs={"sub_rec": new_rec},
                    daemon=True,
                    name=f"wb-wschat-{sid[:20]}",
                ).start()
            except RuntimeError:
                with subs_mu:
                    if chat_subs.get(sid) is new_rec:
                        chat_subs.pop(sid, None)
                send_json({"t": "chat_err", "id": sid, "error": "cannot start chat subscription"}, priority=PRIO_CRITICAL)

        def stop_chat_sub(sid) -> None:
            with subs_mu:
                s = chat_subs.pop(sid, None)
            if s is not None:
                s["stop"].set()

        def handle_binary_frame(raw_payload: bytes) -> None:
            try:
                ver, ftype, sub_id, seq, body = unpack_frame(raw_payload)
            except ValueError:
                return
            if ver != WIRE_VERSION:
                return
            if ftype == FTYPE_TERM_INPUT:
                with subs_mu:
                    sid_m = sub_num_map.get(sub_id, "")
                    sub_rec = subs.get(sid_m) if sid_m else None
                if sub_rec is None:
                    send_json({
                        "t": "term_input_ack",
                        "id": sid_m,
                        "sub_num": sub_id,
                        "client_seq": seq,
                        "ok": False,
                        "error": "unknown sub_id",
                    }, priority=PRIO_CRITICAL)
                    return
                _enqueue_ws_input((
                    sid_m,
                    sub_id,
                    sub_rec["node_ip"],
                    sub_rec["name"],
                    seq,
                    body,
                    False,
                    sub_rec["window"],
                    sub_rec["pane"],
                ))
            elif ftype == FTYPE_TERM_RESUME_REQ:
                def _run_resume_req() -> None:
                    if shutdown.is_set():
                        return
                    meta: dict = {}
                    if body:
                        try:
                            parsed = json.loads(body.decode("utf-8"))
                            if isinstance(parsed, dict):
                                meta = parsed
                        except (UnicodeDecodeError, ValueError):
                            meta = {}
                    with subs_mu:
                        sid_m = str(meta.get("id") or sub_num_map.get(sub_id, ""))
                        sub_rec = subs.get(sid_m) if sid_m else None
                    nip = str(meta.get("node_ip") or (sub_rec["node_ip"] if sub_rec else ""))
                    nm = str(meta.get("name") or (sub_rec["name"] if sub_rec else ""))
                    if not (nip and nm):
                        return
                    if meta.get("ticket"):
                        t_ok, _t_code, _t_rec = WS_SESSIONS.redeem_ticket(str(meta["ticket"]), ctx.client_id)
                        if not t_ok:
                            send_json({"t": "err", "id": sid_m, "error": "invalid or expired data ticket"}, priority=PRIO_CRITICAL)
                            return
                    full_nm = koreops.full_name(nm)
                    skey = f"{nip}/{full_nm}"
                    by_bytes = "received_bytes" in meta and meta.get("received_bytes") is not None
                    if by_bytes:
                        hit, chunks, base_val, cols, rows = TERM_RESUME_BUFFERS.resume_bytes(
                            skey, int(meta["received_bytes"])
                        )
                    else:
                        hit, chunks, base_val, cols, rows = TERM_RESUME_BUFFERS.resume_seq(skey, seq)
                    head_seq = TERM_RESUME_BUFFERS.head_seq(skey)

                    # Check authoritative PtyDaemon for offline delta emitted while 0 WS clients were attached
                    # (routed by actual runtime `is_native_pty`, both local and remote!).
                    req_rt_pty = _is_session_native_pty(
                        nip,
                        full_nm,
                        window=(sub_rec.get("window") if sub_rec else None),
                        pane=(sub_rec.get("pane") if sub_rec else None),
                    )
                    pty_gap = False
                    pty_base = base_val
                    if not by_bytes and seq > 0 and req_rt_pty is True:
                        try:
                            br_r = state_mod.bridge()
                            ask_after = max(seq, head_seq) if hit else seq
                            ev_res = None
                            if nip == br_r._local_node_ip():
                                from kore.backends.native_pty import NativePtyClient  # noqa: PLC0415
                                ncli = NativePtyClient(runtime_dir=_canonical_pty_runtime_dir(), auto_start=False)
                                ev_res = ncli.events_since(full_nm, since_seq=ask_after)
                            else:
                                ev_res = br_r.node_runtime_call(
                                    nip,
                                    "pty_events_since",
                                    {"session": full_nm, "since_seq": ask_after},
                                )
                            if isinstance(ev_res, dict) and ev_res.get("ok"):
                                if ev_res.get("seq_gap") or ev_res.get("truncated"):
                                    pty_gap = True
                                    pty_base = int(ev_res.get("base_seq") or base_val or 0)
                                    hit = False
                                else:
                                    evs = ev_res.get("events") or []
                                    for ev in evs:
                                        if not isinstance(ev, dict):
                                            continue
                                        if ev.get("type") in ("output", "data", None):
                                            b64_ev = ev.get("b64") or ev.get("data_b64") or ""
                                            if b64_ev:
                                                raw_ev = base64.b64decode(b64_ev)
                                            elif isinstance(ev.get("data"), str):
                                                raw_ev = ev["data"].encode("utf-8", "replace")
                                            else:
                                                raw_ev = b""
                                            ev_seq = int(ev.get("seq") or 0)
                                            if raw_ev and ev_seq > ask_after:
                                                rec_s = TERM_RESUME_BUFFERS.record(
                                                    skey, ev_seq, raw_ev, cols=cols, rows=rows
                                                )
                                                chunks.append((rec_s, raw_ev))
                                                head_seq = max(head_seq, rec_s)
                                    if not hit and not pty_gap:
                                        hit = True
                                        head_seq = max(head_seq, int(ev_res.get("head_seq") or ev_res.get("last_seq") or seq))
                        except Exception:  # noqa: BLE001
                            pass

                    if hit and not pty_gap:
                        ack = json.dumps({
                            "resumed": True,
                            "replayed_from": seq,
                            "cols": cols,
                            "rows": rows,
                        }, separators=(",", ":")).encode("utf-8")
                        send_binary(FTYPE_TERM_RESUME_ACK, sub_id, head_seq, ack, sub_key=sid_m, is_control_meta=True)
                        for cseq, cdata in chunks:
                            send_binary(FTYPE_TERM_DATA, sub_id, cseq, cdata, sub_key=sid_m)
                    else:
                        gap = json.dumps({
                            "requested_seq": seq,
                            "base_seq": pty_base,
                            "reason": "ring_evicted",
                        }, separators=(",", ":")).encode("utf-8")
                        send_binary(FTYPE_TERM_SEQ_GAP, sub_id, pty_base, gap, sub_key=sid_m, is_control_meta=True)
                        # Follow with real viewport-first snapshot (preserving scrollback + mode_bits bit 5)
                        vp = b""
                        sb = b""
                        cx, cy, mode_bits = 0, 0, 0x22
                        got_pty_snap = False
                        if req_rt_pty is True:
                            try:
                                br_s = state_mod.bridge()
                                s_res = None
                                if nip == br_s._local_node_ip():
                                    from kore.backends.native_pty import NativePtyClient  # noqa: PLC0415
                                    ncli = NativePtyClient(runtime_dir=_canonical_pty_runtime_dir(), auto_start=False)
                                    if hasattr(ncli, "snapshot"):
                                        s_res = ncli.snapshot(full_nm)
                                else:
                                    s_res = br_s.node_runtime_call(nip, "pty_snapshot", {"session": full_nm})
                                if isinstance(s_res, dict) and s_res.get("ok"):
                                    vp_b64 = s_res.get("viewport_b64") or ""
                                    sb_b64 = s_res.get("scrollback_b64") or ""
                                    vp = base64.b64decode(vp_b64) if vp_b64 else str(s_res.get("viewport") or "").encode("utf-8")
                                    sb = base64.b64decode(sb_b64) if sb_b64 else str(s_res.get("scrollback") or "").encode("utf-8")
                                    cols = int(s_res.get("cols") or cols or 120)
                                    rows = int(s_res.get("rows") or rows or 36)
                                    cx = int(s_res.get("cx") or s_res.get("cursor_x") or 0)
                                    cy = int(s_res.get("cy") or s_res.get("cursor_y") or 0)
                                    mode_bits = int(s_res.get("mode_bits") if s_res.get("mode_bits") is not None else 0x22)
                                    head_seq = max(head_seq, int(s_res.get("seq") or s_res.get("last_seq") or 0))
                                    got_pty_snap = True
                            except Exception:  # noqa: BLE001
                                got_pty_snap = False
                        if not got_pty_snap:
                            try:
                                r = koreops.read_verb("read", nip, nm, who=self._who(), lines=400, ansi=True, screen=False)
                                if r.get("ok"):
                                    cols = int(r.get("cols") or cols or 120)
                                    rows = int(r.get("rows") or rows or 36)
                                    cx = int(r.get("cursor_x") or 0)
                                    cy = int(r.get("cursor_y") or 0)
                                    is_alt = bool(r.get("alt"))
                                    c_vis = bool(r.get("cursor_vis", True))
                                    vp = _format_tmux_viewport_snapshot(
                                        str(r.get("output") or ""),
                                        cx,
                                        cy,
                                        alt=is_alt,
                                        cursor_vis=c_vis,
                                    )
                                    mode_bits = (0x01 if is_alt else 0x20) | (0x02 if c_vis else 0)
                            except Exception:  # noqa: BLE001
                                pass
                        snap_pl = encode_snapshot(cols, rows, cx, cy, mode_bits, vp, sb, compress=ctx.zlib)
                        send_binary(FTYPE_TERM_SNAPSHOT, sub_id, head_seq, snap_pl, sub_key=sid_m, is_snapshot=True)

                try:
                    _WS_RPC_POOL.submit(_run_resume_req)
                except Exception:  # noqa: BLE001
                    _run_resume_req()
            elif ftype == FTYPE_AUDIO_PCM:
                AUDIO.ingest_frame(sub_id, seq, body)

        def pinger() -> None:
            while not shutdown.wait(_WS_PING_S):
                if not ws_send(0x9, b"", priority=PRIO_CRITICAL):
                    break

        threading.Thread(target=pinger, daemon=True, name="wb-ws-ping").start()

        # Control loop (this thread). Assemble fragments; handle text & binary frames inline.
        msg_op, msg_buf = 0, bytearray()
        try:
            while not shutdown.is_set():
                fr = _ws_read_frame(self.rfile)
                if fr is None:
                    break
                fin, opcode, payload = fr
                if opcode == 0x8:
                    if len(payload) >= 2:
                        close_code_seen[0] = struct.unpack("!H", payload[:2])[0]
                    close_reason_seen[0] = "client_close"
                    ws_close(_sanitize_ws_close_code(close_code_seen[0] or 1000))
                    break
                if opcode == 0x9:
                    ws_send(0xA, payload, priority=PRIO_CRITICAL)
                    continue
                if opcode == 0xA:
                    continue
                if opcode in (0x1, 0x2):
                    if msg_op:
                        break
                    msg_op, msg_buf = opcode, bytearray(payload)
                elif opcode == 0x0:
                    if not msg_op:
                        break
                    msg_buf += payload
                else:
                    break
                if len(msg_buf) > WS_MAX_MSG:
                    close_reason_seen[0] = "msg_too_large"
                    break
                if not fin:
                    continue
                if msg_op == 0x2:
                    handle_binary_frame(bytes(msg_buf))
                elif msg_op == 0x1:
                    try:
                        m = json.loads(bytes(msg_buf).decode("utf-8"))
                    except (UnicodeDecodeError, ValueError):
                        m = None
                    if isinstance(m, dict):
                        try:
                            ctx.last_seen = time.time()
                            t = m.get("t")
                            if t == "ping":
                                # P0 critical heartbeat: preempts all terminal stdout bursts!
                                send_json({
                                    "t": "pong",
                                    "ts": m.get("ts") or 0,
                                    "server_ts": int(time.time() * 1000),
                                }, priority=PRIO_CRITICAL)
                            elif t == "client_hello":
                                req_tok = str(m.get("reconnect_token") or "").strip()
                                resumed = False
                                if resumed_via_query and (not req_tok or req_tok == q_reconnect or req_tok == ctx.reconnect_token):
                                    resumed = True
                                    resumed_via_query = False
                                elif req_tok:
                                    old_cid = ctx.client_id
                                    r_ctx, r_ok = WS_SESSIONS.resume(req_tok)
                                    if r_ok and r_ctx is not None:
                                        if old_cid != r_ctx.client_id:
                                            WS_SESSIONS.on_disconnect(old_cid, clean_close=True)
                                        ctx = r_ctx
                                        ctx.send_fn = lambda obj: send_json(obj, priority=PRIO_CRITICAL)
                                        ctx.control_subscribed = bool(control_sub_id)
                                        conn_gen = ctx.conn_gen
                                        resumed = True
                                        OWNERSHIP.on_reconnect(ctx.client_id)
                                if "binary" in m:
                                    ctx.binary = bool(m.get("binary"))
                                if "zlib" in m:
                                    ctx.zlib = bool(m.get("zlib"))
                                if m.get("protocol_version") in (2, 3):
                                    ctx.protocol_version = int(m["protocol_version"])
                                raw_acts = m.get("actions") if isinstance(m.get("actions"), list) else (
                                    m.get("client_actions") if isinstance(m.get("client_actions"), list) else None
                                )
                                WS_SESSIONS.update_meta(
                                    ctx.client_id,
                                    kind=m.get("kind") if "kind" in m else None,
                                    label=m.get("label") if "label" in m else None,
                                    ip=peer_ip,
                                    active_workspace_id=(
                                        m.get("active_workspace_id") if "active_workspace_id" in m else None
                                    ),
                                    focused_group_id=(
                                        m.get("focused_group_id") if "focused_group_id" in m else None
                                    ),
                                    actions=raw_acts,
                                )
                                send_json({
                                    "t": "welcome",
                                    "protocol_version": ctx.protocol_version,
                                    "api_revision": API_REVISION,
                                    "resumed": resumed,
                                    "client_id": ctx.client_id,
                                    "reconnect_token": ctx.reconnect_token,
                                    "reconnect_ttl_s": int(ctx.ttl_s),
                                    "apc_nonce": str(ctx.apc_nonce),
                                    "binary": ctx.binary,
                                }, priority=PRIO_CRITICAL)
                            elif t == "client_caps":
                                raw_acts = m.get("actions") if isinstance(m.get("actions"), list) else (
                                    m.get("client_actions") if isinstance(m.get("client_actions"), list) else None
                                )
                                WS_SESSIONS.update_meta(
                                    ctx.client_id,
                                    kind=m.get("kind") if "kind" in m else None,
                                    label=m.get("label") if "label" in m else None,
                                    active_workspace_id=(
                                        m.get("active_workspace_id") if "active_workspace_id" in m else None
                                    ),
                                    focused_group_id=(
                                        m.get("focused_group_id") if "focused_group_id" in m else None
                                    ),
                                    actions=raw_acts,
                                )
                            elif t == "client_action_reply":
                                BROKER.submit_client_action_reply(
                                    str(m.get("call_id") or ""),
                                    bool(m.get("ok", False)),
                                    result=m.get("result"),
                                    error=str(m.get("error") or ""),
                                    client_id=ctx.client_id,
                                )
                            elif t == "session.bootstrap":
                                try:
                                    _WS_RPC_POOL.submit(handle_session_bootstrap, dict(m))
                                except Exception:  # noqa: BLE001
                                    handle_session_bootstrap(m)
                            elif t == "sub":
                                start_sub(
                                    m.get("id"),
                                    m.get("node_ip"),
                                    m.get("name"),
                                    m.get("window"),
                                    m.get("pane"),
                                    sub_num=_parse_strict_int(m.get("sub_num"), 0, field="sub_num"),
                                    since_seq=_parse_strict_int(m.get("since_seq"), 0, field="since_seq"),
                                    binary=bool(m.get("binary", False)),
                                    ticket=str(m.get("ticket") or ""),
                                )
                            elif t == "unsub":
                                stop_sub(m.get("id"))
                            elif t == "term_pause":
                                sid_p = str(m.get("id") or "")
                                if not sid_p and m.get("sub_num"):
                                    snum_p = _parse_strict_int(m["sub_num"], 0, field="sub_num")
                                    with subs_mu:
                                        sid_p = sub_num_map.get(snum_p, "")
                                if sid_p:
                                    with subs_mu:
                                        rec_p = subs.get(sid_p)
                                        if rec_p is not None:
                                            rec_p["paused"] = True
                                    outbox.set_paused(sid_p, True)
                            elif t == "term_resume":
                                sid_r = str(m.get("id") or "")
                                if not sid_r and m.get("sub_num"):
                                    snum_r = _parse_strict_int(m["sub_num"], 0, field="sub_num")
                                    with subs_mu:
                                        sid_r = sub_num_map.get(snum_r, "")
                                if sid_r:
                                    need_rec = outbox.set_paused(sid_r, False)
                                    outbox.set_focused(sid_r, True)
                                    trig_fn = None
                                    with subs_mu:
                                        rec_r = subs.get(sid_r)
                                        if rec_r is not None:
                                            rec_r["paused"] = False
                                            ev_r = rec_r.get("resume_ev")
                                            if ev_r is not None:
                                                ev_r.set()
                                            if need_rec or outbox.is_recovery_ready(sid_r):
                                                trig_fn = rec_r.get("trigger_recovery")
                                    if callable(trig_fn):
                                        try:
                                            _WS_RPC_POOL.submit(trig_fn)
                                        except Exception:  # noqa: BLE001
                                            pass
                            elif t == "term_input":
                                sid_i = str(m.get("id") or "")
                                sub_num_i = _parse_strict_int(m.get("sub_num"), 0, field="sub_num")
                                nip_i = str(m.get("node_ip") or "")
                                nm_i = str(m.get("name") or "")
                                cseq_i = _parse_strict_int(m.get("client_seq"), 0, field="client_seq")
                                submit_i = bool(m.get("submit", False))
                                raw_b = b""
                                if m.get("data_b64"):
                                    try:
                                        raw_b = base64.b64decode(str(m["data_b64"]))
                                    except Exception:  # noqa: BLE001
                                        raw_b = b""
                                elif m.get("data") is not None:
                                    raw_b = str(m["data"]).encode("utf-8")
                                _enqueue_ws_input((
                                    sid_i, sub_num_i, nip_i, nm_i, cseq_i, raw_b, submit_i,
                                    m.get("window"), m.get("pane"),
                                ))
                            elif t == "own_block":
                                # Track focused vs background terminal priority in WsOutbox
                                nip_f = str(m.get("node_ip") or "")
                                nm_f = str(m.get("name") or "")
                                act_f = str(m.get("action") or "request").strip().lower()
                                if nip_f and nm_f and act_f == "take":
                                    full_f = koreops.full_name(nm_f)
                                    with subs_mu:
                                        for s_id, s_rec in subs.items():
                                            s_full = koreops.full_name(str(s_rec.get("name") or ""))
                                            is_match = (s_rec.get("node_ip") == nip_f and s_full == full_f)
                                            outbox.set_focused(s_id, is_match)

                                def _run_own_block(msg_o: dict, cid_o: str, who_o: str) -> None:
                                    nip_o = str(msg_o.get("node_ip") or "")
                                    nm_o = str(msg_o.get("name") or "")
                                    if not (nip_o and nm_o):
                                        return
                                    full_o = koreops.full_name(nm_o)
                                    pol_o = koreops.policy()
                                    try:
                                        koreops.validate_node_gate(pol_o, nip_o, require_routable=False)
                                    except koreops.KoreOpsError as exc:
                                        send_json({"t": "err", "error": str(exc)}, priority=PRIO_CRITICAL)
                                        return
                                    if not (pol_o.get("verbs") or {}).get("resize", False):
                                        send_json({"t": "err", "error": "refused: verb 'resize' is disabled in the allowlist"}, priority=PRIO_CRITICAL)
                                        return
                                    if full_o in (pol_o.get("protected_sessions") or []):
                                        send_json({"t": "err", "error": f"refused: {full_o!r} is in protected_sessions"}, priority=PRIO_CRITICAL)
                                        return
                                    try:
                                        koreops.validate_node_gate(pol_o, nip_o, require_routable=True)
                                    except koreops.KoreOpsError as exc:
                                        send_json({"t": "err", "error": str(exc)}, priority=PRIO_CRITICAL)
                                        return
                                    ok_rz, recent_rz = koreops._resize_rate_ok(int(pol_o.get("max_resize_per_minute", 240)))
                                    if not ok_rz:
                                        send_json({"t": "err", "error": f"refused: resize rate limit — {recent_rz} resizes in the last 60s"}, priority=PRIO_CRITICAL)
                                        return
                                    skey_o = f"{nip_o}/{full_o}"
                                    act_o = str(msg_o.get("action") or "request").strip().lower()
                                    try:
                                        c_o = _parse_strict_int(msg_o.get("cols"), 0, field="cols")
                                        r_o = _parse_strict_int(msg_o.get("rows"), 0, field="rows")
                                        pw_o = _parse_strict_int(msg_o.get("pixel_w"), 0, field="pixel_w")
                                        ph_o = _parse_strict_int(msg_o.get("pixel_h"), 0, field="pixel_h")
                                    except ValueError as exc:
                                        send_json({"t": "err", "error": str(exc)}, priority=PRIO_CRITICAL)
                                        return
                                    try:
                                        st_o = OWNERSHIP.apply(
                                            skey_o,
                                            cid_o,
                                            act_o,
                                            cols=c_o,
                                            rows=r_o,
                                            pixel_w=pw_o,
                                            pixel_h=ph_o,
                                        )
                                        # Deduplicate identical (owner, cols, rows, pixel_w, pixel_h) bursts!
                                        if not st_o.get("changed", True) and act_o != "disown":
                                            return
                                        # Forward own_block (incl. pixel dims) to native-pty daemon or remote runtime
                                        forwarded_pty = False
                                        try:
                                            br_o = state_mod.bridge()
                                            if nip_o == br_o._local_node_ip():
                                                if br_o._load_node_runtime().pty_has(full_o):
                                                    from kore.backends.native_pty import NativePtyClient  # noqa: PLC0415
                                                    ncli = NativePtyClient(runtime_dir=_canonical_pty_runtime_dir(), auto_start=False)
                                                    ncli.own_block(
                                                        full_o,
                                                        client_id=cid_o,
                                                        action=act_o,
                                                        cols=c_o,
                                                        rows=r_o,
                                                        pixel_w=pw_o,
                                                        pixel_h=ph_o,
                                                    )
                                                    forwarded_pty = True
                                            else:
                                                # Skip wasted /runtime pty_own_block RPC on known tmux sessions or legacy nodes
                                                now_m = time.monotonic()
                                                with _REMOTE_NO_PTY_OWN_BLOCK_MU:
                                                    no_pty_until = _REMOTE_NO_PTY_OWN_BLOCK.get(nip_o, 0.0)
                                                if not _is_known_tmux_session(nip_o, full_o) and now_m >= no_pty_until:
                                                    r_own = br_o.node_runtime_call(
                                                        nip_o,
                                                        "pty_own_block",
                                                        {
                                                            "session": full_o,
                                                            "client_id": cid_o,
                                                            "action": act_o,
                                                            "cols": c_o,
                                                            "rows": r_o,
                                                            "pixel_w": pw_o,
                                                            "pixel_h": ph_o,
                                                        },
                                                    )
                                                    if isinstance(r_own, dict) and r_own.get("ok"):
                                                        forwarded_pty = True
                                                    elif isinstance(r_own, dict) and "unknown runtime op" in str(r_own.get("error") or "").lower():
                                                        with _REMOTE_NO_PTY_OWN_BLOCK_MU:
                                                            _REMOTE_NO_PTY_OWN_BLOCK[nip_o] = now_m + _REMOTE_NO_PTY_OWN_BLOCK_TTL_S
                                        except Exception:  # noqa: BLE001
                                            forwarded_pty = False

                                        # Fallback for tmux sessions when this client is now the owner
                                        if (
                                            not forwarded_pty
                                            and st_o.get("owner_client_id") == cid_o
                                            and st_o.get("cols", 0) > 0
                                            and st_o.get("rows", 0) > 0
                                        ):
                                            try:
                                                koreops.resize_window(
                                                    nip_o, nm_o,
                                                    cols=int(st_o["cols"]),
                                                    rows=int(st_o["rows"]),
                                                    who=who_o,
                                                )
                                            except Exception:  # noqa: BLE001
                                                pass
                                    except ValueError:
                                        pass

                                try:
                                    _WS_RPC_POOL.submit(_run_own_block, dict(m), ctx.client_id, self._who())
                                except Exception:  # noqa: BLE001
                                    _run_own_block(m, ctx.client_id, self._who())
                            elif t == "undo_close":
                                def _run_undo_close(msg_u: dict, who_u: str) -> None:
                                    act_u = str(msg_u.get("action") or "").strip().lower()
                                    if act_u == "close":
                                        nip_u = str(msg_u.get("node_ip") or "")
                                        nm_u = str(msg_u.get("name") or "")
                                        secs_u = _qint(msg_u.get("undoable_for_secs"), 60, 0, 600)
                                        full_u = koreops.full_name(nm_u) if nm_u else ""
                                        want_uc = (f"undo-close:{nip_u}:{full_u}", f"stop:{nip_u}:{full_u}")
                                        if not (nip_u and nm_u) or str(msg_u.get("confirm") or "") not in want_uc:
                                            send_json({
                                                "t": "err",
                                                "error": f"confirm must equal {want_uc[0]!r}",
                                            }, priority=PRIO_CRITICAL)
                                            return
                                        try:
                                            UNDO_MANAGER.soft_close(
                                                nip_u,
                                                nm_u,
                                                undoable_for_secs=secs_u,
                                                who=who_u,
                                            )
                                        except koreops.KoreOpsError as exc:
                                            send_json({
                                                "t": "err",
                                                "error": str(exc),
                                            }, priority=PRIO_CRITICAL)
                                    elif act_u == "restore":
                                        try:
                                            UNDO_MANAGER.restore(str(msg_u.get("undo_id") or ""))
                                        except koreops.KoreOpsError as exc:
                                            send_json({"t": "err", "error": str(exc)}, priority=PRIO_CRITICAL)

                                try:
                                    _WS_RPC_POOL.submit(_run_undo_close, dict(m), self._who())
                                except Exception:  # noqa: BLE001
                                    _run_undo_close(m, self._who())
                            elif t == "ui_prompt_reply":
                                BROKER.prompts.resolve(
                                    str(m.get("prompt_id") or ""),
                                    client_id=ctx.client_id,
                                    value=m.get("value"),
                                    cancelled=bool(m.get("cancelled", False)),
                                )
                            elif t == "layout_sync":
                                prof_l = str(m.get("profile") or "default")
                                payload_l = m.get("payload")
                                if isinstance(payload_l, dict):
                                    try:
                                        with _LAYOUT_OP_MU:
                                            saved = EVENT_STORE.save_layout(
                                                payload_l,
                                                profile=prof_l,
                                                expected_revision=m.get("revision"),
                                                updated_by=ctx.client_id,
                                            )
                                        if saved.get("ok"):
                                            BROKER.publish_layout_sync(
                                                saved["profile"],
                                                saved["revision"],
                                                saved["payload"],
                                                origin_client_id=ctx.client_id,
                                            )
                                    except (ValueError, TypeError, KeyError) as exc:
                                        send_json({"t": "err", "error": f"layout_sync rejected: {exc}"}, priority=PRIO_CRITICAL)
                            elif t == "chat_sub":
                                start_chat_sub(
                                    m.get("id"), m.get("node_ip"), m.get("name"),
                                    m.get("pane") or "", m.get("offset") or 0,
                                    m.get("inode") or 0, m.get("after_seq") or 0,
                                )
                            elif t == "chat_unsub":
                                stop_chat_sub(m.get("id"))
                            elif t in ("roster_sub", "subscribe"):
                                start_control_sub(_parse_strict_int(
                                    m.get("after_seq") if m.get("after_seq") is not None else m.get("since_seq"),
                                    0,
                                    field="after_seq",
                                ))
                            elif t in ("roster_unsub", "unsubscribe"):
                                stop_control_sub()
                        except (ValueError, TypeError, KeyError) as exc:
                            send_json({"t": "err", "error": f"bad message: {exc}"}, priority=PRIO_CRITICAL)
                msg_op, msg_buf = 0, bytearray()
        except OSError as exc:
            close_reason_seen[0] = f"read_err:{type(exc).__name__}"
        finally:
            outbox.abort(reason=close_reason_seen[0])
            shutdown.set()
            for q_end in (input_q, fast_input_q):
                try:
                    q_end.put_nowait(None)
                except queue.Full:
                    pass
            stop_control_sub()
            clean_close = close_code_seen[0] == 1000
            did_disc = WS_SESSIONS.on_disconnect(ctx.client_id, clean_close=clean_close, expected_gen=conn_gen)
            if did_disc:
                OWNERSHIP.on_disconnect(ctx.client_id, clean_close=clean_close)
            with subs_mu:
                live_term = list(subs.values())
                live_chat = list(chat_subs.values())
                subs.clear()
                sub_num_map.clear()
            for s in live_term:
                _release_sub_slot(s)
                _terminate_sub_record(s)
            for s in live_chat:
                s["stop"].set()
            for _ in range(30):
                with subs_mu:
                    if not chat_subs:
                        break
                time.sleep(0.05)
            try:
                sock.close()
            except OSError:
                pass
            st_ob = outbox.stats()
            _log_ws(
                "close",
                channel=channel,
                client=ctx.client_id,
                code=close_code_seen[0] or st_ob.get("close_code") or 0,
                reason=close_reason_seen[0] or st_ob.get("close_reason") or "eof",
                sent=st_ob.get("total_sent", 0),
                dropped=st_ob.get("dropped_term_frames", 0),
                recov=st_ob.get("recovery_triggers", 0),
            )

    def _ws_chat_sub(self, sid, node_ip, name, pane, offset, inode, after_seq,
                     stop, chat_subs, subs_mu, send_json, *, sub_rec: dict | None = None) -> None:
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
            was_replaced = bool(sub_rec.get("replaced")) if isinstance(sub_rec, dict) else False
            with subs_mu:
                if sub_rec is not None:
                    if chat_subs.get(sid) is sub_rec:
                        chat_subs.pop(sid, None)
                else:
                    chat_subs.pop(sid, None)
            if not was_replaced:
                send_json({"t": "chat_end", "id": sid})

    def _ws_kill_child(self, child) -> None:
        if child is None:
            return
        try:
            child.terminate()
            child.wait(timeout=3)
        except (OSError, subprocess.TimeoutExpired):
            try:
                child.kill()
            except OSError:
                pass
            try:
                child.wait(timeout=2.0)
            except (OSError, subprocess.TimeoutExpired):
                pass
        try:
            if child.stdout is not None:
                child.stdout.close()
        except (OSError, ValueError):
            pass

    def _ws_sub(
        self,
        sid,
        node_ip,
        name,
        window,
        pane,
        stop,
        subs,
        subs_mu,
        send_json,
        *,
        sub_num: int = 0,
        since_seq: int = 0,
        binary: bool = False,
        zlib_on: bool = False,
        apc_nonce: int = 0,
        send_binary=None,
        inproc: bool = False,
        sub_num_map: dict | None = None,
        outbox: WsOutbox | None = None,
        sub_rec: dict | None = None,
        release_slot=None,
    ) -> None:
        """One subscription: supports both v2 JSON frames and v3 binary frames with
        in-process PtyDaemon atomic snapshot+tap, `since_seq` resume, `term_pause`/`term_resume`,
        ground-state `recovery_paint`, and zero double-paint / zero false RESUME_ACK on tmux."""
        global _streams_open, _inproc_streams_open
        child = None
        inproc_tap = None
        full = koreops.full_name(name)
        skey = f"{node_ip}/{full}"
        use_bin = bool(binary and sub_num > 0 and callable(send_binary))
        local_seq = max(0, int(since_seq or 0))
        cur_cols, cur_rows = 120, 36
        resume_ev = sub_rec.get("resume_ev") if isinstance(sub_rec, dict) else None
        recovery_mu = threading.RLock()
        snap_seq_captured = 0
        snap_seq_known = False

        def _send_bin(
            ftype: int,
            seq_val: int,
            payload: bytes = b"",
            *,
            is_snapshot: bool = False,
            is_control_meta: bool = False,
        ) -> bool:
            try:
                return bool(send_binary(
                    ftype,
                    sub_num,
                    seq_val,
                    payload,
                    sub_key=sid,
                    is_snapshot=is_snapshot,
                    is_control_meta=is_control_meta,
                ))
            except TypeError:
                return bool(send_binary(ftype, sub_num, seq_val, payload))

        def _emit_data(raw_bytes: bytes, seq_hint: int | None = None, *, is_snapshot: bool = False) -> bool:
            nonlocal local_seq
            if stop.is_set():
                return False
            if not raw_bytes:
                return True
            with recovery_mu:
                if stop.is_set():
                    return False
                if not is_snapshot and seq_hint is not None:
                    sh_i = int(seq_hint)
                    if 0 < sh_i <= snap_seq_captured:
                        return True
                eff_seq = TERM_RESUME_BUFFERS.record(
                    skey,
                    int(seq_hint) if (seq_hint is not None and int(seq_hint) > 0) else 0,
                    raw_bytes,
                    cols=cur_cols,
                    rows=cur_rows,
                )
                local_seq = max(local_seq, eff_seq)
                chunk_max = 65536
                if use_bin:
                    # Slice to <= 64 KiB chunks so P0/P1 frames interleave cleanly in WsOutbox
                    if len(raw_bytes) <= chunk_max:
                        return _send_bin(FTYPE_TERM_DATA, eff_seq, raw_bytes, is_snapshot=is_snapshot)
                    for off in range(0, len(raw_bytes), chunk_max):
                        if not _send_bin(FTYPE_TERM_DATA, eff_seq, raw_bytes[off:off + chunk_max], is_snapshot=is_snapshot):
                            return False
                    return True
                # Slice v2 JSON `out` payloads to <= 64 KiB raw so P0/P1 frames interleave cleanly
                for off in range(0, len(raw_bytes), chunk_max):
                    part = raw_bytes[off:off + chunk_max]
                    b64_part = base64.b64encode(part).decode("ascii")
                    if outbox is not None:
                        payload_j = json.dumps(
                            {"t": "out", "id": sid, "b64": b64_part},
                            ensure_ascii=False,
                        ).encode("utf-8")
                        if not outbox.enqueue_term(sid, payload_j, opcode=0x1, is_snapshot=is_snapshot):
                            return False
                    elif not send_json({"t": "out", "id": sid, "b64": b64_part}):
                        return False
                return True

        def _emit_geom(cols: int, rows: int, *, initial: bool = False) -> bool:
            nonlocal cur_cols, cur_rows
            if stop.is_set():
                return False
            cur_cols, cur_rows = int(cols), int(rows)
            if use_bin:
                apc = encode_apc_event(apc_nonce, {"type": "resize", "cols": cur_cols, "rows": cur_rows, "initial": initial})
                return _send_bin(FTYPE_TERM_APC_EVENT, local_seq, apc, is_control_meta=True)
            return bool(send_json({"t": "hello" if initial else "geom", "id": sid, "cols": cur_cols, "rows": cur_rows}))

        def _emit_seq_gap(base_seq: int, req_seq: int, reason: str = "ring_evicted") -> bool:
            if stop.is_set():
                return False
            if use_bin:
                payload = json.dumps({
                    "requested_seq": int(req_seq),
                    "base_seq": int(base_seq),
                    "reason": reason,
                }, separators=(",", ":")).encode("utf-8")
                return _send_bin(FTYPE_TERM_SEQ_GAP, int(base_seq), payload, is_control_meta=True)
            return bool(send_json({
                "t": "seq_gap",
                "id": sid,
                "sub_num": sub_num,
                "base_seq": int(base_seq),
                "requested_seq": int(req_seq),
                "reason": reason,
            }))

        def _emit_pty_event_apc(ev_obj: dict) -> bool:
            """Forward a native-pty lifecycle event (dormant/woken/reloading) as an APC frame."""
            et = str(ev_obj.get("type") or "")
            if et not in ("session_dormant", "session_woken", "daemon_reloading"):
                return True
            if not use_bin:
                return True
            ev_payload = dict(ev_obj)
            ev_payload.setdefault("session", full)
            if et == "session_dormant":
                ev_payload.setdefault("reason", "host_or_daemon_restart")
            elif et == "daemon_reloading":
                ev_payload.setdefault("reason", "hot_reload")
            apc_ev = encode_apc_event(apc_nonce, ev_payload)
            return _send_bin(FTYPE_TERM_APC_EVENT, local_seq, apc_ev, is_control_meta=True)

        try:
            hub = _get_reverse_hub()
            is_reverse = bool(hub is not None and hub.has_node(node_ip))
            rt_is_pty = True if inproc else _is_session_native_pty(node_ip, full, window=window, pane=pane)
            is_native_pty = bool(rt_is_pty is True)
            resumed_from_buf = False
            snapshot_sent = False
            effective_since = max(0, int(since_seq or 0))
            if use_bin and since_seq > 0:
                if rt_is_pty is False or (not is_native_pty and not is_reverse):
                    # tmux PaneTap does NOT honor since_seq from an authoritative byte ring:
                    # NEVER emit a false RESUME_ACK (which causes PaneTap._paint(hist=True) to
                    # append 2000 duplicate lines!). Signal SEQ_GAP so client resets cleanly once.
                    if not _emit_seq_gap(0, since_seq, reason="tmux_full_repaint"):
                        return
                else:
                    hit, chunks, _base_seq, b_cols, b_rows = TERM_RESUME_BUFFERS.resume_seq(skey, since_seq)
                    if hit and chunks:
                        # Replay any chunks already in buffer, then STILL query authoritative PtyDaemon for offline delta!
                        cur_cols, cur_rows = b_cols, b_rows
                        head_s = TERM_RESUME_BUFFERS.head_seq(skey)
                        ack = json.dumps({
                            "resumed": True,
                            "replayed_from": since_seq,
                            "cols": cur_cols,
                            "rows": cur_rows,
                        }, separators=(",", ":")).encode("utf-8")
                        if not _send_bin(FTYPE_TERM_RESUME_ACK, head_s, ack, is_control_meta=True):
                            return
                        for cseq, cdata in chunks:
                            local_seq = max(local_seq, cseq)
                            if not _send_bin(FTYPE_TERM_DATA, cseq, cdata):
                                return
                        effective_since = max(effective_since, local_seq)
                        resumed_from_buf = True

            def _fetch_pty_snapshot(*, recovery: bool = False) -> dict | None:
                try:
                    if inproc:
                        from kore.backends.native_pty import NativePtyClient  # noqa: PLC0415
                        ncli = NativePtyClient(runtime_dir=_canonical_pty_runtime_dir(), auto_start=False)
                        if recovery and hasattr(ncli, "recovery_snapshot"):
                            s_res = ncli.recovery_snapshot(full)
                            if isinstance(s_res, dict) and s_res.get("ok"):
                                return s_res
                        if hasattr(ncli, "snapshot"):
                            s_res = ncli.snapshot(full)
                            if isinstance(s_res, dict) and s_res.get("ok"):
                                return s_res
                    elif is_native_pty:
                        br_sp = state_mod.bridge()
                        op_sp = "pty_recovery_snapshot" if recovery else "pty_snapshot"
                        s_res = br_sp.node_runtime_call(node_ip, op_sp, {"session": full})
                        if isinstance(s_res, dict) and s_res.get("ok"):
                            return s_res
                        if recovery:
                            s_res = br_sp.node_runtime_call(node_ip, "pty_snapshot", {"session": full})
                            if isinstance(s_res, dict) and s_res.get("ok"):
                                return s_res
                except Exception:  # noqa: BLE001
                    pass
                return None

            def _emit_pty_snapshot_res(s_res: dict) -> tuple[bool, int]:
                nonlocal cur_cols, cur_rows, local_seq, snapshot_sent, effective_since
                nonlocal snap_seq_captured, snap_seq_known
                with recovery_mu:
                    vp_b64 = s_res.get("viewport_b64") or ""
                    sb_b64 = s_res.get("scrollback_b64") or ""
                    vp_b = base64.b64decode(vp_b64) if vp_b64 else str(s_res.get("viewport") or "").encode("utf-8")
                    sb_b = base64.b64decode(sb_b64) if sb_b64 else str(s_res.get("scrollback") or "").encode("utf-8")
                    cur_cols = int(s_res.get("cols") or cur_cols)
                    cur_rows = int(s_res.get("rows") or cur_rows)
                    cx_i = int(s_res.get("cx") or s_res.get("cursor_x") or 0)
                    cy_i = int(s_res.get("cy") or s_res.get("cursor_y") or 0)
                    m_bits = int(s_res.get("mode_bits") if s_res.get("mode_bits") is not None else 0x22)
                    has_seq = (s_res.get("seq") is not None or s_res.get("last_seq") is not None)
                    raw_seq = s_res.get("seq") if s_res.get("seq") is not None else s_res.get("last_seq")
                    snap_seq = int(raw_seq or 0)
                    if has_seq:
                        snap_seq_known = True
                        if snap_seq > 0:
                            local_seq = max(local_seq, snap_seq)
                            effective_since = max(effective_since, snap_seq)
                            snap_seq_captured = max(snap_seq_captured, snap_seq)
                    snap_pl = encode_snapshot(
                        cur_cols, cur_rows, cx_i, cy_i, m_bits, vp_b, sb_b, compress=zlib_on,
                    )
                    if not _send_bin(FTYPE_TERM_SNAPSHOT, local_seq, snap_pl, is_snapshot=True):
                        return False, snap_seq
                    snapshot_sent = True
                    is_dormant_snap = (
                        bool(s_res.get("dormant"))
                        or str(s_res.get("status") or "").strip().lower() == "dormant"
                    )
                    if is_dormant_snap and use_bin:
                        apc_d = encode_apc_event(apc_nonce, {
                            "type": "session_dormant",
                            "session": full,
                            "provider": str(s_res.get("provider") or s_res.get("detected_provider") or ""),
                            "bound_session_id": str(s_res.get("bound_session_id") or ""),
                            "cwd": str(s_res.get("cwd") or s_res.get("live_cwd") or ""),
                            "reason": "host_or_daemon_restart",
                        })
                        if not _send_bin(FTYPE_TERM_APC_EVENT, local_seq, apc_d, is_control_meta=True):
                            return False, snap_seq
                    return True, snap_seq

            def _drain_inproc_up_to(seq_floor: int) -> None:
                if inproc_tap is not None and int(seq_floor or 0) > 0:
                    try:
                        getattr(inproc_tap, "drain_up_to", lambda _s: None)(int(seq_floor))
                    except Exception:  # noqa: BLE001
                        pass

            def _send_pty_snapshot_once() -> bool:
                """Fetch authoritative VtEngine/PtyDaemon snapshot (viewport+scrollback+mode_bits)."""
                s_res = _fetch_pty_snapshot()
                if s_res is None:
                    return False
                ok_s, seq_s = _emit_pty_snapshot_res(s_res)
                if ok_s and seq_s > 0:
                    _drain_inproc_up_to(seq_s)
                return ok_s

            def _maybe_emit_recovery_paint(*, for_inproc: bool) -> bool:
                """Emit atomic viewport-only `recovery_paint` without wiping client scrollback."""
                nonlocal cur_cols, cur_rows
                if stop.is_set() or outbox is None:
                    return not stop.is_set()
                with recovery_mu:
                    if stop.is_set() or not outbox.is_recovery_ready(sid):
                        return not stop.is_set()
                    if for_inproc or is_native_pty:
                        s_res = _fetch_pty_snapshot(recovery=True)
                        if s_res is None:
                            if for_inproc:
                                return True
                        else:
                            # Wait for parser ground state when PtyDaemon VtEngine reports it
                            if s_res.get("ground_state") is False:
                                return True
                            snap_seq = int(s_res.get("seq") or s_res.get("last_seq") or 0)
                            if use_bin:
                                ok_s, seq_s = _emit_pty_snapshot_res(s_res)
                                if ok_s:
                                    outbox.clear_recovery(sid)
                                    _drain_inproc_up_to(seq_s or snap_seq)
                                return ok_s
                            vp_b64 = s_res.get("viewport_b64") or ""
                            vp_b = base64.b64decode(vp_b64) if vp_b64 else str(s_res.get("viewport") or "").encode("utf-8")
                            ok_e = _emit_data(b"\x1b[H\x1b[2J" + vp_b, seq_hint=snap_seq or None, is_snapshot=True)
                            if ok_e:
                                outbox.clear_recovery(sid)
                                _drain_inproc_up_to(snap_seq)
                            return ok_e
                    try:
                        r = koreops.read_verb("read", node_ip, name, who=self._who(),
                                              lines=400, ansi=True, screen=True, window=window, pane=pane)
                        if r and r.get("ok"):
                            cur_cols = int(r.get("cols") or cur_cols)
                            cur_rows = int(r.get("rows") or cur_rows)
                            cx_r = int(r.get("cursor_x") or 0)
                            cy_r = int(r.get("cursor_y") or 0)
                            is_alt_r = bool(r.get("alt"))
                            c_vis_r = bool(r.get("cursor_vis", True))
                            vp_bytes = _format_tmux_viewport_snapshot(
                                str(r.get("output") or ""),
                                cx_r,
                                cy_r,
                                alt=is_alt_r,
                                cursor_vis=c_vis_r,
                            )
                            if use_bin:
                                m_bits = (0x01 if is_alt_r else 0x20) | (0x02 if c_vis_r else 0)
                                snap_pl = encode_snapshot(
                                    cur_cols, cur_rows,
                                    cx_r, cy_r,
                                    m_bits, vp_bytes, b"", compress=zlib_on,
                                )
                                ok_sent = _send_bin(FTYPE_TERM_SNAPSHOT, local_seq, snap_pl, is_snapshot=True)
                            else:
                                ok_sent = _emit_data(vp_bytes, is_snapshot=True)
                            if ok_sent:
                                outbox.clear_recovery(sid)
                            return ok_sent
                    except Exception:  # noqa: BLE001
                        pass
                    return True

            if isinstance(sub_rec, dict):
                with subs_mu:
                    if subs.get(sid) is sub_rec and not stop.is_set():
                        sub_rec["trigger_recovery"] = lambda _ip=inproc: _maybe_emit_recovery_paint(for_inproc=_ip)

            if stop.is_set():
                return

            # Fast path 1: In-process NativePtyTap directly against local PtyDaemon (zero child fork)
            # Atomic snapshot + subscribe: capture VtEngine snapshot first (getting snap_seq), then
            # start tap from `since_seq=snap_seq` so bytes emitted between snapshot and tap start
            # are NEVER lost and NEVER double-painted!
            if inproc:
                def _on_pty_event(ev: dict) -> None:
                    if not isinstance(ev, dict):
                        return
                    et = ev.get("type")
                    if et == "activity":
                        recs_ev = ev.get("records")
                        if isinstance(recs_ev, list):
                            ACTIVITY.sync_pty_records(node_ip, full, recs_ev, broadcast=True)
                    elif et in ("session_dormant", "session_woken"):
                        if use_bin:
                            ev_payload = dict(ev)
                            ev_payload.setdefault("session", full)
                            if et == "session_dormant":
                                ev_payload.setdefault("reason", "host_or_daemon_restart")
                            apc_ev = encode_apc_event(apc_nonce, ev_payload)
                            _send_bin(FTYPE_TERM_APC_EVENT, local_seq, apc_ev, is_control_meta=True)
                    elif et == "exit":
                        ACTIVITY.sync_pty_records(node_ip, full, [], broadcast=True)
                        _prune_upload_usage(skey, full)

                try:
                    if not resumed_from_buf and since_seq == 0 and use_bin:
                        _send_pty_snapshot_once()
                    if stop.is_set():
                        return
                    from kore.backends import native_pty as _npty  # noqa: PLC0415
                    rt_dir = _canonical_pty_runtime_dir()
                    if hasattr(_npty, "in_process_tap"):
                        inproc_tap = _call_supported(
                            _npty.in_process_tap,
                            full,
                            since_seq=effective_since,
                            runtime_dir=rt_dir,
                            on_event=_on_pty_event,
                        )
                    else:
                        tap_kw: dict = {"runtime_dir": rt_dir}
                        sig_t = inspect.signature(_npty.NativePtyTap.__init__).parameters
                        if "since_seq" in sig_t:
                            tap_kw["since_seq"] = effective_since
                        if "on_event" in sig_t:
                            tap_kw["on_event"] = _on_pty_event
                        inproc_tap = _npty.NativePtyTap(full, **tap_kw)
                    with subs_mu:
                        if sub_rec is not None:
                            if subs.get(sid) is not sub_rec or stop.is_set():
                                return
                            sub_rec["inproc_tap"] = inproc_tap
                        elif stop.is_set():
                            return
                    res = inproc_tap.start()
                    if stop.is_set():
                        return
                    if res.get("ok"):
                        if snap_seq_captured > 0:
                            _drain_inproc_up_to(snap_seq_captured)
                        had_gap = False
                        if res.get("seq_gap"):
                            had_gap = True
                            g = res["seq_gap"] if isinstance(res["seq_gap"], dict) else {}
                            if not _emit_seq_gap(int(g.get("base_seq") or 0), int(g.get("requested_seq") or since_seq)):
                                return
                            if use_bin:
                                _send_pty_snapshot_once()
                        elif use_bin and since_seq > 0 and not resumed_from_buf:
                            # Authoritative PtyDaemon resume succeeded with zero gap
                            cur_cols = int(res.get("cols") or cur_cols)
                            cur_rows = int(res.get("rows") or cur_rows)
                            head_s = max(local_seq, int(res.get("seq") or res.get("last_seq") or since_seq))
                            ack = json.dumps({
                                "resumed": True,
                                "replayed_from": since_seq,
                                "cols": cur_cols,
                                "rows": cur_rows,
                            }, separators=(",", ":")).encode("utf-8")
                            if not _send_bin(FTYPE_TERM_RESUME_ACK, head_s, ack, is_control_meta=True):
                                return
                        if not _emit_geom(int(res.get("cols") or cur_cols), int(res.get("rows") or cur_rows), initial=True):
                            return
                        # Emit post-snapshot delta seamlessly:
                        # - Reconnect (since_seq > 0, no gap): emit PtyDaemon replayed delta
                        # - Fresh attach with snapshot (snap_seq_known, incl. seq == 0 on brand-new PTY!):
                        #   emit exact delta produced between snapshot(T1) and tap.start(T2) (ZERO byte loss!)
                        # - Fresh attach without snapshot: emit full initial paint
                        paint_b = bytes(res.get("paint") or b"")
                        if paint_b and (
                            (since_seq > 0 and not had_gap)
                            or not snapshot_sent
                            or (snapshot_sent and snap_seq_known and not had_gap)
                        ):
                            if not _emit_data(paint_b, seq_hint=res.get("seq") or None):
                                return
                        while not stop.is_set():
                            if resume_ev is not None and resume_ev.is_set():
                                resume_ev.clear()
                            if not _maybe_emit_recovery_paint(for_inproc=True):
                                break
                            got = inproc_tap.pull(0.3)
                            did_drop_snap = False
                            if got.get("seq_gap"):
                                g = got["seq_gap"] if isinstance(got["seq_gap"], dict) else {}
                                if not _emit_seq_gap(int(g.get("base_seq") or 0), int(g.get("requested_seq") or since_seq)):
                                    break
                                if use_bin:
                                    _send_pty_snapshot_once()
                            elif int(got.get("dropped") or 0) > 0:
                                if not _emit_seq_gap(local_seq, local_seq, reason="inproc_ring_dropped"):
                                    break
                                if use_bin:
                                    did_drop_snap = _send_pty_snapshot_once()
                                else:
                                    s_drop = _fetch_pty_snapshot()
                                    if s_drop is not None:
                                        vp_b64 = s_drop.get("viewport_b64") or ""
                                        vp_b = base64.b64decode(vp_b64) if vp_b64 else str(s_drop.get("viewport") or "").encode("utf-8")
                                        s_seq = int(s_drop.get("seq") or s_drop.get("last_seq") or 0)
                                        did_drop_snap = _emit_data(b"\x1b[H\x1b[2J" + vp_b, seq_hint=s_seq or None, is_snapshot=True)
                            if got.get("geom"):
                                c_s, _, r_s = str(got["geom"]).partition("x")
                                if c_s.isdigit() and r_s.isdigit():
                                    if not _emit_geom(int(c_s), int(r_s), initial=False):
                                        break
                            data = got.get("bytes") or b""
                            if data and not did_drop_snap:
                                if not _emit_data(data, seq_hint=got.get("seq")):
                                    break
                            if got.get("dead"):
                                msg_dead = str(got["dead"])
                                low_dead = msg_dead.lower()
                                _log_tap_end(node_ip, name, msg_dead)
                                if "daemon_reloading" in low_dead or "session_dormant" in low_dead:
                                    # Immortal PTY: daemon reload / dormant transition is NOT a
                                    # child exit — preserve tunnels, staged uploads and parties.
                                    if use_bin:
                                        ev_type = (
                                            "daemon_reloading"
                                            if "daemon_reloading" in low_dead
                                            else "session_dormant"
                                        )
                                        apc_d = encode_apc_event(apc_nonce, {
                                            "type": ev_type,
                                            "session": full,
                                            "reason": msg_dead,
                                        })
                                        _send_bin(FTYPE_TERM_APC_EVENT, local_seq, apc_d, is_control_meta=True)
                                    break
                                ACTIVITY.sync_pty_records(node_ip, full, [], broadcast=True)
                                _orphan_session_tunnels(skey, full)
                                _prune_upload_usage(skey, full)
                                if use_bin:
                                    apc = encode_apc_event(apc_nonce, {"type": "child_exited", "reason": msg_dead})
                                    _send_bin(FTYPE_TERM_APC_EVENT, local_seq, apc, is_control_meta=True)
                                send_json({"t": "err", "id": sid, "error": msg_dead}, priority=PRIO_CRITICAL)
                                break
                        return
                except Exception:  # noqa: BLE001 - fall back to tap_spawn
                    if inproc_tap is not None:
                        try:
                            inproc_tap.close()
                        except Exception:  # noqa: BLE001
                            pass
                        inproc_tap = None

            # Fast path 2: Reverse-connected remote agent over /ws/agent (REX-23)
            if is_reverse and hub is not None:
                if is_native_pty and not resumed_from_buf and since_seq == 0 and use_bin:
                    _send_pty_snapshot_once()
                    if stop.is_set():
                        return
                tap_iter = _call_supported(
                    hub.open_tap,
                    node_ip,
                    full,
                    since_seq=effective_since,
                    window=window,
                    pane=pane,
                    stop_ev=stop,
                )
                had_gap_rev = False
                acked_rev = False
                for kind_s, seq_n, payload_s in tap_iter:
                    if stop.is_set():
                        break
                    if not _maybe_emit_recovery_paint(for_inproc=False):
                        break
                    if kind_s == "h":
                        continue
                    if kind_s == "o":
                        raw_b = base64.b64decode(payload_s) if payload_s else b""
                        if not _emit_data(raw_b, seq_hint=seq_n or None):
                            break
                    elif kind_s in ("r", "g"):
                        c_s, _, r_s = payload_s.partition("x")
                        if c_s.isdigit() and r_s.isdigit():
                            if (
                                kind_s == "r"
                                and use_bin
                                and since_seq > 0
                                and not resumed_from_buf
                                and not had_gap_rev
                                and not acked_rev
                            ):
                                # Only acknowledge resume when remote session is actually native-pty
                                # (or carried a real nonzero PtyDaemon sequence); remote tmux must get SEQ_GAP.
                                if rt_is_pty is not False and (is_native_pty or seq_n > 0):
                                    acked_rev = True
                                    ack_rev = json.dumps({
                                        "resumed": True,
                                        "replayed_from": since_seq,
                                        "cols": int(c_s),
                                        "rows": int(r_s),
                                    }, separators=(",", ":")).encode("utf-8")
                                    if not _send_bin(FTYPE_TERM_RESUME_ACK, max(local_seq, seq_n or since_seq), ack_rev, is_control_meta=True):
                                        break
                                else:
                                    had_gap_rev = True
                                    if not _emit_seq_gap(0, since_seq, reason="tmux_full_repaint"):
                                        break
                            if not _emit_geom(int(c_s), int(r_s), initial=(kind_s == "r")):
                                break
                    elif kind_s in ("s", "q"):
                        had_gap_rev = True
                        base_s = 0
                        req_s = since_seq
                        try:
                            if payload_s.startswith("{"):
                                gap_obj = json.loads(payload_s)
                                base_s = int(gap_obj.get("base_seq") or 0)
                                req_s = int(gap_obj.get("requested_seq") or since_seq)
                            else:
                                b_part, _, r_part = payload_s.partition(":")
                                base_s = int(b_part or 0)
                                req_s = int(r_part or since_seq)
                        except (ValueError, TypeError):
                            pass
                        if not _emit_seq_gap(base_s, req_s):
                            break
                    elif kind_s in ("v", "m", "c", "meta", "a"):
                        try:
                            ev_obj = json.loads(payload_s) if payload_s else {}
                        except (ValueError, TypeError):
                            ev_obj = {}
                        if isinstance(ev_obj, dict):
                            if not _emit_pty_event_apc(ev_obj):
                                break
                    elif kind_s == "e":
                        _log_tap_end(node_ip, name, payload_s)
                        low_e = payload_s.lower()
                        if "daemon_reloading" in low_e or "session_dormant" in low_e:
                            if use_bin:
                                ev_type = (
                                    "daemon_reloading"
                                    if "daemon_reloading" in low_e
                                    else "session_dormant"
                                )
                                apc_e = encode_apc_event(apc_nonce, {
                                    "type": ev_type,
                                    "session": full,
                                    "reason": payload_s,
                                })
                                _send_bin(FTYPE_TERM_APC_EVENT, local_seq, apc_e, is_control_meta=True)
                            break
                        _orphan_session_tunnels(skey, full)
                        _prune_upload_usage(skey, full)
                        send_json({"t": "err", "id": sid, "error": payload_s}, priority=PRIO_CRITICAL)
                        break
                return

            # Standard path: koreops.tap_spawn child (tmux / non-reverse remote).
            # NO blocking `read_verb` prime beforehand -> eliminates double initial paint AND cuts
            # attach latency dramatically so 5s/12s attach watchdogs never falsely degrade to SSE!
            if is_native_pty and not resumed_from_buf and since_seq == 0 and use_bin:
                _send_pty_snapshot_once()
                if stop.is_set():
                    return
            child = koreops.tap_spawn(
                node_ip, name, window=window, pane=pane, who=self._who(), since_seq=since_seq,
            )
            with subs_mu:
                if sub_rec is not None:
                    if subs.get(sid) is not sub_rec or stop.is_set():
                        return
                    sub_rec["child"] = child
                elif sid in subs:
                    subs[sid]["child"] = child
                else:
                    return
            for raw in child.stdout:
                if stop.is_set():
                    break
                if not _maybe_emit_recovery_paint(for_inproc=False):
                    break
                kind, _, rest = raw.rstrip(b"\r\n").partition(b" ")
                if kind == b"o":
                    try:
                        raw_b = base64.b64decode(rest)
                    except Exception:  # noqa: BLE001
                        raw_b = b""
                    if not _emit_data(raw_b):
                        break
                elif kind == b"s":
                    seq_b, _, b64_b = rest.partition(b" ")
                    try:
                        seq_val = int(seq_b)
                    except ValueError:
                        seq_val = None
                    try:
                        raw_b = base64.b64decode(b64_b)
                    except Exception:  # noqa: BLE001
                        raw_b = b""
                    if not _emit_data(raw_b, seq_hint=seq_val):
                        break
                elif kind == b"q":
                    b_s, _, r_s = rest.decode("ascii", "replace").partition(":")
                    try:
                        _emit_seq_gap(int(b_s or 0), int(r_s or since_seq))
                    except ValueError:
                        pass
                elif kind in (b"r", b"g"):
                    cols, _, rows = rest.partition(b"x")
                    try:
                        c_i, r_i = int(cols), int(rows)
                    except ValueError:
                        continue
                    if not _emit_geom(c_i, r_i, initial=(kind == b"r")):
                        break
                elif kind == b"h":
                    continue
                elif kind in (b"v", b"m", b"c", b"meta", b"a"):
                    try:
                        ev_obj = json.loads(rest.decode("utf-8", "replace")) if rest else {}
                    except (ValueError, TypeError):
                        ev_obj = {}
                    if isinstance(ev_obj, dict):
                        if not _emit_pty_event_apc(ev_obj):
                            break
                elif kind == b"e":
                    err_txt = rest.decode("utf8", "replace")
                    _log_tap_end(node_ip, name, err_txt)
                    low_err = err_txt.lower()
                    if "daemon_reloading" in low_err or "session_dormant" in low_err:
                        if use_bin:
                            ev_type = (
                                "daemon_reloading"
                                if "daemon_reloading" in low_err
                                else "session_dormant"
                            )
                            apc_e = encode_apc_event(apc_nonce, {
                                "type": ev_type,
                                "session": full,
                                "reason": err_txt,
                            })
                            _send_bin(FTYPE_TERM_APC_EVENT, local_seq, apc_e, is_control_meta=True)
                        break
                    _orphan_session_tunnels(skey, full)
                    _prune_upload_usage(skey, full)
                    if use_bin:
                        apc = encode_apc_event(apc_nonce, {"type": "child_exited", "reason": err_txt})
                        _send_bin(FTYPE_TERM_APC_EVENT, local_seq, apc, is_control_meta=True)
                    send_json({"t": "err", "id": sid, "error": err_txt}, priority=PRIO_CRITICAL)
                    break
            else:
                if not stop.is_set():
                    _log_tap_end(node_ip, name, f"tap 子进程 stdout 到头，没有 e 行（rc={child.poll()}）")
        except (OSError, ValueError):
            pass
        except Exception as exc:                 # noqa: BLE001 - one sub's fault, say it
            sys.stderr.write("[workbench] ws sub error\n" + traceback.format_exc())
            try:
                send_json({"t": "err", "id": sid, "error": f"{type(exc).__name__}: {exc}"}, priority=PRIO_CRITICAL)
            except Exception:                    # noqa: BLE001
                pass
        finally:
            if inproc_tap is not None:
                try:
                    inproc_tap.close()
                except Exception:  # noqa: BLE001
                    pass
            self._ws_kill_child(child)
            was_replaced = bool(sub_rec.get("replaced")) if isinstance(sub_rec, dict) else False
            removed = False
            was_inproc = inproc
            with subs_mu:
                if sub_rec is not None:
                    if subs.get(sid) is sub_rec:
                        subs.pop(sid, None)
                        removed = True
                        if sub_num_map is not None and sub_rec.get("sub_num") and sub_num_map.get(int(sub_rec["sub_num"])) == sid:
                            sub_num_map.pop(int(sub_rec["sub_num"]), None)
                else:
                    rec = subs.pop(sid, None)
                    if rec is not None:
                        removed = True
                        was_inproc = bool(rec.get("inproc", inproc))
                        if sub_num_map is not None and rec.get("sub_num"):
                            sub_num_map.pop(int(rec["sub_num"]), None)
            if callable(release_slot) and isinstance(sub_rec, dict):
                release_slot(sub_rec)
            elif removed:
                with _stream_mu:
                    if was_inproc:
                        _inproc_streams_open = max(0, _inproc_streams_open - 1)
                    else:
                        _streams_open = max(0, _streams_open - 1)
            if outbox is not None and not was_replaced:
                outbox.remove_sub(sid, purge=stop.is_set())
            if not was_replaced:
                try:
                    send_json({"t": "end", "id": sid}, priority=PRIO_CRITICAL)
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
        safe_b64 = base64.urlsafe_b64encode(origin.encode("utf-8")).decode("ascii").rstrip("=")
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

        # REX-28 Remote `_wview` proxy: if the target host is a reverse-connected remote node,
        # proxy the HTTP request through `ReverseAgentHub.open_tcp_tunnel(...)`.
        code = 200
        ct = "application/octet-stream"
        body = b""
        proxied_remote = False
        hub = _get_reverse_hub()
        if hub is not None and _IP_RE.match(host) and hub.has_node(host):
            pol_wv = koreops.policy()
            allowed_wv = pol_wv.get("nodes") or []
            if (
                not pol_wv.get("enabled", True)
                or host in (pol_wv.get("deny_nodes") or [])
                or ("*" not in allowed_wv and host not in allowed_wv)
            ):
                self._wview_err(403, "blocked", f"不允许访问这个节点（{host} 受 allowlist 限制）")
                return
            sp_o = urlsplit(origin)
            try:
                t_port = int(sp_o.port or (443 if sp_o.scheme == "https" else 80))
            except ValueError:
                self._wview_err(400, "bad", "目标端口超出有效范围")
                return
            if not (1 <= t_port <= 65535):
                self._wview_err(400, "bad", "目标端口超出有效范围")
                return
            req_path = "/" + tail + (("?" + query) if query else "")
            if any(c in req_path for c in ("\r", "\n", "\x00")):
                self._wview_err(400, "bad", "地址包含非法换行或控制字符")
                return
            stream = None
            try:
                stream = hub.open_tcp_tunnel(host, "127.0.0.1", t_port, timeout=10.0)
                raw_req = (
                    f"GET {req_path} HTTP/1.1\r\n"
                    f"Host: 127.0.0.1:{t_port}\r\n"
                    f"Connection: close\r\n"
                    f"Accept-Encoding: identity\r\n\r\n"
                ).encode("utf-8")
                stream.sendall(raw_req)
                buf = bytearray()
                while len(buf) < WVIEW_MAX + 65536:
                    chunk = stream.recv(65536)
                    if not chunk:
                        break
                    buf.extend(chunk)
                head_b, _, body_b = bytes(buf).partition(b"\r\n\r\n")
                head_lines = head_b.decode("latin-1", "replace").split("\r\n")
                if head_lines and len(head_lines[0].split(" ", 2)) >= 2:
                    code = int(head_lines[0].split(" ", 2)[1])
                    ct = "application/octet-stream"
                    is_chunked = False
                    for hln in head_lines[1:]:
                        hk, _, hv = hln.partition(":")
                        lk = hk.strip().lower()
                        if lk == "content-type":
                            ct = hv.strip()
                        elif lk == "transfer-encoding" and "chunked" in hv.lower():
                            is_chunked = True
                    if is_chunked:
                        body = _decode_chunked_http(body_b, max_bytes=WVIEW_MAX)
                    else:
                        body = body_b[:WVIEW_MAX]
                    proxied_remote = True
            except Exception:  # noqa: BLE001 - fall through to direct HTTP fetch
                proxied_remote = False
            finally:
                if stream is not None:
                    try:
                        stream.close()
                    except Exception:  # noqa: BLE001
                        pass

        if not proxied_remote:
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
            prefix = f"/api/kore/wview/{ticket}/{safe_b64}/"
            # root-relative src/href/action="/x" -> proxy prefix (not protocol-relative //host)
            # Rewrite BEFORE injecting <base href="..."> so the injected base href is not rewritten twice.
            html = re.sub(r'((?:src|href|action)\s*=\s*["\'])/(?!/)', lambda mo: mo.group(1) + prefix, html, flags=re.I)
            base = f'<base href="{prefix}">'
            html = (re.sub(r"(<head[^>]*>)", lambda mo: mo.group(1) + base, html, count=1, flags=re.I)
                    if re.search(r"<head[^>]*>", html, re.I) else base + html)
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

    def _check_host_guard(self, *, allow_empty_http10_health: bool = False) -> bool:
        """REX-24 DNS-Rebinding Host header check."""
        host_hdr = self.headers.get("Host", "")
        is_http11 = str(getattr(self, "request_version", "HTTP/1.1") or "HTTP/1.1").upper() != "HTTP/1.0"
        require_host = is_http11 or (not allow_empty_http10_health)
        if not _host_header_allowed(host_hdr, require_host=require_host):
            self._json(403, {"ok": False, "error": f"forbidden: Host header rejected ({host_hdr!r})"})
            return False
        return True

    def _internal_reverse_agent(self, path: str, query: str, raw: bytes = b"") -> None:
        """Loopback-only internal RPC/tap proxy for koreops child processes to reach ReverseAgentHub.

        Endpoint: `/_internal/reverse-agent/<node_ip>/<op>` (`exec`, `runtime`, `ping`, `ports`, `tap`).
        Strictly restricted to loopback (`127.0.0.1` / `::1`) AND authenticated by `KORE_AGENT_TOKEN`.
        """
        peer = str(self.client_address[0] if self.client_address else "")
        if peer not in ("127.0.0.1", "::1"):
            self._json(403, {"ok": False, "error": "forbidden: internal reverse-agent proxy is loopback-only"})
            return
        if not KORE_AGENT_TOKEN:
            self._json(503, {"ok": False, "error": "reverse proxy disabled: KORE_AGENT_TOKEN unset"})
            return
        hdr = self.headers.get("Authorization", "")
        if not (hdr.startswith("Bearer ") and _ct_eq(hdr[7:].strip(), KORE_AGENT_TOKEN)):
            self._json(401, {"ok": False, "error": "unauthorized: agent token required"})
            return

        rest = path[len("/_internal/reverse-agent/"):].strip("/")
        parts = rest.split("/", 1)
        if len(parts) != 2:
            self._json(400, {"ok": False, "error": "expected /_internal/reverse-agent/<node_ip>/<op>"})
            return
        node_ip, op = parts[0].strip(), parts[1].strip().lower()
        if not _IP_RE.match(node_ip) or op not in ("exec", "runtime", "ping", "ports", "tap"):
            self._json(400, {"ok": False, "error": f"bad node_ip or op: {node_ip!r} / {op!r}"})
            return

        hub = _get_reverse_hub()
        if hub is None or not hub.has_node(node_ip):
            self._json(502, {"ok": False, "error": f"reverse agent {node_ip} is not connected"})
            return

        if op == "ping":
            self._json(200, {"ok": True, "node_ip": node_ip, "reverse": True})
            return

        if op == "tap":
            q = parse_qs(query or "")
            one = lambda k, d="": (q.get(k) or [d])[0]  # noqa: E731
            sess = one("session", "").strip()
            if not sess:
                self._json(400, {"ok": False, "error": "session required"})
                return
            since_s = _qint(one("since_seq", "0"), 0, 0, 1 << 50)
            win = _qint(one("window"), -1, 0, 999) if one("window") != "" else None
            pane = _qint(one("pane"), -1, 0, 999) if one("pane") != "" else None
            self.close_connection = True
            try:
                self.send_response(200)
                self.send_header("Content-Type", "text/plain; charset=utf-8")
                self.send_header("Cache-Control", "no-store")
                self.send_header("Connection", "close")
                self.end_headers()
            except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError, OSError):
                return
            stop_ev = threading.Event()
            try:
                tap_iter = _call_supported(
                    hub.open_tap,
                    node_ip,
                    sess,
                    since_seq=since_s,
                    window=win,
                    pane=pane,
                    stop_ev=stop_ev,
                )
                for kind_s, seq_n, payload_s in tap_iter:
                    if kind_s == "o" and seq_n:
                        line = f"s {int(seq_n)} {payload_s}\n"
                    elif kind_s in ("q", "s"):
                        base_s = 0
                        req_s = since_s
                        try:
                            if payload_s and payload_s.startswith("{"):
                                gap_obj = json.loads(payload_s)
                                base_s = int(gap_obj.get("base_seq") or 0)
                                req_s = int(gap_obj.get("requested_seq") or since_s)
                            elif payload_s and ":" in payload_s:
                                b_part, _, r_part = payload_s.partition(":")
                                base_s = int(b_part or 0)
                                req_s = int(r_part or since_s)
                        except (ValueError, TypeError):
                            pass
                        line = f"q {base_s}:{req_s}\n"
                    else:
                        line = f"{kind_s} {payload_s}\n" if payload_s else f"{kind_s}\n"
                    self.wfile.write(line.encode("utf-8"))
                    self.wfile.flush()
                    if kind_s == "e":
                        break
            except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError, OSError):
                stop_ev.set()
            return

        body: dict = {}
        if raw:
            try:
                parsed = json.loads(raw.decode("utf-8"))
                if isinstance(parsed, dict):
                    body = parsed
            except (UnicodeDecodeError, json.JSONDecodeError) as exc:
                self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
                return

        if op == "ports":
            try:
                res = hub.rpc(node_ip, "ports", body, timeout=15.0)
                self._json(200, res if isinstance(res, dict) else {"ok": False, "error": "invalid ports response"})
            except Exception as exc:  # noqa: BLE001
                self._json(502, {"ok": False, "error": f"reverse ports rpc failed: {exc}"})
            return

        rpc_timeout = max(5.0, min(300.0, float(body.get("timeout") or 30.0) + 15.0))
        try:
            res = hub.rpc(node_ip, op, body, timeout=rpc_timeout)
            self._json(200, res if isinstance(res, dict) else {"ok": False, "error": f"invalid {op} response"})
        except Exception as exc:  # noqa: BLE001
            self._json(502, {"ok": False, "error": f"reverse {op} rpc failed: {exc}"})

    def do_GET(self) -> None:  # noqa: N802
        parts = urlsplit(self.path)
        path = parts.path
        try:
            if not self._check_host_guard(allow_empty_http10_health=(path == "/api/health")):
                return
            if path.startswith("/_internal/reverse-agent/"):
                self._internal_reverse_agent(path, parts.query)
                return
            # Liveness stays open so `service.sh status` needs no secret.
            if path == "/api/health":
                self._send(200, b'{"ok":true}', "application/json")
                return
            if path == "/llms.txt":
                txt = help_schema_mod.render_llms_txt(version=KORE_VERSION, protocol_version=PROTOCOL_VERSION)
                self._send(200, txt.encode("utf-8"), "text/plain; charset=utf-8")
                return
            if path == "/ws/agent":
                # Reverse-connected client agent WS: uses KORE_AGENT_TOKEN, never WB_TOKEN.
                self._ws_agent_serve()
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
            if path in ("/ws", "/ws/control", "/ws/data"):
                # Multiplexed or split control/data WebSocket transport (v3 + v2 backward-compat).
                ch = "control" if path == "/ws/control" else ("data" if path == "/ws/data" else "mux")
                self._ws_serve(parts.query, channel=ch)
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
        except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
            self.close_connection = True
        except Exception:  # noqa: BLE001 - report the fault instead of dropping the connection
            self._fault()

    # ----------------------------------------------------------------- POST

    def _who(self) -> str:
        return f"wb:{self.client_address[0]}"

    def do_PUT(self) -> None:  # noqa: N802
        path = urlsplit(self.path).path
        body_cap = _TAR_POST_MAX_BYTES if path == "/api/kore/fs/tar" else MAX_BODY
        raw = self._read_body(max_bytes=body_cap)
        try:
            if not self._check_host_guard():
                return
            if len(raw) > body_cap:
                self._json(413, {"ok": False, "error": f"body over {body_cap}B"})
                return
            if not self._bearer_ok():
                self._json(401, {"ok": False,
                                 "error": "unauthorized: writes require an "
                                          "Authorization: Bearer header, not ?token="})
                return
            if path == "/api/kore/layout":
                self._layout_endpoint(raw)
                return
            self._json(404, {"ok": False, "error": f"no PUT endpoint {path!r}"})
        except koreops.KoreOpsError as exc:
            self._json(403, {"ok": False, "refused": str(exc)})
        except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
            self.close_connection = True
        except Exception:  # noqa: BLE001
            self._fault()

    def do_DELETE(self) -> None:  # noqa: N802
        parts = urlsplit(self.path)
        path = parts.path
        body_cap = _TAR_POST_MAX_BYTES if path == "/api/kore/fs/tar" else MAX_BODY
        raw = self._read_body(max_bytes=body_cap)
        try:
            if not self._check_host_guard():
                return
            if len(raw) > body_cap:
                self._json(413, {"ok": False, "error": f"body over {body_cap}B"})
                return
            if not self._bearer_ok():
                self._json(401, {"ok": False,
                                 "error": "unauthorized: writes require an "
                                          "Authorization: Bearer header, not ?token="})
                return
            if path == "/api/kore/hosts":
                self._hosts_delete_endpoint(parts.query, raw)
                return
            self._json(404, {"ok": False, "error": f"no DELETE endpoint {path!r}"})
        except koreops.KoreOpsError as exc:
            self._json(403, {"ok": False, "refused": str(exc)})
        except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
            self.close_connection = True
        except Exception:  # noqa: BLE001
            self._fault()

    def do_POST(self) -> None:  # noqa: N802
        parts = urlsplit(self.path)
        path = parts.path
        ctype_hdr = (self.headers.get("Content-Type") or "").lower()
        # Stream binary `/api/kore/upload` directly from self.rfile (bypasses 16 MiB MAX_BODY RAM buffer!)
        if path == "/api/kore/upload" and "application/json" not in ctype_hdr:
            try:
                if not self._check_host_guard():
                    self.close_connection = True
                    return
                if not self._bearer_ok():
                    self.close_connection = True
                    self._json(401, {"ok": False,
                                     "error": "unauthorized: writes require an "
                                              "Authorization: Bearer header, not ?token="})
                    return
                self._upload_stream_endpoint()
            except koreops.KoreOpsError as exc:
                self.close_connection = True
                self._json(403, {"ok": False, "refused": str(exc)})
            except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
                self.close_connection = True
            except Exception:  # noqa: BLE001
                self.close_connection = True
                self._fault()
            return
        body_cap = _TAR_POST_MAX_BYTES if path == "/api/kore/fs/tar" else MAX_BODY
        raw = self._read_body(max_bytes=body_cap)
        try:
            if not self._check_host_guard():
                return
            if len(raw) > body_cap:
                self._json(413, {"ok": False, "error": f"body over {body_cap}B"})
                return
            if path.startswith("/_internal/reverse-agent/"):
                self._internal_reverse_agent(path, parts.query, raw)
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
            # Read-only polymorphic target resolver (wb_read: accepts Bearer header or ?token=)
            if path == "/api/kore/resolve":
                if not self._authorized(parts.query):
                    self._json(401, {"ok": False, "error": "unauthorized"})
                    return
                self._resolve_endpoint(raw)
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
            if path == "/api/kore/session/title":
                # Persist custom user label or future LLM-generated session title (Bearer-only).
                self._session_title_endpoint(raw)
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
            if path == "/api/kore/fs/tar":
                self._fs_tar_post_endpoint(parts.query, raw)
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
            if path == "/api/kore/layout":
                self._layout_endpoint(raw)
                return
            if path == "/api/kore/layout/op":
                self._layout_op_endpoint(raw)
                return
            if path == "/api/kore/hosts":
                self._hosts_post_endpoint(raw)
                return
            if path == "/api/kore/client/perform":
                self._client_perform_endpoint(raw)
                return
            if path == "/api/kore/upload":
                self._upload_endpoint(raw)
                return
            if path == "/api/kore/tunnels":
                self._tunnels_endpoint(raw)
                return
            if path == "/api/kore/undo-close":
                self._undo_close_endpoint(raw)
                return
            if path == "/api/kore/activity":
                self._activity_endpoint(raw)
                return
            if path == "/api/kore/ui-prompt":
                self._ui_prompt_endpoint(raw)
                return
            if path == "/api/kore/open-url":
                self._open_url_endpoint(raw)
                return
            if path == "/api/kore/audio":
                self._audio_endpoint(raw)
                return
            if path == "/api/kore/host/pause":
                self._host_pause_endpoint(raw)
                return
            if path == "/api/kore/wake":
                self._wake_endpoint(raw)
                return
            if path == "/api/kore/daemon/reload":
                self._daemon_reload_endpoint(raw)
                return
            if path == "/api/kore/ssh-agent":
                self._ssh_agent_endpoint(raw)
                return
            if path == "/api/kore/telemetry":
                self._telemetry_endpoint(raw)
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

            raw_node_ip = str(body.get("node_ip") or "").strip()
            raw_name = str(body.get("name") or "").strip()
            node_ip, name = raw_node_ip, raw_name
            auto_named = False
            if verb == "start":
                if not node_ip:
                    try:
                        node_ip = str(state_mod.bridge()._local_node_ip() or "")
                    except Exception:  # noqa: BLE001
                        node_ip = ""
                if not name:
                    name = koreops.mint_session_name()
                    auto_named = True
                if not str(body.get("cwd") or "").strip():
                    body = {**body, "cwd": "~"}

            got_confirm = str(body.get("confirm") or "")
            want = f"{verb}:{node_ip}:{koreops.full_name(name) if name else ''}"
            if verb == "start" and auto_named:
                prefix_s = getattr(state_mod.bridge(), "TMUX_PREFIX", "kore-")
                ok_confirms = {
                    "",
                    "start::",
                    f"start:{raw_node_ip}:",
                    f"start:{node_ip}:",
                    f"start:{raw_node_ip}:{prefix_s}",
                    f"start:{node_ip}:{prefix_s}",
                    want,
                }
                if got_confirm not in ok_confirms:
                    self._json(400, {"ok": False, "error": f"confirm must equal {want!r}",
                                     "hint": "a write has to name its own target"})
                    return
            elif got_confirm != want:
                self._json(400, {"ok": False, "error": f"confirm must equal {want!r}",
                                 "hint": "a write has to name its own target"})
                return
            params = {k: v for k, v in body.items()
                      if k in ("cwd", "role", "command", "message", "key", "wait", "timeout",
                               "provider", "runtime", "view", "resume_id", "ephemeral",
                               # Custom harness / profile / mode launch parameters
                               "binary", "extra_args", "env", "model", "effort", "service_tier",
                               "permission_mode", "runtime_mode", "interaction_mode",
                               "sandbox", "profile_id",
                               # ROUND8: the keystroke batch, as hex codepoints. Checked
                               # by koreops HEX_RE / max_input_codepoints, not here — this
                               # whitelist decides what MAY be named, never what is valid.
                               "hex",
                               "echo",
                               "submit", "client_seq", "client_id",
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
                try:
                    cseq_val = (
                        _parse_strict_int(params["client_seq"], 0, field="client_seq")
                        if params.get("client_seq") is not None
                        else None
                    )
                except ValueError as exc:
                    self._json(400, {"ok": False, "error": str(exc)})
                    return
                res = koreops.input_keys(node_ip, name, who=self._who(),
                                       hex_keys=str(params.get("hex") or ""),
                                       echo=bool(params.get("echo", True)),
                                       window=params.get("window"), pane=params.get("pane"),
                                       submit=bool(params.get("submit", False)),
                                       client_id=str(params.get("client_id") or ""),
                                       client_seq=cseq_val)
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
            if verb == "start":
                params = _resolve_start_profile_defaults(params)
                if auto_named:
                    if not str(params.get("runtime") or "").strip():
                        params["runtime"] = "native-pty"
                    if not str(params.get("provider") or "").strip():
                        params["provider"] = "shell"
                if (
                    str(params.get("runtime") or "").strip().lower() == "structured"
                    and str(params.get("provider") or "").strip().lower() == "shell"
                ):
                    self._json(
                        400,
                        {"ok": False, "error": "structured runtime is not supported for shell; use native-pty or tmux"},
                    )
                    return
            wait_ready = bool(body.get("wait_ready", False)) if verb in ("start", "stop", "adopt") else False
            default_wait_to = 5.0 if verb == "start" else 10.0
            wait_ready_timeout_s = default_wait_to
            if wait_ready:
                try:
                    wait_ready_timeout_s = max(
                        0.1,
                        min(30.0, _parse_finite_float(body.get("wait_ready_timeout_s"), default_wait_to, field="wait_ready_timeout_s")),
                    )
                except (TypeError, ValueError):
                    wait_ready_timeout_s = default_wait_to
            job_res = koreops.submit(verb, node_ip, name, who=self._who(), **params)
            status_code = 202
            if wait_ready and isinstance(job_res, dict) and job_res.get("id"):
                jid = str(job_res["id"])
                deadline = time.monotonic() + wait_ready_timeout_s
                while time.monotonic() < deadline:
                    cur_j = koreops.job(jid)
                    if cur_j is None:
                        break
                    if cur_j.get("state") in ("done", "failed"):
                        job_res = {**job_res, **cur_j}
                        break
                    time.sleep(0.04)
            if verb == "start" and isinstance(job_res, dict):
                eff_nip = str(job_res.get("node_ip") or node_ip)
                eff_full = str(job_res.get("name") or (koreops.full_name(name) if name else ""))
                eff_runtime = str(params.get("runtime") or ("native-pty" if auto_named else "tmux"))
                eff_provider = str(params.get("provider") or ("shell" if auto_named else "claude"))
                eff_cwd = str(params.get("cwd") or "~")

                res_inner = job_res.get("result") if isinstance(job_res.get("result"), dict) else {}
                sess_inner = res_inner.get("session") if isinstance(res_inner.get("session"), dict) else {}
                skey = f"{eff_nip}/{eff_full}" if (eff_nip and eff_full) else ""
                session_id = str(
                    sess_inner.get("entity_id")
                    or sess_inner.get("session_id")
                    or res_inner.get("entity_id")
                    or res_inner.get("session_id")
                    or job_res.get("session_id")
                    or job_res.get("entity_id")
                    or ""
                )
                block_id = str(
                    sess_inner.get("block_id")
                    or res_inner.get("block_id")
                    or job_res.get("block_id")
                    or ""
                )
                if (not session_id or not block_id) and eff_full:
                    try:
                        local_ip = str(state_mod.bridge()._local_node_ip() or "")
                        if eff_nip == local_ip and eff_runtime == "native-pty":
                            pinfo = _local_pty_session_info(eff_full)
                            if isinstance(pinfo, dict):
                                session_id = session_id or str(pinfo.get("entity_id") or "")
                                block_id = block_id or str(pinfo.get("block_id") or "")
                    except Exception:  # noqa: BLE001
                        pass
                if (not session_id or not block_id) and skey:
                    try:
                        ereg = _get_entity_registry()
                        session_id = session_id or str(ereg.key_to_id("session", skey) or "")
                        block_id = block_id or str(
                            ereg.key_to_id("block", f"{skey}/0")
                            or ereg.key_to_id("block", skey)
                            or ""
                        )
                    except Exception:  # noqa: BLE001
                        pass

                job_res = {
                    **job_res,
                    "node_ip": eff_nip,
                    "name": eff_full,
                    "short_name": name,
                    "session_key": skey,
                    "session_id": session_id,
                    "entity_id": session_id,
                    "block_id": block_id,
                    "cwd": eff_cwd,
                    "runtime": eff_runtime,
                    "provider": eff_provider,
                }
                if wait_ready:
                    if job_res.get("state") == "failed" or job_res.get("ok") is False:
                        status_code = 500
                    elif job_res.get("state") == "done":
                        status_code = 200
                        _upsert_session_into_roster_cache(job_res)
            elif verb in ("stop", "adopt") and wait_ready and isinstance(job_res, dict):
                if job_res.get("state") == "failed" or job_res.get("ok") is False:
                    status_code = 500
                elif job_res.get("state") == "done":
                    status_code = 200
            if verb == "stop":
                full_s = koreops.full_name(name) if name else ""
                if full_s:
                    _orphan_session_tunnels(f"{node_ip}/{full_s}", full_s)
                    _prune_upload_usage(f"{node_ip}/{full_s}", full_s)
            if verb in ("start", "stop", "adopt"):
                _schedule_post_job_roster_refresh(job_res, verb=verb)
            self._json(status_code, job_res)
        except ValueError as exc:
            self._json(400, {"ok": False, "error": str(exc)})
        except koreops.KoreOpsError as exc:
            # A refusal is a result: 403 with the reason, never a blank panel.
            self._json(403, {"ok": False, "refused": str(exc)})
        except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
            self.close_connection = True
        except Exception:  # noqa: BLE001
            self._fault()

    # -- REX v3 REST endpoints -------------------------------------------------------------

    def _layout_endpoint(self, raw: bytes) -> None:
        """POST/PUT /api/kore/layout {profile?, revision?, strict?, payload, client_id?}."""
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        prof = str(body.get("profile") or "default").strip() or "default"
        payload = body.get("payload")
        if not isinstance(payload, dict):
            self._json(400, {"ok": False, "error": "payload must be a JSON object"})
            return
        origin_cid = str(body.get("client_id") or body.get("origin_client_id") or self._who())
        try:
            with _LAYOUT_OP_MU:
                saved = EVENT_STORE.save_layout(
                    payload,
                    profile=prof,
                    expected_revision=body.get("revision"),
                    strict=bool(body.get("strict", False)),
                    updated_by=origin_cid,
                )
        except (ValueError, TypeError, KeyError) as exc:
            self._json(400, {"ok": False, "error": str(exc)})
            return
        if not saved.get("ok"):
            self._json(409, saved)
            return
        BROKER.publish_layout_sync(
            saved["profile"],
            saved["revision"],
            saved["payload"],
            origin_client_id=origin_cid,
        )
        self._json(200, saved)

    def _upload_stream_endpoint(self) -> None:
        """Streaming binary `POST /api/kore/upload` directly from `self.rfile` (supports >16 MiB up to 2 GiB)."""
        from urllib.parse import unquote as _unquote  # noqa: PLC0415

        try:
            clen = int(self.headers.get("Content-Length") or 0)
        except ValueError:
            self.close_connection = True
            self._json(400, {"ok": False, "error": "invalid Content-Length"})
            return
        if clen < 0:
            self.close_connection = True
            self._json(400, {"ok": False, "error": "negative Content-Length"})
            return

        node_ip = str(self.headers.get("X-Kore-Node-Ip") or "").strip()
        sess_name = str(self.headers.get("X-Kore-Session") or "").strip()
        filename = _unquote(str(self.headers.get("X-Kore-Filename") or "")).strip()
        cwd = _unquote(str(self.headers.get("X-Kore-Cwd") or "")).strip()
        safe_name = _sanitize_upload_filename(filename)

        br = state_mod.bridge()
        self_ip = br._local_node_ip()
        node_ip = node_ip or self_ip
        _validate_upload_node(node_ip)
        eff_cwd = cwd or "/tmp"
        is_anon_default = not bool(sess_name)
        skey = f"{node_ip}/{koreops.full_name(sess_name) if sess_name else 'default'}"

        # Atomically reserve quota bytes up front (rolled back on error; anonymous default always released in finally)
        if not _reserve_upload_quota(skey, clen):
            self.close_connection = True
            self._json(413, {"ok": False, "error": "terminal upload quota exceeded (2 GiB limit)"})
            return

        quota_released = False

        def _rollback_quota() -> None:
            nonlocal quota_released
            if not quota_released:
                quota_released = True
                _release_upload_quota(skey, clen, prune_if_zero=True)

        try:
            self._upload_stream_inner(
                node_ip=node_ip,
                self_ip=self_ip,
                skey=skey,
                cwd=cwd,
                eff_cwd=eff_cwd,
                safe_name=safe_name,
                clen=clen,
                br=br,
                rollback_quota=_rollback_quota,
            )
        except Exception:
            _rollback_quota()
            raise
        finally:
            if is_anon_default and not quota_released:
                _rollback_quota()

    def _upload_stream_inner(
        self,
        *,
        node_ip: str,
        self_ip: str,
        skey: str,
        cwd: str,
        eff_cwd: str,
        safe_name: str,
        clen: int,
        br,
        rollback_quota,
    ) -> None:
        _rollback_quota = rollback_quota

        def _iter_rfile(chunk_size: int = 128 * 1024):
            remaining = clen
            while remaining > 0:
                piece = self.rfile.read(min(chunk_size, remaining))
                if not piece:
                    break
                remaining -= len(piece)
                yield piece

        if node_ip != self_ip:
            # Pre-validate upload destination path denylist BEFORE forwarding to remote node (H-R1)
            try:
                koreops.validate_local_upload_path(eff_cwd, safe_name, check_realpath=False)
            except koreops.KoreOpsError:
                _rollback_quota()
                self.close_connection = True
                raise
            hub = _get_reverse_hub()
            if hub is not None and hub.has_node(node_ip):
                if clen <= 4 * 1024 * 1024:
                    data_bytes = b"".join(_iter_rfile(128 * 1024))
                    try:
                        res = hub.rpc(
                            node_ip,
                            "upload",
                            {
                                "filename": safe_name,
                                "cwd": eff_cwd,
                                "session": skey,
                                "session_key": skey,
                                "data_b64": base64.b64encode(data_bytes).decode("ascii"),
                            },
                            timeout=60.0,
                        )
                        if res.get("ok"):
                            rpath = str(res.get("remote_path") or os.path.join(eff_cwd, safe_name))
                            self._json(200, {
                                "ok": True,
                                "remote_path": rpath,
                                "escaped_path": shlex.quote(rpath),
                                "filename": safe_name,
                                "bytes": len(data_bytes),
                                "sha256": hashlib.sha256(data_bytes).hexdigest(),
                            })
                            return
                        _rollback_quota()
                        self._json(502, {"ok": False, "error": str(res.get("error") or "remote reverse upload failed")})
                        return
                    except Exception as exc:  # noqa: BLE001
                        _rollback_quota()
                        self._json(502, {"ok": False, "error": f"remote upload failed: {exc}"})
                        return
                # Large (>4 MiB) reverse upload: stream chunked via runtime upload_chunk/upload_commit
                try:
                    up_id = f"up_{secrets.token_hex(8)}"
                    hasher = hashlib.sha256()
                    written = 0
                    sent_any = False
                    for part in _iter_rfile(128 * 1024):
                        sent_any = True
                        hasher.update(part)
                        written += len(part)
                        r_ch = hub.rpc(node_ip, "runtime", {
                            "op": "upload_chunk",
                            "upload_id": up_id,
                            "cwd": cwd or "/tmp",
                            "filename": safe_name,
                            "session": skey,
                            "session_key": skey,
                            "data_b64": base64.b64encode(part).decode("ascii"),
                        }, timeout=30.0)
                        if not (isinstance(r_ch, dict) and r_ch.get("ok")):
                            try:
                                hub.rpc(node_ip, "runtime", {"op": "upload_abort", "upload_id": up_id}, timeout=10.0)
                            except Exception:  # noqa: BLE001
                                pass
                            raise RuntimeError(str((r_ch or {}).get("error") or "upload_chunk failed"))
                    if not sent_any:
                        r_ch = hub.rpc(node_ip, "runtime", {
                            "op": "upload_chunk",
                            "upload_id": up_id,
                            "cwd": cwd or "/tmp",
                            "filename": safe_name,
                            "session": skey,
                            "session_key": skey,
                            "data_b64": "",
                        }, timeout=30.0)
                        if not (isinstance(r_ch, dict) and r_ch.get("ok")):
                            raise RuntimeError(str((r_ch or {}).get("error") or "upload_chunk failed"))
                    r_com = hub.rpc(node_ip, "runtime", {"op": "upload_commit", "upload_id": up_id}, timeout=30.0)
                    if not (isinstance(r_com, dict) and r_com.get("ok")):
                        raise RuntimeError(str((r_com or {}).get("error") or "upload_commit failed"))
                    rpath = str(r_com.get("remote_path") or os.path.join(cwd or "/tmp", safe_name))
                    self._json(200, {
                        "ok": True,
                        "remote_path": rpath,
                        "escaped_path": str(r_com.get("escaped_path") or shlex.quote(rpath)),
                        "filename": safe_name,
                        "bytes": written,
                        "sha256": str(r_com.get("sha256") or hasher.hexdigest()),
                    })
                    return
                except Exception as exc:  # noqa: BLE001
                    _rollback_quota()
                    self.close_connection = True
                    self._json(502, {"ok": False, "error": f"remote upload failed for {node_ip}: {exc}"})
                    return

            # Direct-HTTP remote node: stream chunks directly from rfile without full RAM buffering
            try:
                up_id = f"up_{secrets.token_hex(8)}"
                hasher = hashlib.sha256()
                written = 0
                sent_any = False
                for part in _iter_rfile(128 * 1024):
                    sent_any = True
                    hasher.update(part)
                    written += len(part)
                    r_ch = br.node_runtime_call(node_ip, "upload_chunk", {
                        "upload_id": up_id,
                        "cwd": cwd or "/tmp",
                        "filename": safe_name,
                        "session": skey,
                        "session_key": skey,
                        "data_b64": base64.b64encode(part).decode("ascii"),
                    })
                    if not (isinstance(r_ch, dict) and r_ch.get("ok")):
                        try:
                            br.node_runtime_call(node_ip, "upload_abort", {"upload_id": up_id})
                        except Exception:  # noqa: BLE001
                            pass
                        raise RuntimeError(str((r_ch or {}).get("error") or "upload_chunk failed"))
                if not sent_any:
                    r_ch = br.node_runtime_call(node_ip, "upload_chunk", {
                        "upload_id": up_id,
                        "cwd": cwd or "/tmp",
                        "filename": safe_name,
                        "session": skey,
                        "session_key": skey,
                        "data_b64": "",
                    })
                    if not (isinstance(r_ch, dict) and r_ch.get("ok")):
                        raise RuntimeError(str((r_ch or {}).get("error") or "upload_chunk failed"))
                r_com = br.node_runtime_call(node_ip, "upload_commit", {"upload_id": up_id})
                if not (isinstance(r_com, dict) and r_com.get("ok")):
                    raise RuntimeError(str((r_com or {}).get("error") or "upload_commit failed"))
                rpath = str(r_com.get("remote_path") or os.path.join(cwd or "/tmp", safe_name))
                self._json(200, {
                    "ok": True,
                    "remote_path": rpath,
                    "escaped_path": str(r_com.get("escaped_path") or shlex.quote(rpath)),
                    "filename": safe_name,
                    "bytes": written,
                    "sha256": str(r_com.get("sha256") or hasher.hexdigest()),
                })
                return
            except Exception as exc:  # noqa: BLE001
                _rollback_quota()
                self.close_connection = True
                self._json(502, {"ok": False, "error": f"remote upload failed for {node_ip}: {exc}"})
                return

        # Local streaming upload with koreops FS write deny policy + O_EXCL|O_NOFOLLOW
        raw_dest = os.path.abspath(os.path.expanduser(cwd)) if cwd else tempfile.gettempdir()
        try:
            dest_dir = koreops.validate_local_upload_path(raw_dest, safe_name)
        except koreops.KoreOpsError:
            _rollback_quota()
            self.close_connection = True
            raise
        if not os.path.isdir(dest_dir):
            _rollback_quota()
            self.close_connection = True
            self._json(400, {"ok": False, "error": f"target cwd does not exist: {dest_dir}"})
            return
        try:
            free_bytes = shutil.disk_usage(dest_dir).free
            if free_bytes - clen < UPLOAD_MIN_FREE_BYTES:
                _rollback_quota()
                self.close_connection = True
                self._json(507, {
                    "ok": False,
                    "error": f"insufficient free disk space (< {UPLOAD_MIN_FREE_BYTES} bytes remaining)",
                })
                return
        except OSError:
            pass

        remote_path = os.path.join(dest_dir, safe_name)
        tmp_path = os.path.join(dest_dir, f".kore-up.{os.getpid()}.{secrets.token_hex(6)}")
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0)
        hasher = hashlib.sha256()
        written = 0
        try:
            fd = os.open(tmp_path, flags, 0o600)
            with os.fdopen(fd, "wb") as fh:
                for part in _iter_rfile(128 * 1024):
                    fh.write(part)
                    hasher.update(part)
                    written += len(part)
                fh.flush()
            os.replace(tmp_path, remote_path)
        except OSError as exc:
            _rollback_quota()
            try:
                if os.path.exists(tmp_path):
                    os.unlink(tmp_path)
            except OSError:
                pass
            self.close_connection = True
            self._json(500, {"ok": False, "error": f"upload write failed: {exc}"})
            return

        if skey.endswith("/default"):
            _rollback_quota()
        elif written != clen:
            _release_upload_quota(skey, max(0, clen - written), prune_if_zero=True)
        self._json(200, {
            "ok": True,
            "remote_path": remote_path,
            "escaped_path": shlex.quote(remote_path),
            "filename": safe_name,
            "bytes": written,
            "sha256": hasher.hexdigest(),
        })

    def _upload_endpoint(self, raw: bytes) -> None:
        """POST /api/kore/upload — JSON base64 atomic file upload (REX-31).

        Bypasses 128 KiB `sh -c` MAX_ARG_STRLEN, enforces 2 GiB/terminal quota,
        koreops FS write deny policy, and <2 GiB free-disk guard.
        """
        from urllib.parse import unquote as _unquote  # noqa: PLC0415

        ctype = (self.headers.get("Content-Type") or "").lower()
        node_ip = str(self.headers.get("X-Kore-Node-Ip") or "").strip()
        sess_name = str(self.headers.get("X-Kore-Session") or "").strip()
        filename = _unquote(str(self.headers.get("X-Kore-Filename") or "")).strip()
        cwd = _unquote(str(self.headers.get("X-Kore-Cwd") or "")).strip()
        data_bytes = raw

        if "application/json" in ctype:
            try:
                body = json.loads(raw.decode("utf-8") or "{}")
            except (UnicodeDecodeError, json.JSONDecodeError) as exc:
                self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
                return
            if not isinstance(body, dict):
                self._json(400, {"ok": False, "error": "body must be a JSON object"})
                return
            node_ip = str(body.get("node_ip") or node_ip).strip()
            sess_name = str(body.get("name") or sess_name).strip()
            filename = str(body.get("filename") or filename).strip()
            cwd = str(body.get("cwd") or cwd).strip()
            b64 = str(body.get("data_b64") or body.get("data") or "")
            try:
                data_bytes = base64.b64decode(b64)
            except Exception as exc:  # noqa: BLE001
                self._json(400, {"ok": False, "error": f"invalid base64 data: {exc}"})
                return

        safe_name = _sanitize_upload_filename(filename)
        br = state_mod.bridge()
        self_ip = br._local_node_ip()
        node_ip = node_ip or self_ip
        _validate_upload_node(node_ip)
        eff_cwd = cwd or "/tmp"
        is_anon_default = not bool(sess_name)
        skey = f"{node_ip}/{koreops.full_name(sess_name) if sess_name else 'default'}"

        # Atomically reserve 2 GiB per-terminal quota (anonymous `<ip>/default` always released on finish/error)
        if not _reserve_upload_quota(skey, len(data_bytes)):
            self._json(413, {"ok": False, "error": "terminal upload quota exceeded (2 GiB limit)"})
            return

        quota_released = False

        def _rollback_quota() -> None:
            nonlocal quota_released
            if not quota_released:
                quota_released = True
                _release_upload_quota(skey, len(data_bytes), prune_if_zero=True)

        try:
            self._upload_json_inner(
                node_ip=node_ip,
                self_ip=self_ip,
                skey=skey,
                cwd=cwd,
                eff_cwd=eff_cwd,
                safe_name=safe_name,
                data_bytes=data_bytes,
                br=br,
                rollback_quota=_rollback_quota,
            )
        except Exception:
            _rollback_quota()
            raise
        finally:
            if is_anon_default and not quota_released:
                _rollback_quota()

    def _upload_json_inner(
        self,
        *,
        node_ip: str,
        self_ip: str,
        skey: str,
        cwd: str,
        eff_cwd: str,
        safe_name: str,
        data_bytes: bytes,
        br,
        rollback_quota,
    ) -> None:
        _rollback_quota = rollback_quota

        # Remote node forwarding (NEVER silently write remote uploads onto the local server disk!)
        if node_ip != self_ip:
            # Pre-validate upload destination path denylist BEFORE forwarding to remote node (H-R1)
            try:
                koreops.validate_local_upload_path(eff_cwd, safe_name, check_realpath=False)
            except koreops.KoreOpsError:
                _rollback_quota()
                raise
            hub = _get_reverse_hub()
            if hub is not None and hub.has_node(node_ip):
                try:
                    res = hub.rpc(
                        node_ip,
                        "upload",
                        {
                            "filename": safe_name,
                            "cwd": eff_cwd,
                            "session": skey,
                            "session_key": skey,
                            "data_b64": base64.b64encode(data_bytes).decode("ascii"),
                        },
                        timeout=30.0,
                    )
                    if res.get("ok"):
                        rpath = str(res.get("remote_path") or os.path.join(eff_cwd, safe_name))
                        self._json(200, {
                            "ok": True,
                            "remote_path": rpath,
                            "escaped_path": shlex.quote(rpath),
                            "filename": safe_name,
                            "bytes": len(data_bytes),
                            "sha256": hashlib.sha256(data_bytes).hexdigest(),
                        })
                        return
                    _rollback_quota()
                    self._json(502, {"ok": False, "error": str(res.get("error") or "remote reverse upload failed")})
                    return
                except Exception as exc:  # noqa: BLE001
                    _rollback_quota()
                    self._json(502, {"ok": False, "error": f"remote upload failed: {exc}"})
                    return
            # Direct-HTTP remote node: stream via node_runtime upload_chunk + upload_commit
            try:
                up_id = f"up_{secrets.token_hex(8)}"
                chunk_sz = 128 * 1024
                if not data_bytes:
                    r_ch = br.node_runtime_call(node_ip, "upload_chunk", {
                        "upload_id": up_id,
                        "cwd": cwd or "/tmp",
                        "filename": safe_name,
                        "session": skey,
                        "session_key": skey,
                        "data_b64": "",
                    })
                    if not (isinstance(r_ch, dict) and r_ch.get("ok")):
                        raise RuntimeError(str((r_ch or {}).get("error") or "upload_chunk failed"))
                else:
                    for off in range(0, len(data_bytes), chunk_sz):
                        part = data_bytes[off:off + chunk_sz]
                        r_ch = br.node_runtime_call(node_ip, "upload_chunk", {
                            "upload_id": up_id,
                            "cwd": cwd or "/tmp",
                            "filename": safe_name,
                            "session": skey,
                            "session_key": skey,
                            "data_b64": base64.b64encode(part).decode("ascii"),
                        })
                        if not (isinstance(r_ch, dict) and r_ch.get("ok")):
                            try:
                                br.node_runtime_call(node_ip, "upload_abort", {"upload_id": up_id})
                            except Exception:  # noqa: BLE001
                                pass
                            raise RuntimeError(str((r_ch or {}).get("error") or "upload_chunk failed"))
                r_com = br.node_runtime_call(node_ip, "upload_commit", {"upload_id": up_id})
                if not (isinstance(r_com, dict) and r_com.get("ok")):
                    raise RuntimeError(str((r_com or {}).get("error") or "upload_commit failed"))
                rpath = str(r_com.get("remote_path") or os.path.join(cwd or "/tmp", safe_name))
                if skey.endswith("/default"):
                    _rollback_quota()
                self._json(200, {
                    "ok": True,
                    "remote_path": rpath,
                    "escaped_path": str(r_com.get("escaped_path") or shlex.quote(rpath)),
                    "filename": safe_name,
                    "bytes": len(data_bytes),
                    "sha256": str(r_com.get("sha256") or hashlib.sha256(data_bytes).hexdigest()),
                })
                return
            except Exception as exc:  # noqa: BLE001
                _rollback_quota()
                self._json(502, {"ok": False, "error": f"remote upload failed for {node_ip}: {exc}"})
                return

        raw_dest = os.path.abspath(os.path.expanduser(cwd)) if cwd else tempfile.gettempdir()
        try:
            dest_dir = koreops.validate_local_upload_path(raw_dest, safe_name)
        except koreops.KoreOpsError:
            _rollback_quota()
            raise
        if not os.path.isdir(dest_dir):
            _rollback_quota()
            self._json(400, {"ok": False, "error": f"target cwd does not exist: {dest_dir}"})
            return
        # Enforce < 2 GiB free-disk refusal guard
        try:
            free_bytes = shutil.disk_usage(dest_dir).free
            if free_bytes - len(data_bytes) < UPLOAD_MIN_FREE_BYTES:
                _rollback_quota()
                self._json(507, {
                    "ok": False,
                    "error": f"insufficient free disk space (< {UPLOAD_MIN_FREE_BYTES} bytes remaining)",
                })
                return
        except OSError:
            pass

        remote_path = os.path.join(dest_dir, safe_name)
        tmp_path = os.path.join(dest_dir, f".kore-up.{os.getpid()}.{secrets.token_hex(6)}")
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0)
        try:
            fd = os.open(tmp_path, flags, 0o600)
            with os.fdopen(fd, "wb") as fh:
                fh.write(data_bytes)
                fh.flush()
            os.replace(tmp_path, remote_path)
        except OSError as exc:
            _rollback_quota()
            try:
                if os.path.exists(tmp_path):
                    os.unlink(tmp_path)
            except OSError:
                pass
            self._json(500, {"ok": False, "error": f"upload write failed: {exc}"})
            return

        if skey.endswith("/default"):
            _rollback_quota()
        self._json(200, {
            "ok": True,
            "remote_path": remote_path,
            "escaped_path": shlex.quote(remote_path),
            "filename": safe_name,
            "bytes": len(data_bytes),
            "sha256": hashlib.sha256(data_bytes).hexdigest(),
        })

    def _wake_endpoint(self, raw: bytes) -> None:
        """POST /api/kore/wake {node_ip?, name|session, cwd?, provider?, resume_id?}.

        Non-destructive wake of a dormant PTY. Enforces the full write policy and rejects
        untrusted HTTP ``command`` overrides (resume argv comes only from the daemon
        checkpoint / verified OSC 7577 intent / ProviderDriver.build_resume_argv()).
        """
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        if "command" in body:
            self._json(400, {"ok": False, "error": "command override is not allowed over HTTP"})
            return
        br = state_mod.bridge()
        self_ip = str(br._local_node_ip() or "")
        node_ip = str(body.get("node_ip") or self_ip).strip() or self_ip
        raw_name = str(body.get("name") or body.get("session") or "").strip()
        if not raw_name:
            self._json(400, {"ok": False, "error": "name is required"})
            return
        raw_cwd = body.get("cwd")
        raw_resume = body.get("resume_id")
        raw_provider = body.get("provider")
        if raw_cwd is not None and not isinstance(raw_cwd, str):
            self._json(400, {"ok": False, "error": "cwd must be a string"})
            return
        if raw_resume is not None and not isinstance(raw_resume, str):
            self._json(400, {"ok": False, "error": "resume_id must be a string"})
            return
        if raw_provider is not None and not isinstance(raw_provider, str):
            self._json(400, {"ok": False, "error": "provider must be a string"})
            return

        who = self._who() if hasattr(self, "_who") else "unknown"
        audit_at = time.time()
        audit_base = {
            "at": time.strftime("%Y-%m-%dT%H:%M:%S%z", time.localtime(audit_at)),
            "at_epoch": audit_at,
            "verb": "wake",
            "who": who,
            "node_ip": node_ip,
            "name": koreops.full_name(raw_name) if koreops._is_valid_name(raw_name) else raw_name[:64],
        }

        def _audit(action: str, **extra: object) -> None:
            try:
                koreops._audit({**audit_base, "action": action, **extra})
            except Exception:  # noqa: BLE001
                pass

        pol = koreops.policy()
        try:
            koreops.wake_policy_gate(pol, node_ip, raw_name, local_ip=self_ip)
            cwd = koreops.validate_wake_cwd(pol, raw_cwd if raw_cwd is not None else "")
            resume_id = koreops.validate_wake_resume_id(raw_resume if raw_resume is not None else "")
        except ValueError as exc:
            _audit("refused", ok=False, reason=str(exc)[:500])
            self._json(400, {"ok": False, "error": str(exc)})
            return
        except koreops.KoreOpsError as exc:
            _audit("refused", ok=False, reason=str(exc)[:500])
            self._json(403, {"ok": False, "refused": str(exc), "error": str(exc)})
            return
        provider = str(raw_provider or "").strip()
        _audit("accepted", cwd=cwd, provider=provider, resume_id=resume_id, has_command=False)
        live_server_url = f"http://{self_ip}:{PORT}" if self_ip else f"http://127.0.0.1:{PORT}"
        labels_nodes = _labels_load().get("nodes") or {}
        n_lrec = (
            labels_nodes.get(node_ip)
            if isinstance(labels_nodes, dict) and isinstance(labels_nodes.get(node_ip), dict)
            else {}
        )
        node_label = str(
            n_lrec.get("name")
            or (socket.gethostname() if node_ip == self_ip else "")
        ).strip()
        try:
            res = koreops.wake_session(
                node_ip,
                raw_name,
                cwd=cwd,
                provider=provider,
                resume_id=resume_id,
                server_url=live_server_url,
                wb_token=TOKEN,
                node_label=node_label,
                who=who,
                record_audit=False,
            )
        except koreops.KoreOpsError as exc:
            _audit("refused", ok=False, reason=str(exc)[:500])
            self._json(403, {"ok": False, "refused": str(exc), "error": str(exc)})
            return
        except ValueError as exc:
            _audit("refused", ok=False, reason=str(exc)[:500])
            self._json(400, {"ok": False, "error": str(exc)})
            return
        except Exception as exc:  # noqa: BLE001
            _audit("finished", ok=False, error=str(exc)[:500])
            self._json(502, {"ok": False, "error": f"wake failed: {exc}"})
            return
        ok = isinstance(res, dict) and bool(res.get("ok"))
        _audit(
            "finished",
            ok=ok,
            error="" if ok else str((res or {}).get("error") or "")[:500] if isinstance(res, dict) else "invalid response",
        )
        if ok:
            _invalidate_koreops_roster_cache()
            _trigger_roster_broadcast(delay_s=0.0, force=True, invalidate=True)
        self._json(200 if ok else 400, res if isinstance(res, dict) else {"ok": False, "error": "invalid response"})

    def _daemon_reload_endpoint(self, raw: bytes) -> None:
        """POST /api/kore/daemon/reload {timeout?} — hot-reload the local PtyDaemon keeping shims alive."""
        try:
            body = json.loads(raw.decode("utf-8") or "{}") if raw.strip() else {}
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return

        who = self._who() if hasattr(self, "_who") else "unknown"
        audit_at = time.time()
        try:
            self_ip = str(state_mod.bridge()._local_node_ip() or "")
        except Exception:  # noqa: BLE001
            self_ip = ""
        raw_node_ip = body.get("node_ip")
        if raw_node_ip is not None and not isinstance(raw_node_ip, str):
            self._json(400, {"ok": False, "error": "node_ip must be a string"})
            return
        target_ip = str(raw_node_ip or "").strip()
        is_remote = bool(target_ip and target_ip != self_ip)
        audit_base = {
            "at": time.strftime("%Y-%m-%dT%H:%M:%S%z", time.localtime(audit_at)),
            "at_epoch": audit_at,
            "verb": "daemon",
            "op": "reload",
            "who": who,
            "node_ip": target_ip or self_ip,
        }

        def _audit(action: str, **extra: object) -> None:
            try:
                koreops._audit({**audit_base, "action": action, **extra})
            except Exception:  # noqa: BLE001
                pass

        pol = koreops.policy()
        na = pol.get("node_actions")
        verbs = pol.get("verbs")
        allowed_policy = (
            bool(pol.get("enabled", True))
            and not (isinstance(na, dict) and not bool(na.get("enabled", True)))
            and not (isinstance(verbs, dict) and not bool(verbs.get("start", True)))
        )
        if not allowed_policy:
            _audit("refused", ok=False, reason="refused: policy disables writes/node actions")
            self._json(403, {"ok": False, "refused": "refused: policy disables writes/node actions",
                             "error": "refused: policy disables writes/node actions"})
            return
        if is_remote:
            if not koreops._is_valid_ip(target_ip):
                _audit("refused", ok=False, reason=f"refused: invalid node_ip {target_ip!r}")
                self._json(400, {"ok": False, "error": f"invalid node_ip: {target_ip!r}"})
                return
            if target_ip in (pol.get("deny_nodes") or []):
                reason = f"refused: {target_ip} is in deny_nodes"
                _audit("refused", ok=False, reason=reason)
                self._json(403, {"ok": False, "refused": reason, "error": reason})
                return
            try:
                koreops.validate_node_gate(pol, target_ip)
                susp = koreops._suspended_node_ips()
                if susp and target_ip in susp:
                    raise koreops.KoreOpsError(f"refused: {target_ip} is suspended")
            except koreops.KoreOpsError as exc:
                _audit("refused", ok=False, reason=str(exc))
                self._json(403, {"ok": False, "refused": str(exc), "error": str(exc)})
                return
        _audit("accepted")
        raw_timeout = body.get("timeout")
        timeout = 10.0
        if raw_timeout not in (None, "") and not isinstance(raw_timeout, bool):
            try:
                timeout = float(raw_timeout)
            except (TypeError, ValueError):
                timeout = 10.0
        if not math.isfinite(timeout):
            timeout = 10.0
        timeout = max(1.0, min(30.0, timeout))
        if is_remote:
            try:
                res = state_mod.bridge().node_runtime_call(
                    target_ip, "pty_reload", {"timeout": timeout}, timeout=timeout + 2.0
                )
                if not isinstance(res, dict):
                    res = {"ok": False, "error": "unexpected response from remote node"}
                explicit_fail = res.get("ok") is False
                ok_remote = (not explicit_fail) and (bool(res.get("ok")) or bool(res.get("reloading")))
                err_msg = str(res.get("error") or "")[:500]
                if not ok_remote and not err_msg:
                    err_msg = "remote daemon reload failed"
                _audit(
                    "done",
                    ok=ok_remote,
                    old_pid=res.get("old_pid"),
                    new_pid=res.get("new_pid"),
                    **({"error": err_msg} if not ok_remote else {}),
                )
                resp_payload: dict[str, object] = {
                    "ok": ok_remote,
                    "node_ip": target_ip,
                    "old_pid": res.get("old_pid"),
                    "new_pid": res.get("new_pid"),
                    "reloading": bool(res.get("reloading", ok_remote)) if ok_remote else False,
                    "result": res,
                }
                if not ok_remote:
                    resp_payload["error"] = err_msg
                self._json(200 if ok_remote else 500, resp_payload)
            except Exception as exc:  # noqa: BLE001
                _audit("failed", ok=False, error=f"{type(exc).__name__}: {exc}")
                self._json(500, {"ok": False, "node_ip": target_ip, "error": f"{type(exc).__name__}: {exc}"})
            return
        try:
            old_pid = None
            try:
                with open(os.path.join(_canonical_pty_runtime_dir(), "daemon.pid"), encoding="utf-8") as fh:
                    raw_pid = fh.read().strip()
                if raw_pid.lstrip("-").isdigit():
                    old_pid = int(raw_pid)
            except (OSError, ValueError):
                old_pid = None
            from kore.backends.native_pty import NativePtyClient  # noqa: PLC0415
            client = NativePtyClient(runtime_dir=_canonical_pty_runtime_dir(), auto_start=False)
            reload_fn = getattr(client, "reload", None)
            if callable(reload_fn):
                try:
                    res = reload_fn(timeout=timeout)
                except TypeError:
                    res = reload_fn()
            else:
                rpc_fn = getattr(client, "_raw_rpc", None) or getattr(client, "_rpc", None)
                if not callable(rpc_fn):
                    res = {"ok": False, "error": "NativePtyClient does not support reload"}
                else:
                    try:
                        res = rpc_fn({"op": "reload", "timeout": timeout}, timeout=timeout)
                    except TypeError:
                        res = rpc_fn({"op": "reload", "timeout": timeout})
            if not isinstance(res, dict):
                res = {"ok": True, "reloading": True}
            explicit_fail = res.get("ok") is False
            final_new_pid: int | None = None
            for pid_key in ("new_pid", "pid"):
                raw_np = res.get(pid_key)
                if isinstance(raw_np, int) and not isinstance(raw_np, bool) and raw_np > 0:
                    final_new_pid = raw_np
                    break
            new_pid: int | None = final_new_pid
            pid_changed = bool(
                final_new_pid is not None and (old_pid is None or final_new_pid != old_pid)
            )
            if not explicit_fail and not pid_changed:
                deadline = time.monotonic() + max(0.5, timeout)
                while time.monotonic() < deadline:
                    try:
                        ping = client.ping(timeout=0.8)
                        if isinstance(ping, dict) and ping.get("ok"):
                            try:
                                ping_pid = int(ping.get("pid") or 0)
                            except (TypeError, ValueError):
                                ping_pid = 0
                            # Never match the dying old daemon (or a missing PID).
                            if ping_pid not in (0, old_pid):
                                new_pid = ping_pid
                                break
                    except Exception:  # noqa: BLE001
                        pass
                    time.sleep(0.1)
            if new_pid is None:
                try:
                    with open(os.path.join(_canonical_pty_runtime_dir(), "daemon.pid"), encoding="utf-8") as fh:
                        raw_pid = fh.read().strip()
                    if raw_pid.lstrip("-").isdigit():
                        new_pid = int(raw_pid)
                except (OSError, ValueError):
                    new_pid = None
            ok = (not explicit_fail) and (
                bool(res.get("ok"))
                or bool(res.get("reloading"))
                or pid_changed
            )
            _audit("finished", ok=ok, old_pid=old_pid, new_pid=new_pid,
                   error="" if ok else str(res.get("error") or "")[:500])
            self._json(200 if ok else 500, {
                "ok": ok,
                "old_pid": old_pid,
                "new_pid": new_pid,
                "reloading": bool(res.get("reloading", ok)),
                "old_pid_is_new": bool(old_pid is not None and new_pid == old_pid),
                "result": res,
            })
        except Exception as exc:  # noqa: BLE001
            _audit("finished", ok=False, error=str(exc)[:500])
            self._json(500, {"ok": False, "error": f"daemon reload failed: {exc}"})

    def _host_pause_endpoint(self, raw: bytes) -> None:
        """POST /api/kore/host/pause {action: suspend|resume, node_ip} (REX-26)."""
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        action = str(body.get("action") or "").strip().lower()
        node_ip = str(body.get("node_ip") or "").strip()
        if action not in ("suspend", "resume"):
            self._json(400, {"ok": False, "error": "action must be 'suspend' or 'resume'"})
            return
        try:
            koreops.validate_node_gate(koreops.policy(), node_ip, require_routable=False)
        except koreops.KoreOpsError as exc:
            self._json(403, {"ok": False, "refused": str(exc)})
            return
        br = state_mod.bridge()
        try:
            if action == "suspend":
                ok = bool(br.suspend_node(node_ip)) if hasattr(br, "suspend_node") else False
            else:
                ok = bool(br.resume_node(node_ip)) if hasattr(br, "resume_node") else False
        except Exception as exc:  # noqa: BLE001
            self._json(500, {"ok": False, "error": f"host {action} failed: {exc}"})
            return
        if hasattr(koreops, "invalidate_alive_cache"):
            koreops.invalidate_alive_cache()
        _trigger_roster_broadcast(delay_s=0.0, force=True)
        self._json(200, {"ok": True, "action": action, "node_ip": node_ip, "changed": ok})

    def _telemetry_endpoint(self, raw: bytes) -> None:
        """POST /api/kore/telemetry — bounded, privacy-sanitized client diagnostics batch."""
        from kore.telemetry import MAX_BATCH_BYTES, get_telemetry_store  # noqa: PLC0415

        if len(raw) > MAX_BATCH_BYTES:
            self._json(413, {"ok": False, "error": f"telemetry batch exceeds {MAX_BATCH_BYTES} bytes"})
            return
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        remote_addr = str(self.client_address[0]) if getattr(self, "client_address", None) else ""
        user_agent = str(self.headers.get("User-Agent") or "") if getattr(self, "headers", None) else ""
        try:
            res = get_telemetry_store().ingest_batch(
                body,
                remote_addr=remote_addr,
                user_agent=user_agent,
            )
        except ValueError as exc:
            self._json(400, {"ok": False, "error": str(exc)})
            return
        self._json(200, res)

    def _ssh_agent_endpoint(self, raw: bytes) -> None:
        """POST /api/kore/ssh-agent {node_ip?, session, target_sock?} (REX-29)."""
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        br = state_mod.bridge()
        self_ip = br._local_node_ip()
        node_ip = str(body.get("node_ip") or self_ip).strip() or self_ip
        try:
            koreops.validate_node_gate(koreops.policy(), node_ip)
        except koreops.KoreOpsError as exc:
            self._json(403, {"ok": False, "refused": str(exc)})
            return
        raw_sess = str(body.get("session") or body.get("session_key") or body.get("name") or "").strip()
        if not raw_sess:
            self._json(400, {"ok": False, "error": "session is required"})
            return
        skey = raw_sess if "/" in raw_sess else f"{node_ip}/{koreops.full_name(raw_sess)}"
        params: dict = {"session_key": skey, "session": skey}
        if "target_sock" in body:
            params["target_sock"] = body.get("target_sock")
        try:
            if node_ip == self_ip:
                res = br._load_node_runtime().ssh_agent_bind(params)
            else:
                res = br.node_runtime_call(node_ip, "ssh_agent_bind", params)
        except Exception as exc:  # noqa: BLE001
            self._json(502, {"ok": False, "error": f"ssh_agent_bind failed: {exc}"})
            return
        ok = isinstance(res, dict) and bool(res.get("ok"))
        self._json(200 if ok else 400, res if isinstance(res, dict) else {"ok": False, "error": "invalid response"})

    def _tunnels_endpoint(self, raw: bytes) -> None:
        """POST /api/kore/tunnels {action: create|close, ...}."""
        dpol_refuse = _enforce_device_policy("tunnel")
        if dpol_refuse:
            self._json(403, {"ok": False, "refused": dpol_refuse})
            return
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        action = str(body.get("action") or "create").strip().lower()
        if action == "close":
            tid = str(body.get("tunnel_id") or "")
            ok = bool(PORT_TUNNELS.close_tunnel(tid))
            self._json(200 if ok else 404, {"ok": ok, "tunnel_id": tid, "tunnels": _list_tunnels_serialized()})
            return
        if action == "create":
            target_node_ip = str(body.get("node_ip") or state_mod.bridge()._local_node_ip()).strip()
            try:
                koreops.validate_node_gate(koreops.policy(), target_node_ip)
            except koreops.KoreOpsError as exc:
                self._json(403, {"ok": False, "refused": str(exc)})
                return
            try:
                rec = PORT_TUNNELS.create_tunnel(
                    target_node_ip,
                    direction=str(body.get("direction") or "L"),
                    bind_port=_parse_strict_int(body.get("bind_port"), 0, field="bind_port"),
                    target_host=str(body.get("target_host") or "127.0.0.1"),
                    target_port=_parse_strict_int(body.get("target_port"), 0, field="target_port"),
                    ephemeral_oauth=bool(body.get("ephemeral_oauth", False)),
                )
            except (ValueError, TypeError, KeyError) as exc:
                self._json(400, {"ok": False, "error": str(exc)})
                return
            except OSError as exc:
                self._json(409, {"ok": False, "error": str(exc)})
                return
            except RuntimeError as exc:
                self._json(502, {"ok": False, "error": str(exc)})
                return
            t_dict = rec if isinstance(rec, dict) else (rec.to_dict() if hasattr(rec, "to_dict") else vars(rec))
            self._json(200, {"ok": True, "tunnel": t_dict, "tunnels": _list_tunnels_serialized()})
            return
        self._json(400, {"ok": False, "error": f"unknown tunnel action {action!r}"})

    def _undo_close_endpoint(self, raw: bytes) -> None:
        """POST /api/kore/undo-close {action: close|restore, ...}."""
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        action = str(body.get("action") or "").strip().lower()
        if action == "close":
            nip = str(body.get("node_ip") or "")
            nm = str(body.get("name") or "")
            if not (nip and nm):
                self._json(400, {"ok": False, "error": "node_ip and name are required"})
                return
            raw_secs = body.get("undoable_for_secs")
            if raw_secs is None:
                raw_secs = body.get("ttl_secs")
            secs = _qint(raw_secs, 60, 0, 600)
            full = koreops.full_name(nm)
            want_confirms = (f"undo-close:{nip}:{full}", f"stop:{nip}:{full}")
            given_confirm = str(body.get("confirm") or "")
            if given_confirm not in want_confirms:
                self._json(400, {
                    "ok": False,
                    "error": f"confirm must equal {want_confirms[0]!r}",
                    "hint": "closing a session requires explicit target confirm",
                })
                return
            try:
                res = UNDO_MANAGER.soft_close(
                    nip,
                    nm,
                    undoable_for_secs=secs,
                    who=self._who(),
                    meta={k: body.get(k) for k in ("label", "provider", "cwd", "entity_id") if body.get(k)},
                )
            except koreops.KoreOpsError as exc:
                self._json(403, {"ok": False, "refused": str(exc)})
                return
            self._json(200, res)
            return
        if action == "restore":
            res = UNDO_MANAGER.restore(str(body.get("undo_id") or body.get("id") or ""))
            self._json(200 if res.get("ok") else 404, res)
            return
        self._json(400, {"ok": False, "error": "action must be 'close' or 'restore'"})

    def _activity_endpoint(self, raw: bytes) -> None:
        """POST /api/kore/activity {action: ack|clear|mute|unmute|mark_unread|close_check|report, ...}."""
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        action = str(body.get("action") or "ack").strip().lower()
        nip = str(body.get("node_ip") or "")
        nm = str(body.get("name") or "")
        skey = str(body.get("session_key") or "")
        if not skey and nip and nm:
            skey = f"{nip}/{koreops.full_name(nm)}"
        if action == "close_check":
            if not (nip and nm) and "/" in skey:
                nip, nm = skey.split("/", 1)
            if not (nip and nm):
                self._json(400, {"ok": False, "error": "node_ip and name (or session_key) required"})
                return
            self._json(200, ACTIVITY.close_check(nip, nm))
            return
        if action == "report":
            if not (nip and nm) and "/" in skey:
                nip, nm = skey.split("/", 1)
            if not (nip and nm):
                self._json(400, {"ok": False, "error": "node_ip and name required for report"})
                return
            try:
                rec = ACTIVITY.report(
                    nip,
                    nm,
                    record_id=str(body.get("id") or "default"),
                    state=str(body.get("state") or "working"),
                    kind=str(body.get("kind") or ""),
                    progress=body.get("progress"),
                    app=str(body.get("app") or ""),
                    title=str(body.get("title") or ""),
                    msg=str(body.get("msg") or ""),
                )
            except (ValueError, TypeError, KeyError) as exc:
                self._json(400, {"ok": False, "error": str(exc)})
                return
            self._json(200, {"ok": True, "record": rec})
            return
        if not skey:
            self._json(400, {"ok": False, "error": "session_key required"})
            return
        if action == "ack":
            ACTIVITY.ack(skey, record_id=str(body.get("id") or ""))
        elif action == "clear":
            ACTIVITY.clear(skey, record_id=str(body.get("id") or ""))
        elif action == "mute":
            ACTIVITY.set_muted(skey, bool(body.get("muted", True)))
        elif action == "unmute":
            ACTIVITY.set_muted(skey, False)
        elif action == "mark_unread":
            ACTIVITY.set_unread(skey, bool(body.get("unread", True)))
        else:
            self._json(400, {"ok": False, "error": f"unknown activity action {action!r}"})
            return
        self._json(200, {"ok": True, "session_key": skey})

    def _ui_prompt_endpoint(self, raw: bytes) -> None:
        """POST /api/kore/ui-prompt — cross-client Human-in-the-Loop prompt (REX-19)."""
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        if str(body.get("action") or "").strip().lower() == "reply":
            pid = str(body.get("prompt_id") or "").strip()
            if not pid:
                self._json(400, {"ok": False, "error": "prompt_id is required for action='reply'"})
                return
            won, res = BROKER.prompts.resolve(
                pid,
                client_id=str(body.get("client_id") or self._who()),
                value=body.get("value"),
                cancelled=bool(body.get("cancelled", False)),
            )
            if won:
                self._json(200, {**res, "won": True})
            elif res.get("already_resolved"):
                self._json(409, {**res, "won": False})
            else:
                self._json(404, {**res, "won": False})
            return
        try:
            prompt_timeout = _parse_finite_float(body.get("timeout_s"), 60.0, field="timeout_s")
            spec = BROKER.prompts.create(
                mode=str(body.get("mode") or "input"),
                title=str(body.get("title") or "Input required"),
                placeholder=str(body.get("placeholder") or ""),
                options=body.get("options") if isinstance(body.get("options"), list) else None,
                default_value=str(body.get("default_value") or ""),
                timeout_s=prompt_timeout,
                session_key=str(body.get("session_key") or ""),
                prompt_id=str(body.get("prompt_id") or ""),
            )
        except (ValueError, TypeError, KeyError) as exc:
            self._json(400, {"ok": False, "error": str(exc)})
            return
        if body.get("wait") is False:
            self._json(202, {"ok": True, "prompt": spec})
            return
        res = BROKER.prompts.wait(spec["prompt_id"], timeout_s=float(spec["timeout_s"]))
        self._json(200 if res.get("ok") else 408, res)

    def _open_url_endpoint(self, raw: bytes) -> None:
        """POST /api/kore/open-url — invoked by BROWSER=kore-open (REX-30)."""
        dpol_refuse = _enforce_device_policy("tunnel")
        if dpol_refuse:
            self._json(403, {"ok": False, "refused": dpol_refuse})
            return
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        kind = str(body.get("kind") or "url").strip().lower()
        node_ip = str(body.get("node_ip") or state_mod.bridge()._local_node_ip()).strip()
        try:
            koreops.validate_node_gate(koreops.policy(), node_ip)
        except koreops.KoreOpsError as exc:
            self._json(403, {"ok": False, "refused": str(exc)})
            return
        sess = str(body.get("session") or body.get("name") or "").strip()
        full_sess = koreops.full_name(sess) if sess else ""
        skey = f"{node_ip}/{full_sess}" if full_sess else ""

        if kind == "file":
            fpath = str(body.get("path") or "").strip()
            if not fpath:
                self._json(400, {"ok": False, "error": "path is required when kind='file'"})
                return
            read_url = f"/api/kore/fs/readb?node_ip={quote(node_ip)}&path={quote(fpath)}"
            BROKER.publish_open_url(
                read_url,
                tunnel_id="",
                local_port=0,
                node_ip=node_ip,
                session_key=skey,
            )
            self._json(200, {
                "ok": True,
                "kind": "file",
                "path": fpath,
                "open_url": read_url,
                "node_ip": node_ip,
                "session_key": skey,
            })
            return

        url = str(body.get("url") or "").strip()
        if not url.startswith(("http://", "https://")):
            self._json(400, {"ok": False, "error": "url must start with http:// or https://"})
            return
        open_url = url
        tunnel_id = ""
        local_port = 0

        coord = OAUTH_COORDINATOR
        if coord is not None:
            if getattr(coord, "_tm", None) is not PORT_TUNNELS:
                coord._tm = PORT_TUNNELS
            c_res = coord.handle_open_url(node_ip, full_sess or "default", url)
            if isinstance(c_res, dict) and c_res.get("ok"):
                open_url = str(c_res.get("open_url") or url)
                tunnel_id = str(c_res.get("tunnel_id") or "")
                local_port = int(c_res.get("local_port") or 0)
            else:
                self._json(400, c_res if isinstance(c_res, dict) else {"ok": False, "error": "open-url rejected"})
                return
        else:
            oauth_port = _extract_oauth_local_port(url)
            local_port = oauth_port
            if oauth_port > 0:
                try:
                    rec = PORT_TUNNELS.create_tunnel(
                        node_ip,
                        direction="L",
                        bind_port=oauth_port,
                        target_host="127.0.0.1",
                        target_port=oauth_port,
                        ephemeral_oauth=True,
                    )
                    t_dict = rec if isinstance(rec, dict) else (rec.to_dict() if hasattr(rec, "to_dict") else vars(rec))
                    tunnel_id = str(t_dict.get("tunnel_id") or "")
                    local_port = int(t_dict.get("bind_port") or oauth_port)
                except Exception:  # noqa: BLE001
                    tunnel_id = ""

        BROKER.publish_open_url(
            open_url,
            tunnel_id=tunnel_id,
            local_port=local_port,
            node_ip=node_ip,
            session_key=skey,
        )
        self._json(200, {
            "ok": True,
            "open_url": open_url,
            "tunnel_id": tunnel_id,
            "local_port": local_port,
            "node_ip": node_ip,
            "session_key": skey,
        })

    def _audio_endpoint(self, raw: bytes) -> None:
        """POST /api/kore/audio {enabled?, codec?}."""
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        try:
            res = AUDIO.configure(
                enabled=body.get("enabled") if "enabled" in body else None,
                codec=body.get("codec") if "codec" in body else None,
            )
        except ValueError as exc:
            self._json(400, {"ok": False, "error": str(exc)})
            return
        self._json(200, res)

    # -- Phase 2 Multiplexer Control-Plane Endpoints (API_REVISION = 43) -------------------

    def _whoami_endpoint(self, one) -> None:
        """GET /api/kore/whoami?block=&session=&node_ip= (wb_read)."""
        br = state_mod.bridge()
        self_ip = str(br._local_node_ip() or "127.0.0.1")
        q_block = str(one("block", "") or "").strip()
        q_session = str(one("session", "") or "").strip()
        q_node_ip = str(one("node_ip", "") or "").strip()
        if _is_loopback_ip(q_node_ip) and not _is_loopback_ip(self_ip):
            q_node_ip = self_ip

        roster = BROKER.latest_roster()
        if not isinstance(roster, dict):
            try:
                roster = _build_roster_snapshot(scan="registry", force=False)
            except Exception:  # noqa: BLE001
                roster = {"sessions": [], "nodes": [], "labels": _labels_load()}

        in_kore_terminal = bool(q_block or q_session)
        pane_known = False
        session_id = ""
        window_id = ""
        block_id = ""
        session_key = ""
        session_name = ""
        backend = ""
        provider = ""
        target_node_ip = q_node_ip or self_ip

        if q_block:
            st_r, r_doc = _resolve_targets([q_block], context={"node_ip": q_node_ip}, roster=roster)
            if st_r == 200 and r_doc.get("resolved"):
                hit = r_doc["resolved"][0]
                pane_known = True
                block_id = str(hit.get("block_id") or (q_block if q_block.startswith("block:") else ""))
                session_id = str(hit.get("session_id") or "")
                window_id = str(hit.get("window_id") or "")
                session_key = str(hit.get("session_key") or "")
                session_name = str(hit.get("name") or "")
                backend = str(hit.get("backend") or "")
                provider = str(hit.get("provider") or "")
                if hit.get("node_ip"):
                    target_node_ip = str(hit["node_ip"])

        if not pane_known and q_session:
            st_r, r_doc = _resolve_targets([q_session], context={"node_ip": q_node_ip}, roster=roster)
            if st_r == 200 and r_doc.get("resolved"):
                hit = r_doc["resolved"][0]
                pane_known = True
                block_id = str(hit.get("block_id") or q_block)
                session_id = str(hit.get("session_id") or "")
                window_id = str(hit.get("window_id") or "")
                session_key = str(hit.get("session_key") or "")
                session_name = str(hit.get("name") or "")
                backend = str(hit.get("backend") or "")
                provider = str(hit.get("provider") or "")
                if hit.get("node_ip"):
                    target_node_ip = str(hit["node_ip"])

        # Normalize loopback target_node_ip and session_key to actual local_node_ip
        if _is_loopback_ip(target_node_ip) and not _is_loopback_ip(self_ip):
            target_node_ip = self_ip
        if session_key and not _is_loopback_ip(self_ip):
            sk_head, _, sk_tail = session_key.partition("/")
            if _is_loopback_ip(sk_head) and sk_tail:
                session_key = f"{self_ip}/{sk_tail}"

        # Live enrichment from roster & local NativePty daemon when backend/provider/IDs are missing
        if pane_known and (not backend or not provider or not block_id or not session_id):
            for s in (roster.get("sessions") or []):
                if not isinstance(s, dict):
                    continue
                s_nip = str(s.get("node_ip") or "").strip()
                if _is_loopback_ip(s_nip) and not _is_loopback_ip(self_ip):
                    s_nip = self_ip
                s_nm = str(s.get("name") or "").strip()
                s_eid = str(s.get("entity_id") or s.get("session_id") or "").strip()
                matched = (
                    (s_nip == target_node_ip and session_name and s_nm == session_name)
                    or (session_id and s_eid == session_id)
                    or (session_name and s_nm == session_name and target_node_ip == self_ip)
                )
                if matched:
                    backend = backend or str(s.get("runtime") or s.get("backend") or "")
                    provider = provider or str(s.get("detected_provider") or s.get("provider") or "")
                    session_id = session_id or s_eid
                    block_id = block_id or str(s.get("block_id") or "")
                    break
            if (not backend or not provider or not block_id or not session_id) and target_node_ip == self_ip and session_name:
                try:
                    pinfo = _local_pty_session_info(session_name)
                    if isinstance(pinfo, dict):
                        backend = backend or "native-pty"
                        provider = provider or str(pinfo.get("detected_provider") or pinfo.get("provider") or "shell")
                        block_id = block_id or str(pinfo.get("block_id") or "")
                        session_id = session_id or str(pinfo.get("entity_id") or "")
                except Exception:  # noqa: BLE001
                    pass

        # Build cluster nodes summary
        hosts_view = _merge_hosts_view()
        cluster_nodes: list[dict] = []
        seen_ips: set[str] = set()
        for h in hosts_view:
            nip = str(h.get("node_ip") or "").strip()
            if not nip or nip in seen_ips:
                continue
            if h.get("source") not in ("local", "cluster", "local+registry", "cluster+registry"):
                continue
            seen_ips.add(nip)
            cluster_nodes.append({
                "ip": nip,
                "label": str(h.get("label") or h.get("alias") or nip),
                "online": bool(h.get("online", False)),
                "suspended": bool(h.get("suspended", False)),
                "sessions": int(h.get("sessions_count") or 0),
                "local": nip == self_ip,
            })
        if self_ip not in seen_ips:
            lbls = _labels_load().get("nodes") or {}
            lrec = lbls.get(self_ip) if isinstance(lbls.get(self_ip), dict) else {}
            cluster_nodes.insert(0, {
                "ip": self_ip,
                "label": str(lrec.get("name") or socket.gethostname()),
                "online": True,
                "suspended": False,
                "sessions": sum(1 for s in (roster.get("sessions") or []) if isinstance(s, dict) and s.get("node_ip") == self_ip),
                "local": True,
            })

        labels_nodes = _labels_load().get("nodes") or {}
        t_lrec = labels_nodes.get(target_node_ip) if isinstance(labels_nodes.get(target_node_ip), dict) else {}
        hostname = socket.gethostname()
        cluster_lbl = next(
            (str(cn.get("label") or "").strip() for cn in cluster_nodes if cn.get("ip") == target_node_ip and cn.get("label")),
            "",
        )
        node_label = str(
            t_lrec.get("name")
            or (hostname if target_node_ip == self_ip else "")
            or cluster_lbl
            or target_node_ip
        )

        host_hdr = str(self.headers.get("Host") or "").strip()
        if host_hdr:
            server_url = f"http://{host_hdr}"
        else:
            server_url = (os.environ.get("KORE_SERVER_URL") or f"http://{self_ip}:{PORT}").rstrip("/")

        self._json(200, {
            "ok": True,
            "server_url": server_url,
            "server_id": _get_server_id(),
            "version": KORE_VERSION,
            "protocol_version": PROTOCOL_VERSION,
            "api_revision": API_REVISION,
            "local_node_ip": self_ip,
            "target_node_ip": target_node_ip,
            "node_label": node_label,
            "hostname": hostname,
            "principal": self._who(),
            "in_kore_terminal": in_kore_terminal,
            "pane_known": pane_known,
            "session_id": session_id,
            "window_id": window_id,
            "block_id": block_id,
            "session_key": session_key,
            "session_name": session_name,
            "backend": backend,
            "provider": provider,
            "cluster_nodes_online": sum(1 for n in cluster_nodes if n.get("online")),
            "cluster_nodes": cluster_nodes,
        })

    def _resolve_endpoint(self, raw: bytes) -> None:
        """POST /api/kore/resolve {queries: [...], kinds?: [...], context?: {...}} (wb_read)."""
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        raw_queries = body.get("queries")
        if raw_queries is None and body.get("query") is not None:
            raw_queries = [body.get("query")]
        if not isinstance(raw_queries, list) or not raw_queries:
            self._json(400, {"ok": False, "error": "queries must be a non-empty array"})
            return
        queries = [str(q) for q in raw_queries[:128]]
        kinds = body.get("kinds") if isinstance(body.get("kinds"), list) else None
        context = body.get("context") if isinstance(body.get("context"), dict) else None
        status_code, payload = _resolve_targets(queries, kinds=kinds, context=context)
        self._json(status_code, payload)

    def _hosts_get_endpoint(self) -> None:
        """GET /api/kore/hosts — merged HostRegistry + live cluster worker nodes (wb_read)."""
        br = state_mod.bridge()
        self._json(200, {
            "ok": True,
            "server_id": _get_server_id(),
            "local_node_ip": str(br._local_node_ip() or "127.0.0.1"),
            "hosts": _merge_hosts_view(),
        })

    def _hosts_post_endpoint(self, raw: bytes) -> None:
        """POST /api/kore/hosts {op: add|edit|remove|check|pause|resume, ...} (wb_bearer)."""
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        op = str(body.get("op") or body.get("action") or "").strip().lower()
        br = state_mod.bridge()
        hreg = br.host_registry()

        if op in ("add", "edit"):
            alias = str(body.get("alias") or body.get("label") or body.get("name") or "").strip()
            if not alias:
                self._json(400, {"ok": False, "error": "alias is required"})
                return
            raw_eps = body.get("endpoints")
            if isinstance(raw_eps, list):
                endpoints = [str(e).strip() for e in raw_eps if str(e).strip()]
            elif body.get("endpoint"):
                endpoints = [str(body["endpoint"]).strip()]
            else:
                endpoints = []
            if op == "add" and not endpoints and not body.get("node_ip"):
                self._json(400, {"ok": False, "error": "endpoints or node_ip is required for add"})
                return
            try:
                ent = hreg.put_host(
                    alias,
                    endpoints,
                    node_ip=str(body.get("node_ip") or "").strip(),
                    server_id=str(body.get("server_id") or "").strip(),
                    suspended=body.get("suspended") if "suspended" in body else None,
                )
            except ValueError as exc:
                self._json(400, {"ok": False, "error": str(exc)})
                return
            self._json(200, {"ok": True, "op": op, "host": ent.to_dict(), "hosts": _merge_hosts_view()})
            return

        if op == "remove":
            alias = str(body.get("alias") or body.get("label") or body.get("target") or "").strip()
            if not alias:
                self._json(400, {"ok": False, "error": "alias is required for remove"})
                return
            removed = bool(hreg.remove_host(alias))
            self._json(200 if removed else 404, {"ok": removed, "op": "remove", "alias": alias, "removed": removed})
            return

        if op in ("pause", "suspend", "resume"):
            target = str(body.get("target") or body.get("alias") or body.get("node_ip") or "").strip()
            if not target:
                self._json(400, {"ok": False, "error": f"target/alias/node_ip is required for {op}"})
                return
            if op in ("pause", "suspend"):
                changed = bool(hreg.suspend_host(target))
            else:
                changed = bool(hreg.resume_host(target))
            if hasattr(koreops, "invalidate_alive_cache"):
                koreops.invalidate_alive_cache()
            _trigger_roster_broadcast(delay_s=0.0, force=True)
            self._json(200, {
                "ok": True,
                "op": "pause" if op in ("pause", "suspend") else "resume",
                "target": target,
                "changed": changed,
                "hosts": _merge_hosts_view(),
            })
            return

        if op == "check":
            from kore.multihost.ssh_bootstrap import resolve_best_endpoint  # noqa: PLC0415

            wanted = body.get("aliases")
            if isinstance(wanted, list):
                filter_set = {str(a).strip() for a in wanted if str(a).strip()}
            elif body.get("alias"):
                filter_set = {str(body["alias"]).strip()}
            else:
                filter_set = set()
            try:
                raw_to = _parse_finite_float(body.get("timeout_s"), 2.0, field="timeout_s")
            except (ValueError, TypeError, KeyError) as exc:
                self._json(400, {"ok": False, "error": str(exc)})
                return
            timeout_s = max(0.2, min(15.0, raw_to))
            hosts = _merge_hosts_view()
            targets = [h for h in hosts if not filter_set or h["alias"] in filter_set or h["node_ip"] in filter_set]

            def _probe_one(hrow: dict) -> dict:
                if hrow.get("suspended"):
                    return {"alias": hrow["alias"], "node_ip": hrow["node_ip"], "ok": False, "suspended": True, "endpoint": "", "attempts": []}
                if hrow.get("source") in ("local", "local+registry"):
                    ep = (hrow.get("endpoints") or [f"http://{hrow['node_ip']}:{PORT}"])[0]
                    return {"alias": hrow["alias"], "node_ip": hrow["node_ip"], "ok": True, "endpoint": ep, "attempts": [{"endpoint": ep, "ok": True, "detail": "local"}]}
                eps = list(hrow.get("endpoints") or [])
                if not eps:
                    return {"alias": hrow["alias"], "node_ip": hrow["node_ip"], "ok": bool(hrow.get("online")), "endpoint": "", "attempts": []}
                best, attempts = resolve_best_endpoint(eps, timeout=timeout_s)
                if best and hrow["alias"] in getattr(hreg, "_hosts", {}):
                    try:
                        with hreg._lock:
                            ent_u = hreg._hosts.get(hrow["alias"])
                            if ent_u is not None:
                                ent_u.last_endpoint = best
                                ent_u.updated_at = time.time()
                                hreg._save()
                    except Exception:  # noqa: BLE001
                        pass
                return {
                    "alias": hrow["alias"],
                    "node_ip": hrow["node_ip"],
                    "ok": best is not None,
                    "endpoint": best or "",
                    "attempts": attempts,
                }

            results: list[dict] = []
            if targets:
                with concurrent.futures.ThreadPoolExecutor(max_workers=min(8, len(targets))) as pool:
                    results = list(pool.map(_probe_one, targets))
            self._json(200, {"ok": True, "op": "check", "results": results})
            return

        self._json(400, {"ok": False, "error": f"unsupported hosts op: {op!r} (expected add|edit|remove|check|pause|resume)"})

    def _hosts_delete_endpoint(self, query: str, raw: bytes) -> None:
        """DELETE /api/kore/hosts?alias=... (or JSON {alias}) (wb_bearer)."""
        qs = parse_qs(query or "")
        alias = str((qs.get("alias") or qs.get("label") or [""])[0] or "").strip()
        if not alias and raw:
            try:
                body = json.loads(raw.decode("utf-8") or "{}")
                if isinstance(body, dict):
                    alias = str(body.get("alias") or body.get("label") or "").strip()
            except (UnicodeDecodeError, json.JSONDecodeError):
                pass
        if not alias:
            self._json(400, {"ok": False, "error": "alias is required"})
            return
        removed = bool(state_mod.bridge().host_registry().remove_host(alias))
        self._json(200 if removed else 404, {"ok": removed, "alias": alias, "removed": removed})

    def _clients_endpoint(self, one) -> None:
        """GET /api/kore/clients?session=&all=1 — live + 60s-grace clients (wb_read)."""
        include_lost = str(one("all", "1") or "1").strip().lower() not in ("0", "false", "no")
        sess_filter = str(one("session", "") or "").strip()
        owned_map = OWNERSHIP.owned_blocks_by_client()
        raw_clients = WS_SESSIONS.list_clients(include_lost=include_lost)
        out: list[dict] = []
        for cli in raw_clients:
            cid = cli["client_id"]
            own_list = owned_map.get(cid, [])
            owned_keys = [o["session_key"] for o in own_list]
            if sess_filter:
                matched = any(
                    k == sess_filter or k.endswith(f"/{sess_filter}") or k.endswith(f"/{koreops.full_name(sess_filter)}")
                    for k in owned_keys
                )
                if not matched:
                    continue
            out.append({
                **cli,
                "owned_blocks": owned_keys,
                "ownership": own_list,
            })
        self._json(200, {"ok": True, "clients": out, "count": len(out)})

    def _entities_endpoint(self, one) -> None:
        """GET /api/kore/entities?kind=&node_ip= — query EntityRegistry (wb_read)."""
        kind = str(one("kind", "") or "").strip().lower() or None
        node_ip = str(one("node_ip", "") or "").strip()
        ereg = _get_entity_registry()
        items = ereg.list_entities(kind=kind)
        if node_ip:
            filtered: list[dict] = []
            for rec in items:
                k = str(rec.get("key") or "")
                meta = rec.get("meta") if isinstance(rec.get("meta"), dict) else {}
                if k == node_ip or k.startswith(f"{node_ip}/") or str(meta.get("node_ip") or "") == node_ip:
                    filtered.append(rec)
            items = filtered
        self._json(200, {"ok": True, "entities": items, "count": len(items)})

    def _layout_op_endpoint(self, raw: bytes) -> None:
        """POST /api/kore/layout/op {op, params?, profile?, client_id?, ...} (wb_bearer)."""
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        op = str(body.get("op") or "").strip()
        if not op:
            self._json(400, {"ok": False, "error": "op is required"})
            return
        prof = str(body.get("profile") or "default").strip() or "default"
        origin_cid = str(body.get("client_id") or body.get("origin_client_id") or self._who())
        params = dict(body.get("params")) if isinstance(body.get("params"), dict) else {}
        for k, v in body.items():
            if k not in ("op", "params", "profile", "client_id", "origin_client_id") and k not in params:
                params[k] = v
        try:
            res = _apply_layout_op_atomic(op, params, profile=prof, origin_client_id=origin_cid)
        except (ValueError, TypeError, KeyError) as exc:
            self._json(400, {"ok": False, "error": str(exc)})
            return
        self._json(200, res)

    def _actions_endpoint(self, one) -> None:
        """GET /api/kore/actions?client_id= — self-describing action & block method catalog (wb_read)."""
        req_cid = str(one("client_id", "") or "").strip()
        target_ctx = WS_SESSIONS.pick_target_client(req_cid) if req_cid else WS_SESSIONS.pick_target_client("")
        client_actions = [dict(a) for a in _DEFAULT_CLIENT_ACTIONS_CATALOG]
        known_ids = {a["id"] for a in client_actions}
        resolved_cid = target_ctx.client_id if target_ctx is not None else ""
        if target_ctx is not None and target_ctx.actions:
            for adv in target_ctx.actions:
                if adv not in known_ids:
                    known_ids.add(adv)
                    client_actions.append({
                        "id": adv,
                        "scope": "client",
                        "summary": f"Client-advertised action {adv!r}.",
                        "schema": {"type": "object", "properties": {}},
                        "advertised": True,
                    })
        self._json(200, {
            "ok": True,
            "server_actions": [dict(a) for a in _SERVER_ACTIONS_CATALOG],
            "block_methods": [dict(a) for a in _BLOCK_METHODS_CATALOG],
            "client_actions": client_actions,
            "client_id": resolved_cid,
        })

    def _resolve_session_for_action(self, *, session_key: str, block_id: str, args: dict) -> tuple[str, str]:
        """Resolve `(node_ip, full_name)` from block_id / session_key / args."""
        br = state_mod.bridge()
        self_ip = str(br._local_node_ip() or "127.0.0.1")
        if args.get("node_ip") and args.get("name"):
            return str(args["node_ip"]).strip(), koreops.full_name(str(args["name"]).strip())
        for cand in (block_id, session_key, str(args.get("session_key") or ""), str(args.get("block_id") or "")):
            c = str(cand or "").strip()
            if not c:
                continue
            if "/" in c and not c.startswith(("block:", "session:", "window:")):
                nip, nm = c.split("/", 1)
                return nip.strip(), koreops.full_name(nm.strip())
            st_r, r_doc = _resolve_targets([c])
            if st_r == 200 and r_doc.get("resolved"):
                hit = r_doc["resolved"][0]
                if hit.get("node_ip") and hit.get("name"):
                    return str(hit["node_ip"]), koreops.full_name(str(hit["name"]))
        if args.get("name"):
            return self_ip, koreops.full_name(str(args["name"]).strip())
        return "", ""

    def _client_perform_endpoint(self, raw: bytes) -> None:
        """POST /api/kore/client/perform {client_id?, action, args?, session_key?, block_id?, timeout_ms?} (wb_bearer)."""
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        action = str(body.get("action") or "").strip()
        if not action:
            self._json(400, {"ok": False, "error": "action is required"})
            return
        args = body.get("args") if isinstance(body.get("args"), dict) else {}
        client_id = str(body.get("client_id") or "").strip()
        session_key = str(body.get("session_key") or "").strip()
        block_id = str(body.get("block_id") or "").strip()
        try:
            timeout_ms = _parse_strict_int(body.get("timeout_ms"), 15000, field="timeout_ms")
        except (ValueError, TypeError, KeyError) as exc:
            self._json(400, {"ok": False, "error": str(exc)})
            return
        timeout_s = max(0.1, min(300.0, timeout_ms / 1000.0))
        act_low = action.lower()

        # 1. Server actions: layout.*, session.*, cluster.*, ui.prompt
        if act_low.startswith("layout."):
            sub_op = act_low[len("layout."):]
            try:
                res = _apply_layout_op_atomic(
                    sub_op,
                    args,
                    profile=str(args.get("profile") or "default"),
                    origin_client_id=client_id or self._who(),
                )
            except (ValueError, TypeError, KeyError) as exc:
                self._json(400, {"ok": False, "error": str(exc)})
                return
            self._json(200, {"ok": True, "scope": "server", "action": action, "performed_by": "server", "result": res})
            return

        if act_low in ("session.list", "session.status", "session.rename", "session.start", "session.stop"):
            if act_low == "session.list":
                scan = str(args.get("scan") or "registry")
                res = _build_roster_snapshot(scan=scan, force=bool(args.get("force", False) or args.get("fresh", False)))
                self._json(200, {"ok": True, "scope": "server", "action": action, "performed_by": "server", "result": res})
                return
            nip, full_nm = self._resolve_session_for_action(session_key=session_key, block_id=block_id, args=args)
            if act_low == "session.status":
                if not (nip and full_nm):
                    self._json(400, {"ok": False, "error": "session target (session_key/block_id/node_ip+name) required"})
                    return
                res = koreops.read_verb("status", nip, full_nm, who=self._who())
                self._json(200, {"ok": True, "scope": "server", "action": action, "performed_by": "server", "result": res})
                return
            if act_low == "session.rename":
                label = str(args.get("label") or args.get("title") or "").strip()
                if not (nip and full_nm and label):
                    self._json(400, {"ok": False, "error": "session target and non-empty label are required"})
                    return
                try:
                    res = _session_title_set(f"{nip}/{full_nm}", label, source="user")
                except ValueError as exc:
                    self._json(400, {"ok": False, "error": str(exc)})
                    return
                _trigger_roster_broadcast(delay_s=0.0, force=True)
                self._json(200, {"ok": True, "scope": "server", "action": action, "performed_by": "server", "result": res})
                return
            if act_low in ("session.start", "session.stop"):
                verb = "start" if act_low == "session.start" else "stop"
                if verb == "start":
                    nip = nip or str(state_mod.bridge()._local_node_ip() or "127.0.0.1")
                    full_nm = full_nm or koreops.mint_session_name()
                if not (nip and full_nm):
                    self._json(400, {"ok": False, "error": "session target required"})
                    return
                _ALLOWED_SUBMIT_KWARGS = frozenset({
                    "cwd", "role", "command", "message", "key", "wait", "timeout",
                    "provider", "runtime", "view", "resume_id", "ephemeral",
                    "binary", "extra_args", "env", "model", "effort", "service_tier",
                    "permission_mode", "runtime_mode", "interaction_mode",
                    "sandbox", "profile_id", "origin",
                })
                pass_args = {k: v for k, v in args.items() if k in _ALLOWED_SUBMIT_KWARGS}
                if verb == "start":
                    pass_args = _resolve_start_profile_defaults(pass_args)
                    if (
                        str(pass_args.get("runtime") or "").strip().lower() == "structured"
                        and str(pass_args.get("provider") or "").strip().lower() == "shell"
                    ):
                        self._json(
                            400,
                            {"ok": False, "error": "structured runtime is not supported for shell; use native-pty or tmux"},
                        )
                        return
                try:
                    job_res = koreops.submit(verb, nip, full_nm, who=self._who(), **pass_args)
                except koreops.KoreOpsError as exc:
                    self._json(403, {"ok": False, "refused": str(exc)})
                    return
                except (ValueError, TypeError, KeyError) as exc:
                    self._json(400, {"ok": False, "error": str(exc)})
                    return
                _schedule_post_job_roster_refresh(job_res, verb=verb)
                self._json(200, {"ok": True, "scope": "server", "action": action, "performed_by": "server", "result": job_res})
                return

        if act_low == "cluster.status":
            res = {
                "roster": _build_roster_snapshot(scan="cluster", force=False),
                "sysinfo": _sysinfo(force=False),
            }
            self._json(200, {"ok": True, "scope": "server", "action": action, "performed_by": "server", "result": res})
            return

        if act_low == "cluster.hosts":
            self._json(200, {
                "ok": True,
                "scope": "server",
                "action": action,
                "performed_by": "server",
                "result": {"hosts": _merge_hosts_view()},
            })
            return

        if act_low == "ui.prompt":
            try:
                p_timeout = _parse_finite_float(args.get("timeout_s"), timeout_s, field="timeout_s")
                spec = BROKER.prompts.create(
                    mode=str(args.get("mode") or "input"),
                    title=str(args.get("title") or "Input required"),
                    placeholder=str(args.get("placeholder") or ""),
                    options=args.get("options") if isinstance(args.get("options"), list) else None,
                    default_value=str(args.get("default_value") or ""),
                    timeout_s=p_timeout,
                    session_key=session_key or str(args.get("session_key") or ""),
                )
            except (ValueError, TypeError, KeyError) as exc:
                self._json(400, {"ok": False, "error": str(exc)})
                return
            if args.get("wait") is False:
                self._json(202, {"ok": True, "scope": "server", "action": action, "performed_by": "server", "result": spec})
                return
            res = BROKER.prompts.wait(spec["prompt_id"], timeout_s=float(spec["timeout_s"]))
            self._json(200 if res.get("ok") else 408, {"ok": bool(res.get("ok")), "scope": "server", "action": action, "performed_by": "server", "result": res})
            return

        # 2. Block methods: terminal.*
        if act_low in (
            "terminal.clear",
            "terminal.reset",
            "terminal.process",
            "terminal.ports",
            "terminal.modes",
            "terminal.format",
            "terminal.program_status",
            "terminal.pwd",
        ):
            nip, full_nm = self._resolve_session_for_action(session_key=session_key, block_id=block_id, args=args)
            if not (nip and full_nm):
                if act_low == "terminal.ports":
                    nip = nip or str(state_mod.bridge()._local_node_ip() or "127.0.0.1")
                else:
                    self._json(400, {"ok": False, "error": f"{action} requires session_key, block_id, or node_ip+name"})
                    return
            skey = f"{nip}/{full_nm}" if full_nm else ""
            try:
                if act_low == "terminal.ports":
                    res = _list_ports_for_node(nip)
                elif act_low == "terminal.clear":
                    res = koreops.input_keys(nip, full_nm, who=self._who(), hex_keys="0c", echo=False)
                elif act_low == "terminal.reset":
                    res = koreops.input_keys(nip, full_nm, who=self._who(), hex_keys="1b 63", echo=False)
                elif act_low == "terminal.format":
                    fmt_mode = str(args.get("mode") or args.get("fmt") or "viewport")
                    lines_n = _qint(args.get("lines"), 120, 1, 50000)
                    ansi_on = bool(args.get("ansi", False))
                    try:
                        res = koreops.pty_format_slice(nip, full_nm, mode=fmt_mode, lines=lines_n, ansi=ansi_on)
                    except Exception:  # noqa: BLE001
                        res = koreops.read_verb("read", nip, full_nm, who=self._who(), lines=lines_n, ansi=ansi_on)
                else:
                    st_info = koreops.read_verb("status", nip, full_nm, who=self._who())
                    proj = EVENT_STORE.get_projection(skey) if hasattr(EVENT_STORE, "get_projection") else None
                    proj_d = proj if isinstance(proj, dict) else {}
                    acts = ACTIVITY.list_records(session_key=skey, include_idle=True)
                    if act_low == "terminal.process":
                        res = {
                            "ok": True,
                            "session_key": skey,
                            "fg_process": proj_d.get("fg_process") or st_info.get("fg_process") or "",
                            "fg_pid": proj_d.get("fg_pid") if proj_d.get("fg_pid") is not None else st_info.get("fg_pid"),
                            "state": st_info.get("state") or ("running" if st_info.get("tmux") else "exited"),
                            "backend": st_info.get("backend") or proj_d.get("runtime") or "",
                        }
                    elif act_low == "terminal.pwd":
                        cwd_val = proj_d.get("live_cwd") or st_info.get("live_cwd") or st_info.get("cwd") or proj_d.get("cwd") or ""
                        res = {"ok": True, "session_key": skey, "pwd": cwd_val, "live_cwd": cwd_val}
                    elif act_low == "terminal.modes":
                        res = {
                            "ok": True,
                            "session_key": skey,
                            "cols": int(st_info.get("cols") or 0),
                            "rows": int(st_info.get("rows") or 0),
                            "alt_screen": bool(st_info.get("alt", False)),
                            "cursor_visible": bool(st_info.get("cursor_vis", True)),
                            "backend": st_info.get("backend") or "",
                        }
                    else:  # terminal.program_status
                        res = {
                            "ok": True,
                            "session_key": skey,
                            "provider": proj_d.get("detected_provider") or proj_d.get("provider") or st_info.get("provider") or "",
                            "state": acts[0]["state"] if acts else (st_info.get("state") or "idle"),
                            "activities": acts,
                        }
            except koreops.KoreOpsError as exc:
                self._json(403, {"ok": False, "refused": str(exc)})
                return
            self._json(200, {"ok": True, "scope": "block", "action": action, "performed_by": "server", "result": res})
            return

        # 3. Browser client actions via WS client_action -> client_action_reply RPC
        target_ctx = WS_SESSIONS.pick_target_client(client_id)
        if target_ctx is None:
            msg = (
                f"target client {client_id!r} not connected"
                if client_id
                else "no connected browser client available to perform client action"
            )
            self._json(404, {"ok": False, "code": "no_client", "error": msg})
            return

        try:
            created = BROKER.publish_client_action(
                target_ctx.client_id,
                action,
                args,
                session_key=session_key,
                block_id=block_id,
                timeout_s=timeout_s,
            )
        except ValueError as exc:
            self._json(400, {"ok": False, "error": str(exc)})
            return

        # If client connected via /ws without control subscription yet, deliver directly once.
        if not target_ctx.control_subscribed and callable(target_ctx.send_fn):
            try:
                target_ctx.send_fn({"t": "client_action", **created})
            except Exception:  # noqa: BLE001
                pass

        res = BROKER.wait_client_action(created["call_id"], timeout_s=timeout_s)
        if res.get("timed_out"):
            self._json(504, {**res, "scope": "client", "action": action})
            return
        self._json(200 if res.get("ok") else 400, {**res, "scope": "client", "action": action})

    def _fs_tar_get_endpoint(self, one) -> None:
        """GET /api/kore/fs/tar?path=&node_ip=&gzip=1 — recursive tar download (wb_read)."""
        br = state_mod.bridge()
        self_ip = str(br._local_node_ip() or "127.0.0.1")
        node_ip = str(one("node_ip") or self_ip).strip() or self_ip
        src_path = str(one("path") or "").strip()
        use_gzip = str(one("gzip", "1") or "1").strip().lower() not in ("0", "false", "no")
        if not src_path:
            self._json(400, {"ok": False, "error": "path is required"})
            return
        try:
            koreops.validate_node_gate(koreops.policy(), node_ip)
        except koreops.KoreOpsError as exc:
            self._json(403, {"ok": False, "refused": str(exc)})
            return

        try:
            if node_ip == self_ip:
                tar_bytes, count = _build_tar_bytes(src_path, use_gzip=use_gzip)
            else:
                # Remote node: pack via existing read-only koreops.fs_list + fs_readb
                if "\x00" in src_path or ".." in src_path.replace("\\", "/").split("/"):
                    raise PermissionError(f"tar source denied (invalid path): {src_path!r}")
                if _is_tar_denied_path(src_path, is_dir=False) or _is_tar_denied_path(src_path, is_dir=True):
                    raise PermissionError(f"tar source denied by security policy: {src_path!r}")
                bio = io.BytesIO()
                mode = "w:gz" if use_gzip else "w"
                count = 0
                total_sz = 0
                with tarfile.open(fileobj=bio, mode=mode) as tf:
                    def _read_remote_file(fpath: str) -> bytes:
                        nonlocal total_sz
                        chunks = bytearray()
                        off = 0
                        first = True
                        while True:
                            rd = koreops.fs_readb(node_ip, fpath, offset=off, length=262144)
                            if not isinstance(rd, dict) or not rd.get("ok"):
                                if first:
                                    raise FileNotFoundError(str((rd or {}).get("error") or f"cannot read {fpath}"))
                                break
                            if first and rd.get("size") is not None:
                                try:
                                    if total_sz + int(rd["size"]) > _TAR_MAX_BYTES:
                                        raise ValueError("tar archive exceeds 256 MiB limit")
                                except (TypeError, ValueError) as exc:
                                    if "256 MiB" in str(exc):
                                        raise
                            first = False
                            b64 = rd.get("data") or rd.get("b64") or rd.get("data_b64") or ""
                            part = base64.b64decode(b64) if b64 else b""
                            if not part:
                                break
                            chunks.extend(part)
                            total_sz += len(part)
                            if total_sz > _TAR_MAX_BYTES:
                                raise ValueError("tar archive exceeds 256 MiB limit")
                            off += len(part)
                            if rd.get("eof") or len(part) < 262144:
                                break
                        return bytes(chunks)

                    def _walk_remote(cur_path: str, rel_prefix: str, initial_list: dict | None = None) -> None:
                        nonlocal count
                        lst = initial_list if initial_list is not None else koreops.fs_list(node_ip, cur_path, hidden=True)
                        if not isinstance(lst, dict) or not lst.get("ok"):
                            raise FileNotFoundError(str((lst or {}).get("error") or f"cannot list {cur_path}"))
                        for ent in lst.get("entries") or []:
                            if not isinstance(ent, dict):
                                continue
                            ename = str(ent.get("name") or "")
                            if not ename or ename in (".", ".."):
                                continue
                            epath = f"{cur_path.rstrip('/')}/{ename}"
                            erel = f"{rel_prefix}/{ename}" if rel_prefix else ename
                            ekind = str(ent.get("kind") or ent.get("type") or "").strip().lower()
                            is_symlink = ("target" in ent) or (ekind == "link")
                            is_dir = (ekind == "dir") or bool(ent.get("is_dir"))
                            # Skip symlinks (prevents symlink loops & escaping root)
                            if is_symlink:
                                continue
                            if _is_tar_denied_path(epath, is_dir=is_dir) or _is_tar_denied_path(erel, is_dir=is_dir):
                                continue
                            if is_dir:
                                ti = tarfile.TarInfo(name=erel)
                                ti.type = tarfile.DIRTYPE
                                ti.mode = 0o755
                                tf.addfile(ti)
                                count += 1
                                if count > _TAR_MAX_MEMBERS:
                                    raise ValueError("tar archive exceeds max member count")
                                _walk_remote(epath, erel)
                            elif ekind in ("file", "reg", ""):
                                try:
                                    data_b = _read_remote_file(epath)
                                except FileNotFoundError:
                                    continue
                                ti = tarfile.TarInfo(name=erel)
                                ti.size = len(data_b)
                                ti.mode = 0o644
                                tf.addfile(ti, io.BytesIO(data_b))
                                count += 1
                                if count > _TAR_MAX_MEMBERS:
                                    raise ValueError("tar archive exceeds max member count")

                    root_list = koreops.fs_list(node_ip, src_path, hidden=True)
                    if isinstance(root_list, dict) and root_list.get("ok"):
                        _walk_remote(src_path, "", initial_list=root_list)
                    else:
                        # Single remote file fallback
                        data_b = _read_remote_file(src_path)
                        arc_name = posixpath.basename(src_path.rstrip("/")) or "file"
                        ti = tarfile.TarInfo(name=arc_name)
                        ti.size = len(data_b)
                        ti.mode = 0o644
                        tf.addfile(ti, io.BytesIO(data_b))
                        count = 1
                tar_bytes = bio.getvalue()
        except PermissionError as exc:
            self._json(403, {"ok": False, "error": str(exc)})
            return
        except FileNotFoundError as exc:
            self._json(404, {"ok": False, "error": str(exc)})
            return
        except (ValueError, OSError, tarfile.TarError) as exc:
            self._json(400, {"ok": False, "error": str(exc)})
            return

        ctype = "application/gzip" if use_gzip else "application/x-tar"
        self._send(200, tar_bytes, ctype, headers={"X-Kore-Tar-Members": str(count)})

    def _fs_tar_post_endpoint(self, query: str, raw: bytes) -> None:
        """POST /api/kore/fs/tar?dest=&node_ip= — atomic validated tar upload & extract (wb_bearer)."""
        qs = parse_qs(query or "")
        dest = str((qs.get("dest") or [self.headers.get("X-Kore-Dest", "")])[0] or "").strip()
        node_ip = str((qs.get("node_ip") or [self.headers.get("X-Kore-Node-Ip", "")])[0] or "").strip()
        ctype = (self.headers.get("Content-Type") or "").lower()
        tar_bytes = raw

        if "application/json" in ctype:
            try:
                body = json.loads(raw.decode("utf-8") or "{}")
            except (UnicodeDecodeError, json.JSONDecodeError) as exc:
                self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
                return
            if not isinstance(body, dict):
                self._json(400, {"ok": False, "error": "body must be a JSON object"})
                return
            dest = str(body.get("dest") or dest).strip()
            node_ip = str(body.get("node_ip") or node_ip).strip()
            b64 = str(body.get("tar_b64") or body.get("data_b64") or "").strip()
            if not b64:
                self._json(400, {"ok": False, "error": "tar_b64 is required for JSON tar upload"})
                return
            try:
                tar_bytes = base64.b64decode(b64)
            except Exception as exc:  # noqa: BLE001
                self._json(400, {"ok": False, "error": f"invalid base64 tar payload: {exc}"})
                return

        if not dest:
            self._json(400, {"ok": False, "error": "dest query parameter or JSON field is required"})
            return
        if not tar_bytes:
            self._json(400, {"ok": False, "error": "empty tar archive body"})
            return

        br = state_mod.bridge()
        self_ip = str(br._local_node_ip() or "127.0.0.1")
        node_ip = node_ip or self_ip
        try:
            koreops.validate_node_gate(koreops.policy(), node_ip)
        except koreops.KoreOpsError as exc:
            self._json(403, {"ok": False, "refused": str(exc)})
            return

        try:
            if node_ip == self_ip:
                res = _extract_tar_atomic(tar_bytes, dest)
            else:
                # Validate tar members strictly in memory WITHOUT checking server-local cwd_roots
                clean_dest = _validate_remote_tar_path(dest)
                bio = io.BytesIO(tar_bytes)
                extracted_files: list[str] = []
                pol_fs = (koreops.policy().get("fs") or {}) if hasattr(koreops, "policy") else {}
                try:
                    chunk_sz = max(1024, min(49152, int(pol_fs.get("put_chunk_bytes", 49152))))
                except (TypeError, ValueError):
                    chunk_sz = 49152
                created_dirs: set[str] = set()

                def _ensure_remote_dir(dpath: str) -> None:
                    norm_d = posixpath.normpath(dpath)
                    if not norm_d or norm_d in ("/", ".") or norm_d in created_dirs:
                        return
                    # Ensure intermediate parents under clean_dest exist first
                    if norm_d != clean_dest and norm_d.startswith(clean_dest.rstrip("/") + "/"):
                        _ensure_remote_dir(posixpath.dirname(norm_d))
                    r_mk = koreops.fs_write(node_ip, "mkdir", {"path": norm_d}, who=self._who())
                    if isinstance(r_mk, dict) and r_mk.get("ok"):
                        created_dirs.add(norm_d)
                        return
                    err_s = str((r_mk or {}).get("error") or "")
                    if any(tok in err_s.lower() for tok in ("exist", "已存在")):
                        created_dirs.add(norm_d)
                        return
                    raise OSError(err_s or f"remote mkdir failed: {norm_d}")

                with tarfile.open(fileobj=bio, mode="r:*") as tf:
                    validated, total_bytes = _validate_tar_members(tf, clean_dest, validate_local=False)
                    _ensure_remote_dir(clean_dest)
                    for member, rel_clean in validated:
                        target_p = f"{clean_dest.rstrip('/')}/{rel_clean}"
                        if member.isdir():
                            _ensure_remote_dir(target_p)
                        elif member.isreg():
                            _ensure_remote_dir(posixpath.dirname(target_p))
                            src_f = tf.extractfile(member)
                            first_chunk = True
                            while True:
                                chunk_b = src_f.read(chunk_sz) if src_f is not None else b""
                                if not chunk_b and not first_chunk:
                                    break
                                r_put = koreops.fs_write(
                                    node_ip,
                                    "put",
                                    {
                                        "path": target_p,
                                        "data": base64.b64encode(chunk_b).decode("ascii"),
                                        "append": not first_chunk,
                                    },
                                    who=self._who(),
                                )
                                if not (isinstance(r_put, dict) and r_put.get("ok")):
                                    raise OSError(
                                        str((r_put or {}).get("error") or f"remote put failed: {target_p}")
                                    )
                                first_chunk = False
                                if not chunk_b:
                                    break
                            extracted_files.append(rel_clean)
                res = {
                    "ok": True,
                    "dest": clean_dest,
                    "extracted": len(validated),
                    "files": extracted_files,
                    "bytes": total_bytes,
                }
        except PermissionError as exc:
            self._json(403, {"ok": False, "code": "tar_rejected", "error": str(exc)})
            return
        except (ValueError, tarfile.TarError, OSError) as exc:
            self._json(400, {"ok": False, "error": f"invalid tar archive: {exc}"})
            return

        self._json(200, res)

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
                with _SHARE_MSGS_MU:
                    s_msg = _SHARE_MSGS.get(j["id"], "")
                self._json(200, self._share_job_view({**j, "_message": s_msg}))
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
            with _SHARE_MSGS_MU:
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
        _trigger_roster_broadcast(delay_s=0.0, force=True)
        self._json(200, {"ok": True, "labels": labels})

    def _session_title_endpoint(self, raw: bytes) -> None:
        """POST /api/kore/session/title {node_ip, name, title, source?: 'user'|'llm'}."""
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            self._json(400, {"ok": False, "error": f"bad JSON body: {exc}"})
            return
        if not isinstance(body, dict):
            self._json(400, {"ok": False, "error": "body must be a JSON object"})
            return
        skey = str(body.get("session_key") or "").strip()
        node_ip = str(body.get("node_ip") or "").strip()
        name = str(body.get("name") or "").strip()
        if skey and "/" in skey and not (node_ip and name):
            node_ip, name = skey.split("/", 1)
        if not node_ip or not name:
            self._json(400, {"ok": False, "error": "node_ip and name (or session_key) are required"})
            return
        full_nm = koreops.full_name(name)
        eff_key = f"{node_ip}/{full_nm}"
        title = str(body.get("title") or "")
        source = str(body.get("source") or "user").strip().lower() or "user"
        try:
            saved = _session_title_set(eff_key, title, source=source)
        except ValueError as exc:
            self._json(400, {"ok": False, "error": str(exc)})
            return
        _trigger_roster_broadcast(delay_s=0.0, force=True)
        self._json(200, {
            "ok": True,
            "node_ip": node_ip,
            "name": full_nm,
            **saved,
        })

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

    def _node_action_cmd(
        self,
        target: str,
        action: str,
        self_ip: str,
        version: str,
        *,
        reverse: bool = False,
    ) -> str:
        """The FIXED command for a lifecycle action, detached from the agent/board it replaces.

        `kore upgrade` only swaps files on disk; the restart that follows is what applies them.
        The whole thing is `setsid`-detached with a 1s delay so SIGTERM'ing the current agent /
        board — which is servicing this very call — cannot take the relaunch down with it. No
        request text enters the command except a semver-validated `version`.

        SECURITY: Never embed plaintext `KORE_AGENT_TOKEN` into the command string (which is
        recorded in `audit.jsonl` and visible in remote `sh -c` `/proc/<pid>/cmdline`). Instead
        read the token from the running agent's inherited `$KORE_AGENT_TOKEN` env var (falling
        back to `0600` `$HOME/.kore/agent.env` / `$HOME/.kore/agent.token`), quote all dynamic
        arguments, and preserve `--reverse` for reverse-WS worker nodes."""
        q_server = shlex.quote(f"{self_ip}:{PORT}")
        rev_flag = " --reverse" if reverse else ""
        token_loader = (
            'if [ -z "${KORE_AGENT_TOKEN:-}" ] && [ -f "$HOME/.kore/agent.env" ]; then '
            'set -a; . "$HOME/.kore/agent.env"; set +a; fi; '
            'if [ -z "${KORE_AGENT_TOKEN:-}" ] && [ -f "$HOME/.kore/agent.token" ]; then '
            'KORE_AGENT_TOKEN=$(cat "$HOME/.kore/agent.token"); fi; '
            'export KORE_AGENT_TOKEN'
        )
        join = (
            f'{token_loader}; kore client --server {q_server} --token "$KORE_AGENT_TOKEN"{rev_flag}'
            if KORE_AGENT_TOKEN
            else ""
        )
        ver = f" --version {shlex.quote(version)}" if version else ""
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
        if action in ("config", "start", "pair"):
            dpol_refuse = _enforce_device_policy("remote")
            if dpol_refuse:
                self._json(403, {"ok": False, "refused": dpol_refuse})
                return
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
        is_reverse = False
        if target == "node":
            try:
                hub_na = _get_reverse_hub()
                if hub_na is not None and hub_na.has_node(node_ip):
                    is_reverse = True
                else:
                    br_na = state_mod.bridge()
                    ag_map = br_na.agents_load() if hasattr(br_na, "agents_load") else {}
                    ag_rec = ag_map.get(node_ip) if isinstance(ag_map, dict) else None
                    if isinstance(ag_rec, dict) and (
                        bool(ag_rec.get("reverse")) or str(ag_rec.get("agent_url") or "").startswith("reverse://")
                    ):
                        is_reverse = True
            except Exception:  # noqa: BLE001
                is_reverse = False
        cmd = self._node_action_cmd(target, action, self_ip, version, reverse=is_reverse)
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
        dpol_refuse = _enforce_device_policy("agent", node_ip=node_ip)
        if dpol_refuse:
            self._json(403, {"ok": False, "refused": dpol_refuse})
            return
        reachable, reach_error = _probe_agent(node_ip, agent_url,
                                              f"{body.get('pid')}:{body.get('started_at')}")
        rec, changed = _agents_register_with_diff(
            node_ip,
            agent_url,
            sessions if isinstance(sessions, list) else [],
            {
                "reachable": reachable,
                "reach_error": reach_error,
                "hostname": str(body.get("hostname") or "")[:64],
                "server_id": str(body.get("server_id") or "")[:64],
                # the agent's own process identity — surfaced on the roster node
                # so the dashboard can confirm a "restart agent" actually bounced
                # it (started_at changes when the agent process is replaced).
                "started_at": body.get("started_at"),
                "pid": body.get("pid"),
            },
        )
        if changed:
            _trigger_roster_broadcast(delay_s=0.0, force=True)
        self._json(200, {"ok": True, "node_ip": node_ip, "record": rec,
                         "reachable": reachable, "reach_error": reach_error})

    def _fault(self) -> None:
        """500 的出口：traceback 进 stderr（日志里要看得到），回给调用方的只有一个短编号。"""
        ref = secrets.token_hex(4)
        sys.stderr.write(f"[workbench] error ref={ref}\n" + traceback.format_exc())
        # Never inject raw HTTP 500 bytes onto an already-upgraded RFC 6455 WebSocket!
        if getattr(self, "_ws_upgraded", False):
            self.close_connection = True
            return
        try:
            self._json(500, {"error": "internal error", "ref": ref})
        except OSError:
            self.close_connection = True


def _decode_chunked_http(raw: bytes, *, max_bytes: int = WVIEW_MAX) -> bytes:
    """Pure-stdlib HTTP/1.1 `Transfer-Encoding: chunked` body decoder."""
    out = bytearray()
    pos = 0
    n = len(raw)
    while pos < n and len(out) < max_bytes:
        eol = raw.find(b"\r\n", pos)
        if eol < 0:
            break
        size_line = raw[pos:eol].split(b";", 1)[0].strip()
        try:
            chunk_len = int(size_line, 16)
        except ValueError:
            break
        pos = eol + 2
        if chunk_len == 0:
            break
        take = min(chunk_len, max_bytes - len(out))
        out.extend(raw[pos:pos + take])
        pos += chunk_len
        if raw[pos:pos + 2] == b"\r\n":
            pos += 2
    return bytes(out)


def _publish_reverse_proxy_url(bound_port: int, *, bind_host: str = "") -> str:
    """Publish `http://127.0.0.1:<port>` to env and `$KORE_RUNTIME_DIR/reverse_proxy.url` (0600),
    and export `KORE_SERVER_URL`, `KORE_SERVER`, and `KORE_WB_TOKEN` into the server process env
    so child `koreops`/`kore-bridge` workers always have them for tmux & native-pty spawns."""
    if bound_port <= 0:
        return ""
    url = f"http://127.0.0.1:{int(bound_port)}"
    os.environ["KORE_REVERSE_PROXY_URL"] = url
    host_clean = str(bind_host or "").strip()
    if host_clean in ("127.0.0.1", "::1", "localhost"):
        server_url = url
    else:
        self_ip = ""
        try:
            self_ip = str(state_mod.bridge()._local_node_ip() or "").strip()
        except Exception:  # noqa: BLE001
            self_ip = ""
        server_url = f"http://{self_ip}:{int(bound_port)}" if self_ip else url
    if not (os.environ.get("KORE_SERVER_URL") or "").strip():
        os.environ["KORE_SERVER_URL"] = server_url
    if not (os.environ.get("KORE_SERVER") or "").strip():
        os.environ["KORE_SERVER"] = os.environ["KORE_SERVER_URL"]
    if TOKEN and not (os.environ.get("KORE_WB_TOKEN") or "").strip():
        os.environ["KORE_WB_TOKEN"] = TOKEN
    try:
        uid = os.getuid()
    except AttributeError:
        uid = 0
    rt_dir = (os.environ.get("KORE_RUNTIME_DIR") or "").strip() or os.path.join(
        tempfile.gettempdir(), f"kore-{uid}"
    )
    abs_rt = os.path.abspath(os.path.expanduser(rt_dir))
    try:
        os.makedirs(abs_rt, mode=0o700, exist_ok=True)
        target = os.path.join(abs_rt, "reverse_proxy.url")
        tmp = os.path.join(abs_rt, f".reverse_proxy.{os.getpid()}.{secrets.token_hex(4)}.tmp")
        fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0), 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(url + "\n")
            fh.flush()
        os.replace(tmp, target)
    except OSError:
        pass
    return url


class Server(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True
    # listen() backlog. The stdlib default is 5: a page load from a few browsers plus client
    # heartbeats overflows it, and the kernel then silently drops SYNs — the peer retries
    # after 1s/3s/7s, which reads as random multi-second stalls or "Connection timed out".
    request_queue_size = 128

    def server_bind(self) -> None:
        super().server_bind()
        try:
            bind_host = str(self.server_address[0] or "") if self.server_address else ""
            _publish_reverse_proxy_url(int(self.server_address[1]), bind_host=bind_host)
        except Exception:  # noqa: BLE001
            pass

    def handle_error(self, request, client_address) -> None:
        exc = sys.exc_info()[1]
        if isinstance(exc, (BrokenPipeError, ConnectionResetError, ConnectionAbortedError, TimeoutError)):
            return
        if isinstance(exc, OSError) and exc.errno in (
            errno.EPIPE, errno.ECONNRESET, errno.ECONNABORTED,
            errno.EHOSTUNREACH, errno.ENETUNREACH, errno.ETIMEDOUT,
        ):
            return
        super().handle_error(request, client_address)


if __name__ == "__main__":
    extra = [p for p in ALSO if p != PORT]
    sys.stderr.write(
        f"[workbench] listening on http://{HOST}:{PORT} (token auth; token in {TOKEN_FILE})"
        + (f" + also {extra} (same process, same state)\n" if extra else "\n")
    )
    # Opt-in user event hooks (`KORE_ENABLE_EVENT_HOOKS=1`, `~/.kore/hooks/init.py`)
    try:
        _loaded_hooks = BROKER.load_user_hooks()
        if _loaded_hooks:
            sys.stderr.write(f"[workbench] loaded user event hooks: {_loaded_hooks}\n")
    except Exception as _exc:  # noqa: BLE001
        sys.stderr.write(f"[workbench] user event hook load skipped: {_exc}\n")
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
    # Auto-start managed tunnel if user enabled remote_access.auto_start (gated by DevicePolicy!)
    try:
        _rcfg = _config_load().get("remote_access") or {}
        if _rcfg.get("auto_start") and _rcfg.get("mode") in ("ssh_reverse", "cloudflared"):
            _dpol_ref = _enforce_device_policy("remote")
            if _dpol_ref:
                sys.stderr.write(f"[workbench] remote tunnel auto_start blocked by device policy: {_dpol_ref}\n")
            else:
                TUNNEL.start(_rcfg)
    except Exception as _exc:  # noqa: BLE001
        sys.stderr.write(f"[workbench] remote tunnel auto_start skipped: {_exc}\n")
    # 副口在守护线程里 serve_forever：主口留在主线程，Ctrl-C / SIGTERM 的行为一个字不变，
    # 副口跟着进程一起走（daemon=True），不会把一个空壳监听留在那儿骗 health 探针。
    primary_srv = Server((HOST, PORT), Handler)
    for p in extra:
        threading.Thread(target=Server((HOST, p), Handler).serve_forever,
                         name=f"listen-{p}", daemon=True).start()
    primary_srv.serve_forever()
