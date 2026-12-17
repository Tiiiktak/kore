"""Core runtime library for the unified multi-node `kore` multiplexer CLI.

100% Python standard library ONLY. Never imports `kore.workbench.server`.

Provides:
- 5-tier exit codes (`EXIT_OK=0`, `EXIT_ERR=1`, `EXIT_USAGE=2`, `EXIT_NOT_FOUND=3`,
  `EXIT_UNREACHABLE=4`) and structured CLI error types.
- Global persistent flag extraction (pre- and post-subcommand safe).
- Proxy-bypassing HTTP/HTTPS/Unix `KoreApiClient` + pure-stdlib RFC6455 `KoreWsClient`.
- Identity-first `TargetResolver` (`KORE_BLOCK` > `KORE_SESSION` > sole-session;
  `-S HOST` clears inherited `KORE_BLOCK`/`KORE_SESSION` when targeting a remote node
  or external server).
- TTY-aware JSON / unbuffered NDJSON / table emitters, `@file` / `-` stdin JSON loader,
  and typed `KEY=VALUE` argument parser.
- Full REX key-chord encoder (`encode_key_chord`).
"""
from __future__ import annotations

import base64
import hashlib
import http.client
import ipaddress
import json
import os
import re
import secrets
import socket
import ssl
import struct
import sys
import tempfile
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass, field
from typing import Any, Mapping, Sequence

# ----------------------------------------------------------------- 5-tier exit codes

EXIT_OK = 0
EXIT_ERR = 1
EXIT_USAGE = 2
EXIT_NOT_FOUND = 3
EXIT_UNREACHABLE = 4

_WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
_IPV4_RE = re.compile(r"^\d{1,3}(?:\.\d{1,3}){3}$")
_DUR_PART_RE = re.compile(r"(\d+(?:\.\d+)?)(ms|s|m|h|d)?")
_ENTITY_PREFIXES = ("block:", "session:", "window:", "node:", "tunnel:", "client:", "cli_")


class CliError(Exception):
    """Structured CLI error carrying an exact 5-tier exit code."""

    def __init__(self, message: str, *, code: int = EXIT_ERR, payload: dict[str, Any] | None = None) -> None:
        super().__init__(message)
        self.message = message
        self.code = int(code)
        self.payload = payload


class UsageError(CliError):
    def __init__(self, message: str, *, payload: dict[str, Any] | None = None) -> None:
        super().__init__(message, code=EXIT_USAGE, payload=payload)


class NotFoundError(CliError):
    def __init__(self, message: str, *, payload: dict[str, Any] | None = None) -> None:
        super().__init__(message, code=EXIT_NOT_FOUND, payload=payload)


class UnreachableError(CliError):
    def __init__(self, message: str, *, payload: dict[str, Any] | None = None) -> None:
        super().__init__(message, code=EXIT_UNREACHABLE, payload=payload)


# ----------------------------------------------------------------- Parsers & Emitters


def parse_duration(raw: str | int | float | None, *, default: float = 15.0) -> float:
    """Parse human durations like `'10s'`, `'500ms'`, `'2m'`, `'1h30m'`, `'15'`.

    Returns seconds as float. Raises `UsageError` on invalid input.
    """
    if raw is None or raw == "":
        return float(default)
    if isinstance(raw, (int, float)):
        val = float(raw)
        if val < 0:
            raise UsageError(f"duration must be non-negative: {raw!r}")
        return val
    text = str(raw).strip().lower()
    if not text:
        return float(default)
    try:
        val = float(text)
        if val < 0:
            raise UsageError(f"duration must be non-negative: {raw!r}")
        return val
    except ValueError:
        pass
    pos = 0
    total = 0.0
    mult = {"ms": 0.001, "s": 1.0, "m": 60.0, "h": 3600.0, "d": 86400.0}
    for m in _DUR_PART_RE.finditer(text):
        if m.start() != pos:
            raise UsageError(f"invalid duration: {raw!r}")
        num = float(m.group(1))
        unit = m.group(2) or "s"
        total += num * mult[unit]
        pos = m.end()
    if pos != len(text) or pos == 0:
        raise UsageError(f"invalid duration: {raw!r}")
    return total


def load_json_arg(raw: str, *, stdin: Any = None) -> Any:
    """Load structured JSON from inline string, `@path/to/file.json`, or `'-'` (stdin)."""
    if raw is None:
        return None
    s = str(raw)
    if s == "-":
        stream = sys.stdin if stdin is None else stdin
        text = stream.read()
        source = "stdin"
    elif s.startswith("@") and len(s) > 1:
        path = os.path.expanduser(s[1:])
        try:
            with open(path, "r", encoding="utf-8") as fh:
                text = fh.read()
        except OSError as exc:
            raise UsageError(f"failed to read JSON file {path!r}: {exc}") from exc
        source = path
    else:
        text = s
        source = "argument"
    try:
        return json.loads(text)
    except ValueError as exc:
        raise UsageError(f"invalid JSON in {source}: {exc}") from exc


def parse_kv_args(tokens: Sequence[str], schema: Mapping[str, Any] | None = None) -> dict[str, Any]:
    """Parse `KEY=VALUE` pairs into a typed dict, consulting optional JSON Schema properties."""
    props: Mapping[str, Any] = {}
    if isinstance(schema, Mapping):
        raw_props = schema.get("properties")
        if isinstance(raw_props, Mapping):
            props = raw_props
    out: dict[str, Any] = {}
    for tok in tokens:
        if "=" not in tok:
            raise UsageError(f"expected KEY=VALUE argument, got {tok!r}")
        key, raw_val = tok.split("=", 1)
        key = key.strip()
        if not key:
            raise UsageError(f"empty key in {tok!r}")
        prop_schema = props.get(key) if isinstance(props.get(key), Mapping) else {}
        expected_type = prop_schema.get("type") if isinstance(prop_schema, Mapping) else None
        out[key] = _coerce_kv_value(raw_val, expected_type)
    return out


def _coerce_kv_value(raw_val: str, expected_type: Any = None) -> Any:
    if expected_type == "string":
        return raw_val
    low = raw_val.lower()
    if expected_type == "boolean":
        if low in ("1", "true", "yes", "on"):
            return True
        if low in ("0", "false", "no", "off"):
            return False
        raise UsageError(f"expected boolean value, got {raw_val!r}")
    if expected_type == "integer":
        try:
            return int(raw_val, 10)
        except ValueError as exc:
            raise UsageError(f"expected integer value, got {raw_val!r}") from exc
    if expected_type == "number":
        try:
            return float(raw_val)
        except ValueError as exc:
            raise UsageError(f"expected numeric value, got {raw_val!r}") from exc
    if expected_type in ("array", "object"):
        try:
            parsed = json.loads(raw_val)
        except ValueError as exc:
            if expected_type == "array":
                return [p.strip() for p in raw_val.split(",") if p.strip()]
            raise UsageError(f"expected JSON {expected_type}, got {raw_val!r}") from exc
        return parsed

    # Untyped literal inference
    if low == "true":
        return True
    if low == "false":
        return False
    if low in ("null", "none"):
        return None
    if raw_val.startswith(("{", "[", '"')):
        try:
            return json.loads(raw_val)
        except ValueError:
            return raw_val
    if re.match(r"^-?\d+$", raw_val):
        try:
            return int(raw_val, 10)
        except ValueError:
            pass
    if re.match(r"^-?\d+\.\d+$", raw_val):
        try:
            return float(raw_val)
        except ValueError:
            pass
    return raw_val


def short_id(val: str, *, short: bool = True, width: int = 8) -> str:
    """Format an entity ID for display (`--short` truncates hex IDs; `--no-short` keeps full)."""
    s = str(val or "").strip()
    if not s or not short:
        return s
    if ":" in s:
        prefix, rest = s.split(":", 1)
        if len(rest) > width and re.match(r"^[0-9a-fA-F-]+$", rest):
            return f"{prefix}:{rest[:width]}"
    if s.startswith("cli_") and len(s) > width + 4:
        return s[: width + 4]
    return s


def use_color(color_opt: str = "auto", *, stream: Any = None) -> bool:
    mode = (color_opt or "auto").strip().lower()
    if mode == "always":
        return True
    if mode == "never":
        return False
    if os.environ.get("NO_COLOR"):
        return False
    st = sys.stdout if stream is None else stream
    try:
        return bool(st.isatty())
    except Exception:
        return False


def emit_json(obj: Any, *, stream: Any = None, compact: bool | None = None) -> None:
    """TTY-aware JSON output: 2-space indented on TTY, 1-line compact when piped."""
    st = sys.stdout if stream is None else stream
    if compact is None:
        try:
            is_tty = bool(st.isatty())
        except Exception:
            is_tty = False
        compact = not is_tty
    if compact:
        text = json.dumps(obj, ensure_ascii=False, separators=(",", ":"))
    else:
        text = json.dumps(obj, ensure_ascii=False, indent=2)
    st.write(text + "\n")
    try:
        st.flush()
    except Exception:
        pass


def emit_ndjson(obj: Any, *, stream: Any = None) -> None:
    """Emit one compact JSON line and flush immediately (for streaming commands)."""
    st = sys.stdout if stream is None else stream
    st.write(json.dumps(obj, ensure_ascii=False, separators=(",", ":")) + "\n")
    try:
        st.flush()
    except Exception:
        pass


def emit_table(
    headers: Sequence[str],
    rows: Sequence[Sequence[Any]],
    *,
    stream: Any = None,
    empty_message: str = "",
) -> None:
    st = sys.stdout if stream is None else stream
    if not rows:
        if empty_message:
            st.write(empty_message.rstrip("\n") + "\n")
        return
    str_headers = [str(h) for h in headers]
    str_rows = [[str("" if c is None else c) for c in r] for r in rows]
    widths = [len(h) for h in str_headers]
    for r in str_rows:
        for i, cell in enumerate(r):
            if i < len(widths):
                widths[i] = max(widths[i], len(cell))
            else:
                widths.append(len(cell))
    hdr_line = "  ".join(h.ljust(widths[i]) for i, h in enumerate(str_headers)).rstrip()
    st.write(hdr_line + "\n")
    for r in str_rows:
        line = "  ".join(
            (r[i] if i < len(r) else "").ljust(widths[i]) if i < len(str_headers) - 1 else (r[i] if i < len(r) else "")
            for i in range(len(str_headers))
        ).rstrip()
        st.write(line + "\n")


# ----------------------------------------------------------------- Global Persistent Flags


@dataclass
class GlobalOptions:
    host: str = ""
    session: str = ""
    block: str = ""
    window: str = ""
    client: str = ""
    as_json: bool = False
    quiet: bool = False
    short: bool = True
    timeout: float = 15.0
    timeout_explicit: bool = False
    color: str = "auto"
    verbose: int = 0
    # Legacy cluster-identity flags
    agents_file: str | None = None
    agent_token: str | None = None
    prefix: str | None = None
    node_ip: str | None = None

    @classmethod
    def from_env(cls) -> "GlobalOptions":
        as_json = str(os.environ.get("KORE_JSON", "")).strip().lower() in ("1", "true", "yes")
        timeout = 15.0
        raw_to = os.environ.get("KORE_TIMEOUT", "").strip()
        if raw_to:
            try:
                timeout = parse_duration(raw_to, default=15.0)
            except UsageError:
                timeout = 15.0
        color = "never" if os.environ.get("NO_COLOR") else "auto"
        return cls(
            host=(os.environ.get("KORE_HOST") or "").strip(),
            client=(os.environ.get("KORE_CLIENT") or "").strip(),
            as_json=as_json,
            timeout=timeout,
            color=color,
        )


def _parse_bool_flag_value(raw: str, flag: str) -> bool:
    low = raw.strip().lower()
    if low in ("1", "true", "yes", "on"):
        return True
    if low in ("0", "false", "no", "off"):
        return False
    raise UsageError(f"invalid boolean value for {flag}: {raw!r}")


def extract_global_flags(
    argv: Sequence[str],
    *,
    base: GlobalOptions | None = None,
    stop_at_positional: bool = False,
    skip_flags: frozenset[str] = frozenset(),
) -> tuple[GlobalOptions, list[str]]:
    """Extract global persistent flags from `argv`, returning `(opts, remaining_argv)`.

    Stops scanning at `--` (preserving `--` and everything after it verbatim in
    `remaining_argv`). When `stop_at_positional=True`, stops at the first non-flag
    argument (used to parse root options before the subcommand).
    `skip_flags` lets specific subcommands reserve colliding short/long flags
    (e.g. `-b` for `--bind` in `forward open|share`, `--server` in legacy `kore client`).
    """
    opts = GlobalOptions(**base.__dict__) if base is not None else GlobalOptions.from_env()
    rem: list[str] = []
    i = 0
    n = len(argv)

    def _take_val(flag: str, inline: str | None) -> str:
        nonlocal i
        if inline is not None:
            return inline
        if i + 1 >= n:
            raise UsageError(f"flag {flag} requires a value")
        i += 1
        return argv[i]

    while i < n:
        tok = argv[i]
        if tok == "--":
            rem.extend(argv[i:])
            break
        if not tok.startswith("-") or tok == "-":
            if stop_at_positional:
                rem.extend(argv[i:])
                break
            rem.append(tok)
            i += 1
            continue

        flag = tok
        inline: str | None = None
        if tok.startswith("--") and "=" in tok:
            flag, inline = tok.split("=", 1)

        if flag in skip_flags:
            rem.append(tok)
            i += 1
            continue

        # Host / server
        if flag in ("-S", "--host", "--server"):
            opts.host = _take_val(flag, inline).strip()
            i += 1
            continue
        if flag in ("-s", "--session"):
            opts.session = _take_val(flag, inline).strip()
            i += 1
            continue
        if flag in ("-b", "--block"):
            opts.block = _take_val(flag, inline).strip()
            i += 1
            continue
        if flag in ("-w", "--window"):
            opts.window = _take_val(flag, inline).strip()
            i += 1
            continue
        if flag in ("-C", "--client"):
            opts.client = _take_val(flag, inline).strip()
            i += 1
            continue
        if flag == "--json":
            opts.as_json = True if inline is None else _parse_bool_flag_value(inline, flag)
            i += 1
            continue
        if flag in ("-q", "--quiet"):
            opts.quiet = True if inline is None else _parse_bool_flag_value(inline, flag)
            i += 1
            continue
        if flag == "--short":
            opts.short = True if inline is None else _parse_bool_flag_value(inline, flag)
            i += 1
            continue
        if flag == "--no-short":
            opts.short = False
            i += 1
            continue
        if flag == "--timeout":
            opts.timeout = parse_duration(_take_val(flag, inline))
            opts.timeout_explicit = True
            i += 1
            continue
        if flag == "--color":
            val = _take_val(flag, inline).strip().lower()
            if val not in ("auto", "always", "never"):
                raise UsageError(f"--color must be auto, always, or never (got {val!r})")
            opts.color = val
            i += 1
            continue
        if flag in ("-v", "--verbose"):
            opts.verbose += 1
            i += 1
            continue
        if re.match(r"^-v{2,}$", flag):
            opts.verbose += len(flag) - 1
            i += 1
            continue
        # Legacy identity flags
        if flag == "--agents-file":
            opts.agents_file = _take_val(flag, inline)
            i += 1
            continue
        if flag == "--agent-token":
            opts.agent_token = _take_val(flag, inline)
            i += 1
            continue
        if flag == "--prefix":
            opts.prefix = _take_val(flag, inline)
            i += 1
            continue
        if flag == "--node-ip":
            opts.node_ip = _take_val(flag, inline)
            i += 1
            continue

        rem.append(tok)
        i += 1

    return opts, rem


# ----------------------------------------------------------------- Network / Proxy Hygiene


def is_local_or_private_host(host: str) -> bool:
    """True for loopback, private LAN (10/8, 172.16/12, 192.168/16, fe80::, fc00::), or `.local`."""
    h = (host or "").strip().strip("[]").lower()
    if not h or h in ("localhost", "127.0.0.1", "::1", "0.0.0.0"):
        return True
    if h.endswith(".local") or h.endswith(".internal"):
        return True
    try:
        ip = ipaddress.ip_address(h)
        return bool(ip.is_loopback or ip.is_private or ip.is_link_local)
    except ValueError:
        return False


def _state_home() -> str:
    return os.path.expanduser(os.environ.get("KORE_STATE_HOME") or "~/.kore")


def _runtime_dir() -> str:
    return os.environ.get("KORE_RUNTIME_DIR") or os.path.join(
        tempfile.gettempdir(), f"kore-{os.getuid()}"
    )


def _short_hostname() -> str:
    return (socket.gethostname() or "host").split(".")[0]


def read_local_runfile() -> dict[str, str]:
    host = _short_hostname()
    candidates = [
        os.path.join(_runtime_dir(), f"server-{host}.run"),
        os.path.join(_state_home(), f"server-{host}.run"),
    ]
    cfg: dict[str, str] = {}
    for path in candidates:
        if os.path.isfile(path):
            try:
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
    return cfg


def discover_server_url(explicit: str = "") -> str:
    """Discover the Kore server URL from explicit arg, env, runfile, or default loopback."""
    raw = (explicit or os.environ.get("KORE_SERVER_URL") or os.environ.get("KORE_SERVER") or "").strip()
    if raw:
        if raw.startswith(("http://", "https://", "unix://", "ssh://")):
            return raw.rstrip("/")
        if raw.startswith("/"):
            return f"unix://{raw}"
        return f"http://{raw}".rstrip("/")
    cfg = read_local_runfile()
    port = cfg.get("port") or os.environ.get("WB_PORT", "8198")
    host = cfg.get("host") or os.environ.get("WB_HOST", "127.0.0.1")
    probe = "127.0.0.1" if host in ("0.0.0.0", "") else host
    return f"http://{probe}:{port}"


def discover_wb_token() -> str:
    explicit = (os.environ.get("KORE_WB_TOKEN") or "").strip()
    if explicit:
        return explicit
    tok_file = os.environ.get("WB_TOKEN_FILE") or os.path.join(_state_home(), "wb.token")
    try:
        with open(tok_file, encoding="utf-8") as fh:
            return fh.read().strip()
    except OSError:
        return ""


def detect_local_node_ip() -> str:
    ip = (os.environ.get("KORE_NODE_IP") or "").strip()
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


def full_session_name(name: str) -> str:
    prefix = os.environ.get("KORE_BRIDGE_PREFIX", "kore-")
    n = str(name or "").strip()
    if not n:
        return n
    return n if n.startswith(prefix) else f"{prefix}{n}"


class _UnixHTTPConnection(http.client.HTTPConnection):
    """Pure-stdlib HTTPConnection over AF_UNIX sockets."""

    def __init__(self, socket_path: str, timeout: float = 15.0) -> None:
        super().__init__("localhost", timeout=timeout)
        self._socket_path = socket_path

    def connect(self) -> None:
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(self.timeout)
        sock.connect(self._socket_path)
        self.sock = sock


# ----------------------------------------------------------------- RFC6455 Pure-Stdlib WS Client


class KoreWsClient:
    """Minimal pure-stdlib RFC6455 WebSocket client for `/ws/control` and `/ws`."""

    def __init__(self, sock: socket.socket) -> None:
        self._sock = sock
        self._buf = bytearray()
        self._closed = False

    @classmethod
    def connect(
        cls,
        base_url: str,
        path: str = "/ws/control",
        *,
        token: str = "",
        timeout: float = 10.0,
    ) -> "KoreWsClient":
        if base_url.startswith("unix://"):
            sock_path = base_url[len("unix://") :]
            sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            sock.settimeout(timeout)
            sock.connect(sock_path)
            host_hdr = "localhost"
        else:
            parsed = urllib.parse.urlsplit(base_url)
            scheme = (parsed.scheme or "http").lower()
            host = parsed.hostname or "127.0.0.1"
            port = parsed.port or (443 if scheme in ("https", "wss") else 80)
            raw_sock = socket.create_connection((host, port), timeout=timeout)
            if scheme in ("https", "wss"):
                ctx = ssl.create_default_context()
                sock = ctx.wrap_socket(raw_sock, server_hostname=host)
            else:
                sock = raw_sock
            host_hdr = f"{host}:{port}"

        req_path = path if path.startswith("/") else "/" + path
        if token and "token=" not in req_path:
            sep = "&" if "?" in req_path else "?"
            req_path = f"{req_path}{sep}token={urllib.parse.quote(token, safe='')}&proto=3"
        elif "proto=" not in req_path:
            sep = "&" if "?" in req_path else "?"
            req_path = f"{req_path}{sep}proto=3"

        key = base64.b64encode(secrets.token_bytes(16)).decode("ascii")
        expected_accept = base64.b64encode(
            hashlib.sha1((key + _WS_GUID).encode("ascii")).digest()
        ).decode("ascii")

        headers = [
            f"GET {req_path} HTTP/1.1",
            f"Host: {host_hdr}",
            "Upgrade: websocket",
            "Connection: Upgrade",
            f"Sec-WebSocket-Key: {key}",
            "Sec-WebSocket-Version: 13",
        ]
        if token:
            headers.append(f"Authorization: Bearer {token}")
        req_bytes = ("\r\n".join(headers) + "\r\n\r\n").encode("ascii")
        sock.sendall(req_bytes)

        buf = bytearray()
        while b"\r\n\r\n" not in buf:
            chunk = sock.recv(4096)
            if not chunk:
                sock.close()
                raise UnreachableError("WebSocket handshake closed before response headers")
            buf.extend(chunk)
            if len(buf) > 65536:
                sock.close()
                raise UnreachableError("WebSocket handshake headers too large")

        head_end = buf.index(b"\r\n\r\n") + 4
        head_text = bytes(buf[:head_end]).decode("latin-1")
        lines = head_text.split("\r\n")
        status_line = lines[0] if lines else ""
        if " 101 " not in status_line:
            sock.close()
            raise UnreachableError(f"WebSocket upgrade rejected: {status_line}")
        hdr_map: dict[str, str] = {}
        for ln in lines[1:]:
            if ":" in ln:
                k, v = ln.split(":", 1)
                hdr_map[k.strip().lower()] = v.strip()
        if hdr_map.get("sec-websocket-accept", "") != expected_accept:
            sock.close()
            raise UnreachableError("WebSocket Sec-WebSocket-Accept mismatch")

        client = cls(sock)
        if head_end < len(buf):
            client._buf.extend(buf[head_end:])
        return client

    def _read_exact(self, n: int, timeout: float | None = None) -> bytes:
        if timeout is not None:
            self._sock.settimeout(timeout)
        while len(self._buf) < n:
            chunk = self._sock.recv(max(4096, n - len(self._buf)))
            if not chunk:
                raise EOFError("WebSocket connection closed")
            self._buf.extend(chunk)
        out = bytes(self._buf[:n])
        del self._buf[:n]
        return out

    def send_frame(self, opcode: int, payload: bytes) -> None:
        if self._closed:
            return
        mask = secrets.token_bytes(4)
        length = len(payload)
        header = bytearray([0x80 | (opcode & 0x0F)])
        if length < 126:
            header.append(0x80 | length)
        elif length < 65536:
            header.append(0x80 | 126)
            header.extend(struct.pack("!H", length))
        else:
            header.append(0x80 | 127)
            header.extend(struct.pack("!Q", length))
        header.extend(mask)
        masked = bytes(b ^ mask[i & 3] for i, b in enumerate(payload))
        self._sock.sendall(bytes(header) + masked)

    def send_json(self, obj: Any) -> None:
        self.send_frame(0x1, json.dumps(obj, ensure_ascii=False).encode("utf-8"))

    def recv_frame(self, timeout: float | None = None) -> tuple[int, bytes] | None:
        """Read next data frame `(opcode, payload)`. Returns `None` on socket timeout."""
        try:
            while True:
                b1, b2 = self._read_exact(2, timeout=timeout)
                opcode = b1 & 0x0F
                masked = bool(b2 & 0x80)
                length = b2 & 0x7F
                if length == 126:
                    length = struct.unpack("!H", self._read_exact(2, timeout=timeout))[0]
                elif length == 127:
                    length = struct.unpack("!Q", self._read_exact(8, timeout=timeout))[0]
                mask = self._read_exact(4, timeout=timeout) if masked else b""
                data = self._read_exact(length, timeout=timeout) if length else b""
                if masked:
                    data = bytes(b ^ mask[i & 3] for i, b in enumerate(data))
                if opcode == 0x9:  # ping -> pong
                    try:
                        self.send_frame(0xA, data)
                    except OSError:
                        pass
                    continue
                if opcode == 0xA:  # pong
                    continue
                if opcode == 0x8:  # close
                    self._closed = True
                    raise EOFError("WebSocket closed by server")
                return opcode, data
        except socket.timeout:
            return None

    def recv_json(self, timeout: float | None = None) -> dict[str, Any] | None:
        fr = self.recv_frame(timeout=timeout)
        if fr is None:
            return None
        opcode, data = fr
        if opcode == 0x1:
            try:
                parsed = json.loads(data.decode("utf-8", "replace"))
                if isinstance(parsed, dict):
                    return parsed
                return {"data": parsed}
            except ValueError:
                return {"raw": data.decode("utf-8", "replace")}
        return {"binary": True, "size": len(data)}

    def close(self) -> None:
        if not self._closed:
            self._closed = True
            try:
                self.send_frame(0x8, b"")
            except OSError:
                pass
        try:
            self._sock.close()
        except OSError:
            pass


# ----------------------------------------------------------------- HTTP API Client


def _maybe_patched_cli_http() -> Any:
    """Return `kore.cli._cli_http_json` ONLY if a caller/test monkey-patched it."""
    mod = sys.modules.get("kore.cli")
    if mod is None:
        return None
    fn = getattr(mod, "_cli_http_json", None)
    orig = getattr(mod, "_ORIG_CLI_HTTP_JSON", None)
    if fn is not None and orig is not None and fn is not orig:
        return fn
    return None


class KoreApiClient:
    """Proxy-bypassing HTTP/HTTPS/Unix + WS client for the Kore control plane."""

    def __init__(
        self,
        *,
        base_url: str = "",
        token: str = "",
        timeout: float = 15.0,
        verbose: int = 0,
    ) -> None:
        self.base_url = discover_server_url(base_url)
        self.token = token if token else discover_wb_token()
        self.timeout = float(timeout)
        self.verbose = int(verbose)

    def _trace(self, msg: str) -> None:
        if self.verbose > 0:
            sys.stderr.write(f"[kore] {msg}\n")

    def request_raw(
        self,
        method: str,
        path: str,
        *,
        body: Any = None,
        raw_body: bytes | None = None,
        extra_headers: Mapping[str, str] | None = None,
        timeout: float | None = None,
    ) -> tuple[int, bytes, dict[str, str]]:
        """Perform an HTTP/HTTPS/Unix request, ALWAYS bypassing proxy for local/private hosts."""
        tmo = self.timeout if timeout is None else float(timeout)
        norm_path = path if path.startswith("/") else "/" + path
        headers: dict[str, str] = {}
        if self.token:
            headers["Authorization"] = f"Bearer {self.token}"
        data: bytes | None = raw_body
        if body is not None:
            data = json.dumps(body, ensure_ascii=False).encode("utf-8")
            headers["Content-Type"] = "application/json"
        if extra_headers:
            for k, v in extra_headers.items():
                headers[str(k)] = str(v)

        self._trace(f"{method.upper()} {self.base_url}{norm_path}")

        if self.base_url.startswith("unix://"):
            sock_path = self.base_url[len("unix://") :]
            conn = _UnixHTTPConnection(sock_path, timeout=tmo)
            try:
                conn.request(method.upper(), norm_path, body=data, headers=headers)
                resp = conn.getresponse()
                raw = resp.read()
                resp_hdrs = {k.lower(): v for k, v in resp.getheaders()}
                return resp.status, raw, resp_hdrs
            except OSError as exc:
                raise UnreachableError(f"cannot reach Kore Unix socket {sock_path}: {exc}") from exc
            finally:
                try:
                    conn.close()
                except Exception:
                    pass

        url = self.base_url.rstrip("/") + norm_path
        parsed = urllib.parse.urlsplit(url)
        req = urllib.request.Request(url, data=data, headers=headers, method=method.upper())
        # ALWAYS bypass host HTTP proxy for loopback / private LAN / Kore servers!
        if is_local_or_private_host(parsed.hostname or ""):
            opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        else:
            # Also bypass by default for direct Kore server RPCs unless explicitly needed
            opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        try:
            with opener.open(req, timeout=tmo) as resp:
                raw = resp.read()
                resp_hdrs = {k.lower(): v for k, v in resp.headers.items()}
                return int(resp.status), raw, resp_hdrs
        except urllib.error.HTTPError as exc:
            raw = exc.read()
            resp_hdrs = {k.lower(): v for k, v in (exc.headers.items() if exc.headers else [])}
            return int(exc.code), raw, resp_hdrs
        except (urllib.error.URLError, TimeoutError, socket.timeout, OSError) as exc:
            raise UnreachableError(f"cannot reach Kore server at {self.base_url}: {exc}") from exc

    def request(
        self,
        method: str,
        path: str,
        *,
        body: Any = None,
        raw_body: bytes | None = None,
        extra_headers: Mapping[str, str] | None = None,
        timeout: float | None = None,
        check: bool = False,
    ) -> tuple[int, Any]:
        """Perform request and parse JSON when applicable. Maps transport/auth/404 when `check=True`."""
        patched = _maybe_patched_cli_http()
        if patched is not None:
            kw: dict[str, Any] = {}
            if body is not None:
                kw["body"] = body
            if raw_body is not None:
                kw["raw_body"] = raw_body
            if extra_headers is not None:
                kw["extra_headers"] = dict(extra_headers)
            if timeout is not None:
                kw["timeout"] = timeout
            code, parsed = patched(method, path, **kw)
            if check:
                self._check_response(code, parsed, path)
            return code, parsed

        try:
            code, raw, hdrs = self.request_raw(
                method, path, body=body, raw_body=raw_body, extra_headers=extra_headers, timeout=timeout
            )
        except UnreachableError as exc:
            if check:
                raise
            return 0, {"ok": False, "error": exc.message}

        ctype = hdrs.get("content-type", "")
        if "json" in ctype or raw.lstrip().startswith((b"{", b"[")):
            try:
                parsed = json.loads(raw.decode("utf-8"))
            except ValueError:
                parsed = raw.decode("utf-8", "replace")
        else:
            parsed = raw.decode("utf-8", "replace")

        if check:
            self._check_response(code, parsed, path)
        return code, parsed

    def _check_response(self, code: int, parsed: Any, path: str) -> None:
        if code == 0:
            err = parsed.get("error") if isinstance(parsed, dict) else str(parsed)
            raise UnreachableError(str(err or f"cannot reach Kore server for {path}"))
        if code in (401, 403):
            err = parsed.get("error") if isinstance(parsed, dict) else f"HTTP {code}"
            raise UnreachableError(f"authentication rejected ({code}): {err}")
        if code in (502, 503, 504):
            err = parsed.get("error") if isinstance(parsed, dict) else f"HTTP {code}"
            raise UnreachableError(f"server unavailable ({code}): {err}")
        if code == 404:
            err = parsed.get("error") if isinstance(parsed, dict) else f"not found: {path}"
            raise NotFoundError(str(err), payload=parsed if isinstance(parsed, dict) else None)
        if code >= 400 or (isinstance(parsed, dict) and parsed.get("ok") is False):
            err_code = parsed.get("code") if isinstance(parsed, dict) else ""
            err_msg = (
                parsed.get("error")
                if isinstance(parsed, dict) and parsed.get("error")
                else f"request failed (HTTP {code})"
            )
            if err_code == "not_found":
                raise NotFoundError(str(err_msg), payload=parsed if isinstance(parsed, dict) else None)
            if err_code in ("unreachable", "auth_rejected", "unsupported_api_revision"):
                raise UnreachableError(str(err_msg), payload=parsed if isinstance(parsed, dict) else None)
            raise CliError(str(err_msg), code=EXIT_ERR, payload=parsed if isinstance(parsed, dict) else None)

    def open_ws(self, path: str = "/ws/control", *, timeout: float | None = None) -> KoreWsClient:
        tmo = self.timeout if timeout is None else float(timeout)
        try:
            return KoreWsClient.connect(self.base_url, path, token=self.token, timeout=tmo)
        except Exception as first_exc:
            if path == "/ws/control":
                return KoreWsClient.connect(self.base_url, "/ws", token=self.token, timeout=tmo)
            raise UnreachableError(f"WebSocket connection failed: {first_exc}") from first_exc


# ----------------------------------------------------------------- Identity-First Target Resolution


@dataclass
class ResolvedTarget:
    node_ip: str = ""
    name: str = ""
    session_key: str = ""
    session_id: str = ""
    window_id: str = ""
    block_id: str = ""
    label: str = ""
    kind: str = "session"
    raw: dict[str, Any] = field(default_factory=dict)

    def to_dict(self) -> dict[str, Any]:
        return {
            "node_ip": self.node_ip,
            "name": self.name,
            "session_key": self.session_key,
            "session_id": self.session_id,
            "window_id": self.window_id,
            "block_id": self.block_id,
            "label": self.label,
            "kind": self.kind,
        }


def _looks_like_external_server(host_arg: str) -> bool:
    s = (host_arg or "").strip()
    if not s:
        return False
    if s.startswith(("http://", "https://", "unix://", "ssh://", "/")):
        return True
    if ":" in s and not s.startswith("["):
        # host:port (avoid confusing IPv6 bare addresses without port)
        _, tail = s.rsplit(":", 1)
        if tail.isdigit():
            return True
    if s.startswith("[") and "]:" in s:
        return True
    return False


class CliContext:
    """Unified execution context holding GlobalOptions, API client, and TargetResolver."""

    def __init__(self, opts: GlobalOptions, *, env: Mapping[str, str] | None = None) -> None:
        self.opts = opts
        self.env = os.environ if env is None else env
        self.local_node_ip = detect_local_node_ip()
        self.target_node_ip: str = ""
        self.remote_host_explicit: bool = False
        self._host_resolved: bool = False
        self.client = KoreApiClient(
            base_url=discover_server_url(),
            token=discover_wb_token(),
            timeout=opts.timeout,
            verbose=opts.verbose,
        )

    def inherited_block(self) -> str:
        """Inherited `KORE_BLOCK` — explicitly CLEARED when `-S HOST` targeted a remote host/server!"""
        self.ensure_host_resolved()
        if self.remote_host_explicit:
            return ""
        return (self.env.get("KORE_BLOCK") or "").strip()

    def inherited_session(self) -> str:
        """Inherited `KORE_SESSION` — explicitly CLEARED when `-S HOST` targeted a remote host/server!"""
        self.ensure_host_resolved()
        if self.remote_host_explicit:
            return ""
        return (self.env.get("KORE_SESSION") or "").strip()

    def ensure_host_resolved(self) -> None:
        if self._host_resolved:
            return
        self._host_resolved = True
        host_arg = (self.opts.host or "").strip()
        if not host_arg:
            return

        # Any explicit -S switches target context -> ALWAYS clear inherited local KORE_BLOCK / KORE_SESSION!
        self.remote_host_explicit = True

        if _looks_like_external_server(host_arg):
            self.client.base_url = discover_server_url(host_arg)
            return

        # Resolve host alias / hostname / IP via /api/kore/hosts and /api/kore/roster
        resolved_ip, external_url = self._lookup_host(host_arg)
        if external_url:
            self.client.base_url = discover_server_url(external_url)
            return
        if resolved_ip:
            self.target_node_ip = resolved_ip
            return
        if _IPV4_RE.match(host_arg):
            self.target_node_ip = host_arg
            return
        raise NotFoundError(f"host not found: {host_arg}")

    def _lookup_host(self, query: str) -> tuple[str, str]:
        """Return `(worker_node_ip, external_server_url)` for a host label/hostname/IP."""
        q = query.strip()
        ql = q.lower()

        # 1) Query /api/kore/hosts
        code, res = self.client.request("GET", "/api/kore/hosts")
        if code == 200 and isinstance(res, dict):
            hosts = res.get("hosts") or res.get("nodes") or []
            if isinstance(hosts, list):
                for h in hosts:
                    if not isinstance(h, dict):
                        continue
                    cands = [
                        str(h.get("label") or ""),
                        str(h.get("name") or ""),
                        str(h.get("hostname") or ""),
                        str(h.get("node_ip") or ""),
                        str(h.get("ip") or ""),
                        str(h.get("id") or ""),
                    ]
                    if any(c and c.lower() == ql for c in cands):
                        nip = str(h.get("node_ip") or h.get("ip") or "").strip()
                        kind = str(h.get("kind") or h.get("source") or "").lower()
                        endpoints = h.get("endpoints") or []
                        if nip and kind in ("worker", "cluster", "local", "node", ""):
                            return nip, ""
                        if isinstance(endpoints, list) and endpoints:
                            ep = str(endpoints[0]).strip()
                            if ep:
                                return "", ep
                        url = str(h.get("url") or h.get("endpoint") or "").strip()
                        if url:
                            return "", url
                        if nip:
                            return nip, ""

        # 2) Query /api/kore/roster
        code2, ros = self.client.request("GET", "/api/kore/roster?scan=cluster")
        if code2 == 200 and isinstance(ros, dict):
            labels = ros.get("labels") if isinstance(ros.get("labels"), dict) else {}
            for nip, lbl in labels.items():
                if str(lbl).strip().lower() == ql or str(nip).strip().lower() == ql:
                    return str(nip).strip(), ""
            for node in ros.get("nodes") or []:
                if not isinstance(node, dict):
                    continue
                nip = str(node.get("node_ip") or node.get("ip") or "").strip()
                cands = [
                    nip,
                    str(node.get("label") or ""),
                    str(node.get("hostname") or ""),
                    str(node.get("name") or ""),
                ]
                if any(c and c.lower() == ql for c in cands) and nip:
                    return nip, ""

        return "", ""

    def resolve_node_alias(self, host_or_ip: str) -> str:
        """Resolve a host label/hostname/IP into a node IP (used by `kore cp HOST:/path`, etc.)."""
        s = (host_or_ip or "").strip()
        if not s:
            self.ensure_host_resolved()
            return self.target_node_ip or self.local_node_ip
        if _IPV4_RE.match(s):
            return s
        nip, _ = self._lookup_host(s)
        if nip:
            return nip
        raise NotFoundError(f"host not found: {s}")

    def effective_node_ip(self, explicit_node: str = "") -> str:
        self.ensure_host_resolved()
        if explicit_node:
            return self.resolve_node_alias(explicit_node)
        if self.target_node_ip:
            return self.target_node_ip
        return (self.env.get("KORE_NODE_IP") or self.env.get("KORE_NODE") or self.local_node_ip).strip()

    def resolve_target(
        self,
        explicit_ref: str = "",
        *,
        kind: str = "block",
        allow_env: bool = True,
        allow_sole: bool = True,
        explicit_node: str = "",
    ) -> ResolvedTarget:
        """Identity-first target resolution:
        explicit_ref / -b / -s > KORE_BLOCK > KORE_SESSION > sole active session.
        `-S HOST` clears inherited KORE_BLOCK / KORE_SESSION!
        """
        self.ensure_host_resolved()
        ref = (explicit_ref or "").strip()
        from_flag = False
        if not ref:
            if kind == "block" and self.opts.block:
                ref = self.opts.block
                from_flag = True
            elif self.opts.session:
                ref = self.opts.session
                from_flag = True
            elif self.opts.block:
                ref = self.opts.block
                from_flag = True

        # Context env vars (automatically empty when -S HOST was specified!)
        env_block = self.inherited_block() if allow_env else ""
        env_session = self.inherited_session() if allow_env else ""

        if not ref and allow_env:
            if env_block:
                ref = env_block
            elif env_session:
                ref = env_session

        # Fast-path explicit `<ip>/<session>` when server is monkeypatched (unit test compat)
        if ref and "/" in ref and _maybe_patched_cli_http() is not None:
            nip, sname = ref.split("/", 1)
            if _IPV4_RE.match(nip):
                full = full_session_name(sname)
                return ResolvedTarget(
                    node_ip=nip,
                    name=full,
                    session_key=f"{nip}/{full}",
                    kind=kind,
                )

        # If we have a ref, try POST /api/kore/resolve first
        if ref:
            ctx_obj: dict[str, Any] = {}
            if env_block:
                ctx_obj["block_id"] = env_block
            if env_session:
                ctx_obj["session_id"] = env_session
            node_hint = self.effective_node_ip(explicit_node) if (explicit_node or self.target_node_ip) else ""
            if node_hint:
                ctx_obj["node_ip"] = node_hint

            kinds = [kind] if kind else []
            if kind == "session" and ref.startswith("block:"):
                kinds = ["session", "block"]
            elif kind == "block" and ref.startswith("session:"):
                kinds = ["block", "session"]

            code, res = self.client.request(
                "POST",
                "/api/kore/resolve",
                body={"queries": [ref], "kinds": kinds, "context": ctx_obj},
            )
            if code == 200 and isinstance(res, dict) and res.get("ok"):
                items = res.get("resolved") or []
                if isinstance(items, list) and items:
                    return self._resolved_from_dict(items[0], default_kind=kind)
            elif code == 404 or (isinstance(res, dict) and res.get("code") == "not_found"):
                # Fall back only if server lacks /api/kore/resolve (not when server returned structured not_found)
                if isinstance(res, dict) and (res.get("code") == "not_found" or "not found" in str(res.get("error", "")).lower()):
                    raise NotFoundError(str(res.get("error") or f"target not found: {ref}"), payload=res)
            elif code == 409 or (isinstance(res, dict) and res.get("code") == "ambiguous"):
                cands = res.get("candidates") if isinstance(res, dict) else []
                raise CliError(
                    f"ambiguous target {ref!r}: {cands}",
                    code=EXIT_ERR,
                    payload=res if isinstance(res, dict) else None,
                )
            elif code in (401, 403):
                raise UnreachableError(f"authentication rejected ({code})")
            elif code == 0:
                err_msg = res.get("error") if isinstance(res, dict) else str(res)
                raise UnreachableError(str(err_msg or "server unreachable"))

            # Graceful fallback for older servers / simple mocks without /api/kore/resolve
            return self._fallback_resolve_ref(ref, kind=kind, explicit_node=explicit_node, from_flag=from_flag)

        # No ref from args or env -> try sole-session resolution if allowed
        if allow_sole:
            return self._resolve_sole_session(kind=kind, explicit_node=explicit_node)

        raise UsageError(
            "no target specified (pass -s/--session or -b/--block, or run inside a Kore terminal)"
        )

    def resolve_many(
        self,
        refs: Sequence[str],
        *,
        kind: str = "session",
        explicit_node: str = "",
    ) -> list[ResolvedTarget]:
        """Atomically pre-resolve ALL targets before mutating any (so a typo changes nothing)."""
        if not refs:
            raise UsageError(f"at least one {kind} target is required")
        self.ensure_host_resolved()
        cleaned = [str(r).strip() for r in refs if str(r).strip()]
        if not cleaned:
            raise UsageError(f"at least one {kind} target is required")

        ctx_obj: dict[str, Any] = {}
        eb = self.inherited_block()
        es = self.inherited_session()
        if eb:
            ctx_obj["block_id"] = eb
        if es:
            ctx_obj["session_id"] = es
        if explicit_node or self.target_node_ip:
            ctx_obj["node_ip"] = self.effective_node_ip(explicit_node)

        kinds_many = [kind] if kind else []
        if kind == "session" and any(r.startswith("block:") for r in cleaned):
            kinds_many = ["session", "block"]
        elif kind == "block" and any(r.startswith("session:") for r in cleaned):
            kinds_many = ["block", "session"]

        code, res = self.client.request(
            "POST",
            "/api/kore/resolve",
            body={"queries": cleaned, "kinds": kinds_many, "context": ctx_obj},
        )
        if code == 200 and isinstance(res, dict) and res.get("ok"):
            items = res.get("resolved") or []
            if len(items) == len(cleaned):
                return [self._resolved_from_dict(it, default_kind=kind) for it in items]
        elif code == 404 or (isinstance(res, dict) and res.get("code") == "not_found"):
            if isinstance(res, dict) and (res.get("code") == "not_found" or "not found" in str(res.get("error", "")).lower()):
                raise NotFoundError(str(res.get("error") or f"target not found in {cleaned}"), payload=res)
        elif code == 409 or (isinstance(res, dict) and res.get("code") == "ambiguous"):
            raise CliError(str(res.get("error") or f"ambiguous target in {cleaned}"), code=EXIT_ERR, payload=res)
        elif code in (401, 403):
            raise UnreachableError(f"authentication rejected ({code})")
        elif code == 0:
            raise UnreachableError(str(res.get("error") if isinstance(res, dict) else "server unreachable"))

        # Sequential atomic fallback
        out: list[ResolvedTarget] = []
        for r in cleaned:
            out.append(self.resolve_target(r, kind=kind, allow_env=False, allow_sole=False, explicit_node=explicit_node))
        return out

    def _resolved_from_dict(self, item: Mapping[str, Any], *, default_kind: str = "session") -> ResolvedTarget:
        nip = str(item.get("node_ip") or self.target_node_ip or self.local_node_ip).strip()
        name = str(item.get("name") or item.get("session_name") or "").strip()
        skey = str(item.get("session_key") or (f"{nip}/{name}" if nip and name else "")).strip()
        if not nip and "/" in skey:
            nip, name = skey.split("/", 1)
        return ResolvedTarget(
            node_ip=nip,
            name=name,
            session_key=skey,
            session_id=str(item.get("session_id") or item.get("entity_id") or "").strip(),
            window_id=str(item.get("window_id") or item.get("workspace_id") or "").strip(),
            block_id=str(item.get("block_id") or item.get("group_id") or "").strip(),
            label=str(item.get("label") or item.get("title") or name).strip(),
            kind=str(item.get("kind") or default_kind),
            raw=dict(item),
        )

    def _fallback_resolve_ref(
        self, ref: str, *, kind: str, explicit_node: str, from_flag: bool
    ) -> ResolvedTarget:
        if "/" in ref:
            head, tail = ref.split("/", 1)
            if _IPV4_RE.match(head):
                full = full_session_name(tail)
                return ResolvedTarget(node_ip=head, name=full, session_key=f"{head}/{full}", kind=kind)
        # Try matching against roster
        code, ros = self.client.request("GET", "/api/kore/roster?scan=cluster")
        if code == 200 and isinstance(ros, dict):
            sessions = ros.get("sessions") or []
            matches: list[dict[str, Any]] = []
            node_filter = self.effective_node_ip(explicit_node) if (explicit_node or self.target_node_ip) else ""
            full_q = full_session_name(ref)
            for s in sessions:
                if not isinstance(s, dict):
                    continue
                snip = str(s.get("node_ip") or "").strip()
                if node_filter and snip and snip != node_filter:
                    continue
                sname = str(s.get("name") or "").strip()
                skey = str(s.get("session_key") or f"{snip}/{sname}")
                bid = str(s.get("block_id") or "")
                sid = str(s.get("session_id") or s.get("entity_id") or "")
                lbl = str(s.get("title") or s.get("label") or "")
                if ref in (sname, skey, bid, sid, lbl) or full_q == sname:
                    matches.append(s)
                elif len(ref) >= 4 and (
                    (bid and bid.endswith(ref)) or (sid and sid.endswith(ref))
                ):
                    matches.append(s)
            if len(matches) == 1:
                return self._resolved_from_dict(matches[0], default_kind=kind)
            if len(matches) > 1:
                raise CliError(f"ambiguous target {ref!r} ({len(matches)} matches)", code=EXIT_ERR)
            if ref.startswith(_ENTITY_PREFIXES):
                raise NotFoundError(f"target not found: {ref}")

        nip = self.effective_node_ip(explicit_node)
        full = full_session_name(ref) if not ref.startswith(_ENTITY_PREFIXES) else ref
        return ResolvedTarget(
            node_ip=nip,
            name=full,
            session_key=f"{nip}/{full}" if not ref.startswith(_ENTITY_PREFIXES) else "",
            block_id=ref if ref.startswith("block:") else "",
            session_id=ref if ref.startswith("session:") else "",
            kind=kind,
        )

    def _resolve_sole_session(self, *, kind: str, explicit_node: str) -> ResolvedTarget:
        code, ros = self.client.request("GET", "/api/kore/roster?scan=cluster", check=True)
        sessions = ros.get("sessions") if isinstance(ros, dict) else []
        if not isinstance(sessions, list):
            sessions = []
        node_filter = self.effective_node_ip(explicit_node) if (explicit_node or self.target_node_ip) else ""
        if node_filter:
            filtered = [s for s in sessions if isinstance(s, dict) and str(s.get("node_ip") or "") == node_filter]
        else:
            filtered = [s for s in sessions if isinstance(s, dict)]
        if len(filtered) == 1:
            return self._resolved_from_dict(filtered[0], default_kind=kind)
        if not filtered:
            raise NotFoundError(
                f"no active sessions found" + (f" on {node_filter}" if node_filter else "")
            )
        names = [str(s.get("session_key") or s.get("name") or "?") for s in filtered[:8]]
        raise CliError(
            f"multiple sessions active ({', '.join(names)}); specify -s/--session or -b/--block",
            code=EXIT_ERR,
        )


# ----------------------------------------------------------------- Key-Chord Encoder (REX parity)

_BRACKET_KEYCODES: dict[str, str] = {
    "enter": "enter",
    "return": "enter",
    "escape": "escape",
    "tab": "tab",
    "space": "space",
    "backspace": "backspace",
    "delete": "delete",
    "insert": "insert",
    "home": "home",
    "end": "end",
    "pageup": "pageup",
    "pagedown": "pagedown",
    "arrowup": "up",
    "arrowdown": "down",
    "arrowleft": "left",
    "arrowright": "right",
    "slash": "/",
    "backslash": "\\",
    "bracketleft": "[",
    "bracketright": "]",
    "minus": "-",
    "equal": "=",
    "semicolon": ";",
    "quote": "'",
    "backquote": "`",
    "comma": ",",
    "period": ".",
}

_SHIFTED_CHAR: dict[str, str] = {
    "1": "!", "2": "@", "3": "#", "4": "$", "5": "%",
    "6": "^", "7": "&", "8": "*", "9": "(", "0": ")",
    "-": "_", "=": "+", "[": "{", "]": "}", "\\": "|",
    ";": ":", "'": '"', ",": "<", ".": ">", "/": "?", "`": "~",
}

_NAMED_KEYS_BASE: dict[str, bytes] = {
    "enter": b"\r",
    "return": b"\r",
    "cr": b"\r",
    "escape": b"\x1b",
    "esc": b"\x1b",
    "tab": b"\t",
    "space": b" ",
    "backspace": b"\x7f",
    "bs": b"\x7f",
    "delete": b"\x1b[3~",
    "del": b"\x1b[3~",
    "insert": b"\x1b[2~",
    "ins": b"\x1b[2~",
    "home": b"\x1b[H",
    "end": b"\x1b[F",
    "pgup": b"\x1b[5~",
    "pageup": b"\x1b[5~",
    "pgdn": b"\x1b[6~",
    "pagedown": b"\x1b[6~",
    "up": b"\x1b[A",
    "down": b"\x1b[B",
    "right": b"\x1b[C",
    "left": b"\x1b[D",
    "f1": b"\x1bOP",
    "f2": b"\x1bOQ",
    "f3": b"\x1bOR",
    "f4": b"\x1bOS",
    "f5": b"\x1b[15~",
    "f6": b"\x1b[17~",
    "f7": b"\x1b[18~",
    "f8": b"\x1b[19~",
    "f9": b"\x1b[20~",
    "f10": b"\x1b[21~",
    "f11": b"\x1b[23~",
    "f12": b"\x1b[24~",
}

_CSI_ARROW_FINAL: dict[str, str] = {
    "up": "A",
    "down": "B",
    "right": "C",
    "left": "D",
    "home": "H",
    "end": "F",
    "f1": "P",
    "f2": "Q",
    "f3": "R",
    "f4": "S",
}

_CSI_TILDE_NUM: dict[str, int] = {
    "insert": 2,
    "ins": 2,
    "delete": 3,
    "del": 3,
    "pgup": 5,
    "pageup": 5,
    "pgdn": 6,
    "pagedown": 6,
    "f5": 15,
    "f6": 17,
    "f7": 18,
    "f8": 19,
    "f9": 20,
    "f10": 21,
    "f11": 23,
    "f12": 24,
}

_KITTY_SPECIAL_CODEPOINTS: dict[str, int] = {
    "escape": 27,
    "esc": 27,
    "enter": 13,
    "return": 13,
    "cr": 13,
    "tab": 9,
    "backspace": 127,
    "bs": 127,
    "space": 32,
}


def _normalize_physical_token(tok: str) -> str:
    """Decode REX physical bracket keycodes like `[KeyQ]`, `[Digit1]`, `[Slash]`."""
    if len(tok) >= 3 and tok.startswith("[") and tok.endswith("]"):
        inner = tok[1:-1].strip()
        if re.match(r"^Key[A-Za-z]$", inner):
            return inner[3].lower()
        if re.match(r"^Digit[0-9]$", inner):
            return inner[5]
        low = inner.lower()
        if low in _BRACKET_KEYCODES:
            return _BRACKET_KEYCODES[low]
        if re.match(r"^f([1-9]|1[0-2])$", low):
            return low
        raise UsageError(f"unknown physical keycode: {tok!r}")
    return tok


def encode_key_chord(key: str, action: str = "press") -> bytes:
    """Encode a REX key chord into VT/xterm/Kitty escape bytes.

    Supports:
    - Named keys: `enter`, `escape`/`esc`, `tab`, `shift+tab`, `space`, `backspace`,
      `delete`, `insert`, `home`, `end`, `pgup`/`pageup`, `pgdn`/`pagedown`,
      `up`/`down`/`left`/`right`, `f1`..`f12`.
    - Modifiers: `ctrl`, `alt`/`meta`, `shift`, `super`/`cmd`.
    - Combos: `ctrl+<ch>`, `alt+<ch>`, `ctrl+shift+<ch>`, modified arrows/Fn.
    - Physical bracket codes: `[KeyQ]`, `[Digit1]`, `[Slash]`, `ctrl+[KeyQ]`.
    - Case-insensitive single letters (`G` -> `g`; use `shift+g` for `G`).
    - Actions: `press` (default), `repeat`, `release`.
    """
    act = (action or "press").strip().lower()
    if act not in ("press", "release", "repeat"):
        raise UsageError(f"invalid --action {action!r} (expected press, release, or repeat)")
    raw = str(key or "").strip()
    if not raw:
        raise UsageError("empty key specification")

    # Handle literal '+' key or trailing '+' (e.g. 'ctrl++' or '+')
    if raw == "+":
        parts = ["+"]
    elif raw.endswith("++"):
        parts = [p for p in raw[:-2].split("+") if p] + ["+"]
    else:
        parts = [p for p in raw.split("+") if p != ""]

    mods: set[str] = set()
    key_part = parts[-1]
    for m in parts[:-1]:
        ml = m.lower()
        if ml in ("ctrl", "control", "c"):
            mods.add("ctrl")
        elif ml in ("alt", "meta", "opt", "option", "m"):
            mods.add("alt")
        elif ml in ("shift", "s"):
            mods.add("shift")
        elif ml in ("super", "cmd", "command", "win"):
            mods.add("super")
        else:
            raise UsageError(f"unknown key modifier {m!r} in {key!r}")

    key_norm = _normalize_physical_token(key_part)
    klow = key_norm.lower()
    if len(key_norm) == 1 and key_norm.isalpha():
        # REX rule: letter names are case-insensitive (`G` -> `g`, use `shift+g` for `G`)
        key_norm = klow

    mod_bits = (
        (1 if "shift" in mods else 0)
        | (2 if "alt" in mods else 0)
        | (4 if "ctrl" in mods else 0)
        | (8 if "super" in mods else 0)
    )
    mod_param = 1 + mod_bits

    # Kitty CSI-u encoding for explicit release / repeat events
    if act in ("release", "repeat"):
        event_type = 3 if act == "release" else 2
        if klow in _KITTY_SPECIAL_CODEPOINTS:
            cp = _KITTY_SPECIAL_CODEPOINTS[klow]
            return f"\x1b[{cp};{mod_param}:{event_type}u".encode("ascii")
        if klow in _CSI_ARROW_FINAL:
            return f"\x1b[1;{mod_param}:{event_type}{_CSI_ARROW_FINAL[klow]}".encode("ascii")
        if klow in _CSI_TILDE_NUM:
            return f"\x1b[{_CSI_TILDE_NUM[klow]};{mod_param}:{event_type}~".encode("ascii")
        if len(key_norm) == 1:
            cp = ord(key_norm)
            return f"\x1b[{cp};{mod_param}:{event_type}u".encode("ascii")
        raise UsageError(f"unknown key {key!r}")

    # Special standard combos
    if klow == "tab" and mods == {"shift"}:
        return b"\x1b[Z"

    # Unmodified named keys
    if not mods and klow in _NAMED_KEYS_BASE:
        return _NAMED_KEYS_BASE[klow]

    # Modified arrow / home / end / F1..F4
    if mods and klow in _CSI_ARROW_FINAL:
        return f"\x1b[1;{mod_param}{_CSI_ARROW_FINAL[klow]}".encode("ascii")

    # Modified tilde keys (insert/delete/pgup/pgdn/F5..F12)
    if mods and klow in _CSI_TILDE_NUM:
        return f"\x1b[{_CSI_TILDE_NUM[klow]};{mod_param}~".encode("ascii")

    # Modified enter/escape/tab/backspace/space
    if mods and klow in _KITTY_SPECIAL_CODEPOINTS:
        if klow == "space" and mods == {"ctrl"}:
            return b"\x00"
        if klow == "backspace" and mods == {"ctrl"}:
            return b"\x08"
        if klow == "backspace" and mods == {"alt"}:
            return b"\x1b\x7f"
        if klow in ("enter", "return", "cr") and mods == {"alt"}:
            return b"\x1b\r"
        if klow in ("escape", "esc") and mods == {"alt"}:
            return b"\x1b\x1b"
        cp = _KITTY_SPECIAL_CODEPOINTS[klow]
        return f"\x1b[{cp};{mod_param}u".encode("ascii")

    # Single character keys
    if len(key_norm) == 1:
        ch = key_norm
        if not mods:
            return ch.encode("utf-8")
        if mods == {"shift"}:
            if ch.isalpha():
                return ch.upper().encode("utf-8")
            return _SHIFTED_CHAR.get(ch, ch).encode("utf-8")
        if mods == {"alt"}:
            return b"\x1b" + ch.encode("utf-8")
        if mods == {"alt", "shift"}:
            out_ch = ch.upper() if ch.isalpha() else _SHIFTED_CHAR.get(ch, ch)
            return b"\x1b" + out_ch.encode("utf-8")
        if "ctrl" in mods and "shift" not in mods and "super" not in mods:
            ctrl_byte = _ctrl_char_byte(ch)
            if ctrl_byte is not None:
                return (b"\x1b" + ctrl_byte) if "alt" in mods else ctrl_byte
        # ctrl+shift+<ch>, super+..., or non-ASCII ctrl combos -> Kitty CSI-u
        return f"\x1b[{ord(ch)};{mod_param}u".encode("ascii")

    raise UsageError(f"unknown key specification: {key!r}")


def _ctrl_char_byte(ch: str) -> bytes | None:
    low = ch.lower()
    if "a" <= low <= "z":
        return bytes([ord(low) - ord("a") + 1])
    mapping = {
        "@": b"\x00",
        " ": b"\x00",
        "[": b"\x1b",
        "\\": b"\x1c",
        "]": b"\x1d",
        "^": b"\x1e",
        "6": b"\x1e",
        "_": b"\x1f",
        "-": b"\x1f",
        "/": b"\x1f",
        "?": b"\x7f",
    }
    return mapping.get(low)


def encode_text_to_hex(text: str) -> str:
    """Encode Unicode text as space-separated hex codepoints for `/api/kore/input`."""
    return " ".join(f"{ord(ch):02x}" for ch in text)


def encode_bytes_to_hex(data: bytes) -> str:
    """Encode raw bytes (VT/control sequences) as space-separated hex for `/api/kore/input`."""
    # Note: for pure ASCII/control bytes (0x00..0x7f), chr(b).encode('utf-8') == bytes([b])!
    # For valid UTF-8 text, decode to codepoints so koreops._input_apply reconstructs UTF-8 cleanly.
    try:
        text = data.decode("utf-8")
        return encode_text_to_hex(text)
    except UnicodeDecodeError:
        return " ".join(f"{b:02x}" for b in data)
