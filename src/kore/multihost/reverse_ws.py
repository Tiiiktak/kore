"""Reverse outbound WebSocket agent transport, HTTP keep-alive pool, TLS & Host guards.

Pure Python standard library only.

Implements:
- REX-23: Outbound persistent RFC 6455 WS client (`ReverseAgentClient`) and server-side
  multiplexing hub (`ReverseAgentHub`) over `/ws/agent`, multiplexing `/exec`, `/runtime`,
  `/tap`, `/upload`, and TCP tunnels over a single outbound encrypted WS so NAT/firewalled
  client nodes require ZERO inbound listening ports (`:8199`).
- REX-24: Thread-safe stdlib `AgentHttpPool` (`http.client.HTTPConnection` /
  `HTTPSConnection`) with keep-alive reuse & stale-socket retry, optional TLS/mTLS via
  `ssl.create_default_context`, and DNS-Rebinding `Host` header validation.
"""
from __future__ import annotations

import base64
import collections
import hashlib
import hmac
import http.client
import ipaddress
import json
import os
import queue
import random
import secrets
import socket
import ssl
import struct
import threading
import time
from typing import Any, Callable, Iterable, Iterator
from urllib.parse import urlencode, urlsplit

_WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
_WS_MAX_MSG = 16 * 1024 * 1024  # 16 MiB cap for multiplexed agent frames (uploads/exec)

OP_CONT = 0x0
OP_TEXT = 0x1
OP_BIN = 0x2
OP_CLOSE = 0x8
OP_PING = 0x9
OP_PONG = 0xA


# ----------------------------------------------------------------- TLS & Host Guard (REX-24)


def build_ssl_context(
    *,
    server_side: bool = False,
    ca_file: str = "",
    cert_file: str = "",
    key_file: str = "",
    insecure: bool | None = None,
) -> ssl.SSLContext | None:
    """Build a stdlib SSLContext for agent HTTPS/WSS transport or server listener.

    Reads `KORE_AGENT_TLS_CA`, `KORE_AGENT_TLS_CERT`, `KORE_AGENT_TLS_KEY`,
    `KORE_AGENT_TLS_INSECURE` when explicit parameters are omitted.
    Returns None for `server_side=True` if no cert_file is configured.
    """
    ca = (ca_file or os.environ.get("KORE_AGENT_TLS_CA") or "").strip()
    cert = (cert_file or os.environ.get("KORE_AGENT_TLS_CERT") or "").strip()
    key = (key_file or os.environ.get("KORE_AGENT_TLS_KEY") or "").strip()
    if insecure is None:
        insecure = os.environ.get("KORE_AGENT_TLS_INSECURE", "").strip().lower() in (
            "1", "true", "yes", "on",
        )

    if server_side:
        if not cert:
            return None
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.minimum_version = ssl.TLSVersion.TLSv1_2
        ctx.load_cert_chain(certfile=cert, keyfile=key or None)
        if ca:
            ctx.load_verify_locations(cafile=ca)
            ctx.verify_mode = ssl.CERT_REQUIRED
        return ctx

    ctx = ssl.create_default_context(cafile=ca or None)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_2
    if cert:
        ctx.load_cert_chain(certfile=cert, keyfile=key or None)
    if insecure:
        ctx.check_hostname = False
        ctx.verify_mode = ssl.CERT_NONE
    return ctx


def _extract_host_only(host_header: str) -> str:
    raw = (host_header or "").strip()
    if not raw or any(c in raw for c in " \t\r\n/@\\"):
        return ""
    if raw.startswith("["):
        end = raw.find("]")
        if end < 0:
            return ""
        inner = raw[1:end]
        rest = raw[end + 1 :]
        if rest and not (rest.startswith(":") and rest[1:].isdigit()):
            return ""
        return inner
    if ":" in raw:
        host, port = raw.rsplit(":", 1)
        if not port.isdigit():
            return ""
        return host
    return raw


def is_valid_host_header(
    host_header: str,
    *,
    allowed_hosts: Iterable[str] | None = None,
) -> bool:
    """DNS-rebinding guard for plain HTTP listeners.

    Accepts:
      - IPv4 and IPv6 literals (e.g. `127.0.0.1:8199`, `10.0.0.5:8199`, `[::1]:8199`)
      - `localhost` (and `*.localhost`)
      - Local machine hostname (full and short)
      - Explicitly allowlisted hosts (parameter or `KORE_AGENT_ALLOWED_HOSTS` CSV)
    Rejects arbitrary external domain names (e.g. `evil.attacker.com:8199`).
    """
    host = _extract_host_only(host_header).lower()
    if not host:
        return False
    # IPv4 / IPv6 literal?
    try:
        ipaddress.ip_address(host)
        return True
    except ValueError:
        pass
    if host == "localhost" or host.endswith(".localhost"):
        return True
    local_hn = (socket.gethostname() or "").strip().lower()
    if local_hn and host in (local_hn, local_hn.split(".", 1)[0]):
        return True
    allowed: set[str] = set()
    env_raw = os.environ.get("KORE_AGENT_ALLOWED_HOSTS", "")
    for item in env_raw.split(","):
        s = item.strip().lower()
        if s:
            allowed.add(s)
    if allowed_hosts:
        for item in allowed_hosts:
            s = str(item or "").strip().lower()
            if s:
                allowed.add(s)
    for pat in allowed:
        if pat == host:
            return True
        if pat.startswith("*.") and host.endswith(pat[1:]) and len(host) > len(pat) - 1:
            return True
    return False


# ----------------------------------------------------------------- RFC 6455 Framing


def ws_accept_key(key: str) -> str:
    return base64.b64encode(hashlib.sha1((key.strip() + _WS_GUID).encode("ascii")).digest()).decode("ascii")


def _mask_bytes(data: bytes, mask: bytes) -> bytes:
    if not data:
        return b""
    return bytes(b ^ mask[i & 3] for i, b in enumerate(data))


def ws_encode_frame(opcode: int, payload: bytes = b"", *, masked: bool = False, fin: bool = True) -> bytes:
    b0 = (0x80 if fin else 0x00) | (opcode & 0x0F)
    n = len(payload)
    mask_bit = 0x80 if masked else 0x00
    if n < 126:
        head = bytes((b0, mask_bit | n))
    elif n < (1 << 16):
        head = bytes((b0, mask_bit | 126)) + struct.pack("!H", n)
    else:
        head = bytes((b0, mask_bit | 127)) + struct.pack("!Q", n)
    if masked:
        mask = secrets.token_bytes(4)
        return head + mask + _mask_bytes(payload, mask)
    return head + payload


def _read_exact(reader: Any, n: int) -> bytes:
    if n <= 0:
        return b""
    buf = bytearray()
    is_sock = hasattr(reader, "recv")
    while len(buf) < n:
        chunk = reader.recv(n - len(buf)) if is_sock else reader.read(n - len(buf))
        if not chunk:
            return b""
        buf.extend(chunk)
    return bytes(buf)


def ws_read_frame(
    reader: Any,
    *,
    expect_masked: bool,
    max_msg: int = _WS_MAX_MSG,
) -> tuple[bool, int, bytes] | None:
    """Read one RFC 6455 frame from a socket or buffered file object."""
    h = _read_exact(reader, 2)
    if len(h) < 2:
        return None
    b0, b1 = h[0], h[1]
    if b0 & 0x70:
        return None
    fin = bool(b0 & 0x80)
    opcode = b0 & 0x0F
    masked = bool(b1 & 0x80)
    ln = b1 & 0x7F
    if masked != expect_masked:
        return None
    if opcode >= 0x8 and (not fin or ln > 125):
        return None
    if ln == 126:
        ext = _read_exact(reader, 2)
        if len(ext) < 2:
            return None
        ln = struct.unpack("!H", ext)[0]
    elif ln == 127:
        ext = _read_exact(reader, 8)
        if len(ext) < 8:
            return None
        ln = struct.unpack("!Q", ext)[0]
    if ln > max_msg:
        return None
    mask = b""
    if masked:
        mask = _read_exact(reader, 4)
        if len(mask) < 4:
            return None
    data = _read_exact(reader, ln) if ln else b""
    if len(data) < ln:
        return None
    if masked:
        data = _mask_bytes(data, mask)
    return (fin, opcode, data)


# ----------------------------------------------------------------- Multiplexed Tunnel Stream


class ReverseTunnelStream:
    """Duplex TCP byte stream multiplexed over a reverse-connected agent WebSocket."""

    def __init__(self, conn: "ReverseAgentConn", tun_id: str) -> None:
        self.tun_id = tun_id
        self._conn = conn
        self._rx: queue.Queue[bytes | None] = queue.Queue(maxsize=256)
        self._buf = bytearray()
        self._closed = False
        self._open_ev = threading.Event()
        self._open_ok = False
        self._open_error = ""
        self._lock = threading.Lock()

    def _on_open_ack(self, ok: bool, error: str = "") -> None:
        self._open_ok = ok
        self._open_error = error
        self._open_ev.set()
        if not ok:
            self._feed_eof()

    def wait_open(self, timeout: float = 10.0) -> None:
        if not self._open_ev.wait(timeout):
            self.close()
            raise TimeoutError(f"reverse tunnel {self.tun_id} open timed out after {timeout}s")
        if not self._open_ok:
            self.close()
            raise ConnectionError(self._open_error or f"reverse tunnel {self.tun_id} failed to open")

    def _feed_data(self, data: bytes) -> None:
        if not data or self._closed:
            return
        try:
            self._rx.put(data, timeout=5.0)
        except queue.Full:
            self.close()

    def _feed_eof(self) -> None:
        with self._lock:
            self._closed = True
        try:
            self._rx.put_nowait(None)
        except queue.Full:
            pass

    def read(self, size: int = 65536, *, timeout: float | None = 30.0) -> bytes:
        if self._buf:
            out = bytes(self._buf[:size])
            del self._buf[:size]
            return out
        if self._closed and self._rx.empty():
            return b""
        try:
            chunk = self._rx.get(timeout=timeout)
        except queue.Empty:
            raise socket.timeout("reverse tunnel read timed out")
        if chunk is None:
            return b""
        if len(chunk) > size:
            self._buf.extend(chunk[size:])
            return chunk[:size]
        return chunk

    def recv(self, bufsize: int = 65536) -> bytes:
        return self.read(bufsize)

    def write(self, data: bytes) -> int:
        if self._closed:
            raise BrokenPipeError("reverse tunnel closed")
        if not data:
            return 0
        # Send in 32 KiB chunks to keep individual WS frames well-behaved
        mv = memoryview(data)
        sent = 0
        chunk_sz = 32768
        while sent < len(mv):
            part = bytes(mv[sent : sent + chunk_sz])
            ok = self._conn.send_json({
                "t": "tunnel_data",
                "tun_id": self.tun_id,
                "b64": base64.b64encode(part).decode("ascii"),
            })
            if not ok:
                self._feed_eof()
                raise BrokenPipeError("reverse agent connection closed")
            sent += len(part)
        return sent

    def sendall(self, data: bytes) -> None:
        self.write(data)

    def close(self) -> None:
        already = False
        with self._lock:
            already = self._closed
            self._closed = True
        if not already:
            try:
                self._conn.send_json({"t": "tunnel_close", "tun_id": self.tun_id})
            except Exception:  # noqa: BLE001
                pass
            self._conn._drop_tunnel(self.tun_id)
        try:
            self._rx.put_nowait(None)
        except queue.Full:
            pass

    def __enter__(self) -> "ReverseTunnelStream":
        return self

    def __exit__(self, *args: Any) -> None:
        self.close()


# ----------------------------------------------------------------- Server-Side Reverse Hub


class ReverseAgentConn:
    """Server-side representation of one outbound-connected client agent over `/ws/agent`."""

    def __init__(
        self,
        sock: socket.socket,
        *,
        rfile: Any = None,
        wfile: Any = None,
        node_ip: str = "",
        hostname: str = "",
        version: str = "",
        server_id: str = "",
        sessions: list[str] | None = None,
        hub: "ReverseAgentHub | None" = None,
    ) -> None:
        self.sock = sock
        self._rfile = rfile if rfile is not None else sock
        self._wfile = wfile
        self.node_ip = node_ip
        self.hostname = hostname
        self.version = version
        self.server_id = server_id
        self.sessions: list[str] = list(sessions or [])
        self.connected_at = time.time()
        self.last_seen = self.connected_at
        self._hub = hub

        self._send_lock = threading.Lock()
        self._state_lock = threading.Lock()
        self._closed = False
        self._pending_rpc: dict[str, tuple[threading.Event, dict[str, Any]]] = {}
        self._taps: dict[str, queue.Queue[tuple[str, int, str] | None]] = {}
        self._tunnels: dict[str, ReverseTunnelStream] = {}
        self._hello_ev = threading.Event()
        if node_ip:
            self._hello_ev.set()

    @property
    def is_alive(self) -> bool:
        return not self._closed

    def metadata(self) -> dict[str, Any]:
        with self._state_lock:
            return {
                "node_ip": self.node_ip,
                "hostname": self.hostname,
                "version": self.version,
                "server_id": self.server_id,
                "sessions": list(self.sessions),
                "connected_at": self.connected_at,
                "last_seen": self.last_seen,
                "transport": "reverse_ws",
            }

    def _raw_send(self, frame: bytes) -> bool:
        with self._send_lock:
            if self._closed:
                return False
            try:
                if self._wfile is not None:
                    self._wfile.write(frame)
                    self._wfile.flush()
                else:
                    self.sock.sendall(frame)
                return True
            except OSError:
                return False

    def send_json(self, obj: dict[str, Any]) -> bool:
        raw = json.dumps(obj, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        return self._raw_send(ws_encode_frame(OP_TEXT, raw, masked=False))

    def send_ping(self, payload: bytes = b"kore") -> bool:
        return self._raw_send(ws_encode_frame(OP_PING, payload[:125], masked=False))

    def wait_hello(self, timeout: float = 10.0) -> bool:
        return self._hello_ev.wait(timeout)

    def rpc(self, op: str, params: dict[str, Any], *, timeout: float = 30.0) -> dict[str, Any]:
        if self._closed:
            raise ConnectionError(f"reverse agent {self.node_ip} is closed")
        req_id = f"rpc_{secrets.token_hex(8)}"
        ev = threading.Event()
        holder: dict[str, Any] = {}
        with self._state_lock:
            if self._closed:
                raise ConnectionError(f"reverse agent {self.node_ip} is closed")
            self._pending_rpc[req_id] = (ev, holder)
        try:
            ok = self.send_json({"t": "rpc_req", "req_id": req_id, "op": op, "params": params})
            if not ok:
                raise ConnectionError(f"failed to send rpc {op} to {self.node_ip}")
            if not ev.wait(timeout):
                raise TimeoutError(f"reverse agent {self.node_ip} rpc {op!r} timed out after {timeout}s")
            if holder.get("_disconnected"):
                raise ConnectionError(f"reverse agent {self.node_ip} disconnected during rpc {op!r}")
            if not holder.get("ok", False):
                err = str(holder.get("error") or f"rpc {op!r} failed")
                res = holder.get("result")
                if isinstance(res, dict):
                    return {"ok": False, "error": err, **res}
                return {"ok": False, "error": err}
            res = holder.get("result")
            return res if isinstance(res, dict) else {"ok": True, "result": res}
        finally:
            with self._state_lock:
                self._pending_rpc.pop(req_id, None)

    def open_tap(
        self,
        session: str,
        *,
        since_seq: int = 0,
        window: int | None = None,
        pane: int | None = None,
        hist: int = 400,
        max_bytes: int = 262144,
        idle_timeout: float = 10.0,
    ) -> Iterator[tuple[str, int, str]]:
        if self._closed:
            raise ConnectionError(f"reverse agent {self.node_ip} is closed")
        stream_id = f"tap_{secrets.token_hex(8)}"
        q: queue.Queue[tuple[str, int, str] | None] = queue.Queue(maxsize=512)
        with self._state_lock:
            if self._closed:
                raise ConnectionError(f"reverse agent {self.node_ip} is closed")
            self._taps[stream_id] = q
        sent = self.send_json({
            "t": "tap_open",
            "stream_id": stream_id,
            "session": session,
            "since_seq": int(since_seq or 0),
            "window": window,
            "pane": pane,
            "hist": int(hist),
            "max_bytes": int(max_bytes),
        })
        if not sent:
            with self._state_lock:
                self._taps.pop(stream_id, None)
            raise ConnectionError(f"failed to open reverse tap on {self.node_ip}")

        def _gen() -> Iterator[tuple[str, int, str]]:
            try:
                while True:
                    try:
                        item = q.get(timeout=idle_timeout)
                    except queue.Empty:
                        if self._closed:
                            yield ("e", 0, "reverse agent disconnected")
                            return
                        continue
                    if item is None:
                        return
                    yield item
                    if item[0] == "e":
                        return
            finally:
                with self._state_lock:
                    self._taps.pop(stream_id, None)
                if not self._closed:
                    self.send_json({"t": "tap_close", "stream_id": stream_id})

        return _gen()

    def open_tcp_tunnel(self, target_host: str, target_port: int, *, timeout: float = 10.0) -> ReverseTunnelStream:
        if self._closed:
            raise ConnectionError(f"reverse agent {self.node_ip} is closed")
        tun_id = f"tun_{secrets.token_hex(8)}"
        stream = ReverseTunnelStream(self, tun_id)
        with self._state_lock:
            if self._closed:
                raise ConnectionError(f"reverse agent {self.node_ip} is closed")
            self._tunnels[tun_id] = stream
        ok = self.send_json({
            "t": "tunnel_open",
            "tun_id": tun_id,
            "target_host": target_host,
            "target_port": int(target_port),
        })
        if not ok:
            self._drop_tunnel(tun_id)
            raise ConnectionError(f"failed to send tunnel_open to {self.node_ip}")
        stream.wait_open(timeout=timeout)
        return stream

    def _drop_tunnel(self, tun_id: str) -> None:
        with self._state_lock:
            self._tunnels.pop(tun_id, None)

    def serve_loop(self) -> None:
        """Blocking read loop for server-side `/ws/agent` connection."""
        frag_op: int | None = None
        frag_buf = bytearray()
        try:
            while not self._closed:
                frame = ws_read_frame(self._rfile, expect_masked=True)
                if frame is None:
                    break
                fin, opcode, payload = frame
                self.last_seen = time.time()
                if opcode == OP_CLOSE:
                    self._raw_send(ws_encode_frame(OP_CLOSE, b"", masked=False))
                    break
                if opcode == OP_PING:
                    self._raw_send(ws_encode_frame(OP_PONG, payload[:125], masked=False))
                    continue
                if opcode == OP_PONG:
                    continue
                if opcode == OP_CONT:
                    if frag_op is None:
                        break
                    frag_buf.extend(payload)
                    if len(frag_buf) > _WS_MAX_MSG:
                        break
                    if not fin:
                        continue
                    opcode = frag_op
                    payload = bytes(frag_buf)
                    frag_op = None
                    frag_buf.clear()
                elif not fin:
                    frag_op = opcode
                    frag_buf = bytearray(payload)
                    continue

                if opcode == OP_TEXT:
                    try:
                        msg = json.loads(payload.decode("utf-8"))
                    except (UnicodeDecodeError, ValueError):
                        continue
                    if isinstance(msg, dict):
                        self._handle_msg(msg)
        except OSError:
            pass
        finally:
            self.close()

    def _handle_msg(self, msg: dict[str, Any]) -> None:
        mtype = str(msg.get("t") or "")
        if mtype == "agent_hello":
            with self._state_lock:
                nip = str(msg.get("node_ip") or self.node_ip or "").strip()
                if nip:
                    self.node_ip = nip
                self.hostname = str(msg.get("hostname") or self.hostname or "")
                self.version = str(msg.get("version") or self.version or "")
                self.server_id = str(msg.get("server_id") or self.server_id or "")
                sess = msg.get("sessions")
                if isinstance(sess, list):
                    self.sessions = [str(x) for x in sess]
                self.last_seen = time.time()
            self._hello_ev.set()
            if self._hub is not None and self.node_ip:
                self._hub.register_connection(self.node_ip, self)
            self.send_json({"t": "agent_welcome", "ok": True, "node_ip": self.node_ip})
            return

        if mtype == "agent_heartbeat":
            with self._state_lock:
                sess = msg.get("sessions")
                if isinstance(sess, list):
                    self.sessions = [str(x) for x in sess]
                self.last_seen = time.time()
            return

        if mtype == "rpc_res":
            req_id = str(msg.get("req_id") or "")
            with self._state_lock:
                entry = self._pending_rpc.get(req_id)
            if entry is not None:
                ev, holder = entry
                holder["ok"] = bool(msg.get("ok", False))
                holder["result"] = msg.get("result")
                holder["error"] = str(msg.get("error") or "")
                ev.set()
            return

        if mtype == "tap_frame":
            stream_id = str(msg.get("stream_id") or "")
            kind = str(msg.get("kind") or "o")
            seq = int(msg.get("seq") or 0)
            payload = str(msg.get("payload") or "")
            with self._state_lock:
                q = self._taps.get(stream_id)
            if q is not None:
                try:
                    q.put_nowait((kind, seq, payload))
                except queue.Full:
                    pass
            return

        if mtype == "tap_close":
            stream_id = str(msg.get("stream_id") or "")
            with self._state_lock:
                q = self._taps.get(stream_id)
            if q is not None:
                try:
                    q.put_nowait(None)
                except queue.Full:
                    pass
            return

        if mtype == "tunnel_open_ack":
            tun_id = str(msg.get("tun_id") or "")
            with self._state_lock:
                st = self._tunnels.get(tun_id)
            if st is not None:
                st._on_open_ack(bool(msg.get("ok", False)), str(msg.get("error") or ""))
            return

        if mtype == "tunnel_data":
            tun_id = str(msg.get("tun_id") or "")
            with self._state_lock:
                st = self._tunnels.get(tun_id)
            if st is not None:
                b64 = str(msg.get("b64") or "")
                try:
                    raw = base64.b64decode(b64.encode("ascii")) if b64 else b""
                except Exception:  # noqa: BLE001
                    raw = b""
                if raw:
                    st._feed_data(raw)
            return

        if mtype == "tunnel_close":
            tun_id = str(msg.get("tun_id") or "")
            with self._state_lock:
                st = self._tunnels.pop(tun_id, None)
            if st is not None:
                st._feed_eof()

    def close(self) -> None:
        with self._state_lock:
            if self._closed:
                return
            self._closed = True
            pending = list(self._pending_rpc.values())
            self._pending_rpc.clear()
            taps = list(self._taps.values())
            self._taps.clear()
            tunnels = list(self._tunnels.values())
            self._tunnels.clear()
            node_ip = self.node_ip

        for ev, holder in pending:
            holder["_disconnected"] = True
            ev.set()
        for q in taps:
            try:
                q.put_nowait(None)
            except queue.Full:
                pass
        for st in tunnels:
            st._feed_eof()
        if self._hub is not None and node_ip:
            self._hub.unregister_connection(node_ip, self)
        try:
            self.sock.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        try:
            self.sock.close()
        except OSError:
            pass


class ReverseAgentHub:
    """Process-wide hub managing all reverse-connected client agents (`/ws/agent`)."""

    def __init__(self) -> None:
        self._lock = threading.RLock()
        self._conns: dict[str, ReverseAgentConn] = {}

    def register_connection(self, node_ip: str, conn: ReverseAgentConn) -> None:
        old: ReverseAgentConn | None = None
        with self._lock:
            old = self._conns.get(node_ip)
            self._conns[node_ip] = conn
        if old is not None and old is not conn:
            try:
                old.close()
            except Exception:  # noqa: BLE001
                pass

    def unregister_connection(self, node_ip: str, conn: ReverseAgentConn) -> None:
        with self._lock:
            cur = self._conns.get(node_ip)
            if cur is conn:
                del self._conns[node_ip]

    def get_connection(self, node_ip: str) -> ReverseAgentConn | None:
        with self._lock:
            conn = self._conns.get(node_ip)
            if conn is not None and not conn.is_alive:
                del self._conns[node_ip]
                return None
            return conn

    def has_node(self, node_ip: str) -> bool:
        return self.get_connection(node_ip) is not None

    def list_nodes(self) -> list[dict[str, Any]]:
        with self._lock:
            dead = [k for k, v in self._conns.items() if not v.is_alive]
            for k in dead:
                del self._conns[k]
            return [c.metadata() for c in self._conns.values()]

    def rpc(
        self,
        node_ip: str,
        op: str,
        params: dict[str, Any],
        *,
        timeout: float = 30.0,
    ) -> dict[str, Any]:
        conn = self.get_connection(node_ip)
        if conn is None:
            raise ConnectionError(f"no reverse agent connected for node {node_ip}")
        return conn.rpc(op, params, timeout=timeout)

    def open_tap(
        self,
        node_ip: str,
        session: str,
        *,
        since_seq: int = 0,
        window: int | None = None,
        pane: int | None = None,
    ) -> Iterator[tuple[str, int, str]]:
        conn = self.get_connection(node_ip)
        if conn is None:
            raise ConnectionError(f"no reverse agent connected for node {node_ip}")
        return conn.open_tap(session, since_seq=since_seq, window=window, pane=pane)

    def open_tcp_tunnel(
        self,
        node_ip: str,
        target_host: str,
        target_port: int,
        *,
        timeout: float = 10.0,
    ) -> ReverseTunnelStream:
        conn = self.get_connection(node_ip)
        if conn is None:
            raise ConnectionError(f"no reverse agent connected for node {node_ip}")
        return conn.open_tcp_tunnel(target_host, target_port, timeout=timeout)


_HUB_LOCK = threading.Lock()
_HUB_SINGLETON: ReverseAgentHub | None = None


def get_reverse_hub() -> ReverseAgentHub:
    global _HUB_SINGLETON
    if _HUB_SINGLETON is None:
        with _HUB_LOCK:
            if _HUB_SINGLETON is None:
                _HUB_SINGLETON = ReverseAgentHub()
    return _HUB_SINGLETON


def handle_agent_ws_upgrade(
    handler: Any,
    *,
    expected_token: str,
    hub: ReverseAgentHub | None = None,
    on_register: Callable[[dict[str, Any]], None] | None = None,
) -> bool:
    """Upgrade a BaseHTTPRequestHandler GET `/ws/agent` to a ReverseAgentConn.

    Strictly validates `Authorization: Bearer <KORE_AGENT_TOKEN>` (preserving the
    separate agent token domain — never accepts `WB_TOKEN`).
    Blocks in `conn.serve_loop()` until the agent disconnects.
    """
    auth = str(handler.headers.get("Authorization") or "")
    tok = auth[7:].strip() if auth.startswith("Bearer ") else ""
    if expected_token:
        if not tok or not hmac.compare_digest(tok, expected_token):
            body = json.dumps({"ok": False, "error": "unauthorized: KORE_AGENT_TOKEN required"}).encode("utf-8")
            handler.send_response(401)
            handler.send_header("Content-Type", "application/json")
            handler.send_header("Content-Length", str(len(body)))
            handler.send_header("Connection", "close")
            handler.end_headers()
            handler.wfile.write(body)
            handler.close_connection = True
            return False

    ws_key = str(handler.headers.get("Sec-WebSocket-Key") or "").strip()
    upgrade = str(handler.headers.get("Upgrade") or "").strip().lower()
    if not ws_key or upgrade != "websocket":
        body = json.dumps({"ok": False, "error": "websocket upgrade required"}).encode("utf-8")
        handler.send_response(426)
        handler.send_header("Content-Type", "application/json")
        handler.send_header("Content-Length", str(len(body)))
        handler.send_header("Connection", "close")
        handler.end_headers()
        handler.wfile.write(body)
        handler.close_connection = True
        return False

    accept = ws_accept_key(ws_key)
    handler.send_response(101, "Switching Protocols")
    handler.send_header("Upgrade", "websocket")
    handler.send_header("Connection", "Upgrade")
    handler.send_header("Sec-WebSocket-Accept", accept)
    handler.end_headers()
    handler.wfile.flush()
    handler.close_connection = True

    target_hub = hub if hub is not None else get_reverse_hub()
    conn = ReverseAgentConn(
        handler.connection,
        rfile=handler.rfile,
        wfile=handler.wfile,
        hub=target_hub,
    )
    if on_register is not None:
        def _notify_once() -> None:
            if conn.wait_hello(timeout=10.0) and conn.node_ip:
                try:
                    on_register(conn.metadata())
                except Exception:  # noqa: BLE001
                    pass
        threading.Thread(target=_notify_once, daemon=True, name="kore-rev-notify").start()

    conn.serve_loop()
    return True


# ----------------------------------------------------------------- Client-Side Outbound WS


class ReverseAuthRejected(RuntimeError):
    """Server rejected `KORE_AGENT_TOKEN` during `/ws/agent` handshake (401/403)."""


class ReverseAgentClient:
    """Pure-stdlib outbound RFC 6455 WS client connecting a NAT/firewalled node to `/ws/agent`."""

    def __init__(
        self,
        server_url: str,
        *,
        token: str,
        node_ip: str,
        hostname: str = "",
        version: str = "0.9.0",
        server_id: str = "",
        sessions_fn: Callable[[], list[str]] | None = None,
        rpc_handler: Callable[[str, dict[str, Any]], dict[str, Any]] | None = None,
        tap_handler: Callable[[str, dict[str, Any], Callable[[str, int, str], bool], threading.Event], None] | None = None,
        ssl_context: ssl.SSLContext | None = None,
        heartbeat_s: float = 15.0,
        backoff_base_s: float = 1.0,
        backoff_max_s: float = 30.0,
    ) -> None:
        self.server_url = server_url.rstrip("/")
        self.token = token
        self.node_ip = node_ip
        self.hostname = hostname or socket.gethostname()
        self.version = version
        self.server_id = server_id
        self._sessions_fn = sessions_fn or (lambda: [])
        self._rpc_handler = rpc_handler
        self._tap_handler = tap_handler
        self._ssl_context = ssl_context
        self.heartbeat_s = heartbeat_s
        self.backoff_base_s = backoff_base_s
        self.backoff_max_s = backoff_max_s

        self._sock: socket.socket | None = None
        self._send_lock = threading.Lock()
        self._active_taps: dict[str, threading.Event] = {}
        self._active_tunnels: dict[str, socket.socket] = {}
        self._res_lock = threading.Lock()
        self._connected_ev = threading.Event()

    def _ws_endpoint(self) -> tuple[bool, str, int, str]:
        u = urlsplit(self.server_url)
        scheme = (u.scheme or "http").lower()
        use_tls = scheme in ("https", "wss")
        host = u.hostname or "127.0.0.1"
        port = u.port or (443 if use_tls else 80)
        base_path = (u.path or "").rstrip("/")
        path = base_path if base_path.endswith("/ws/agent") else f"{base_path}/ws/agent"
        return use_tls, host, port, path

    def _raw_send(self, frame: bytes) -> bool:
        with self._send_lock:
            sock = self._sock
            if sock is None:
                return False
            try:
                sock.sendall(frame)
                return True
            except OSError:
                return False

    def send_json(self, obj: dict[str, Any]) -> bool:
        raw = json.dumps(obj, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        return self._raw_send(ws_encode_frame(OP_TEXT, raw, masked=True))

    def connect_once(self, stop_event: threading.Event | None = None) -> None:
        """Connect once, perform RFC 6455 handshake, send agent_hello, and serve until EOF."""
        use_tls, host, port, path = self._ws_endpoint()
        raw_sock = socket.create_connection((host, port), timeout=15.0)
        sock: socket.socket = raw_sock
        if use_tls:
            ctx = self._ssl_context or build_ssl_context(server_side=False)
            assert ctx is not None
            sock = ctx.wrap_socket(raw_sock, server_hostname=host)
        sock.settimeout(None)
        try:
            ws_key = base64.b64encode(secrets.token_bytes(16)).decode("ascii")
            host_hdr = f"{host}:{port}" if port not in (80, 443) else host
            lines = [
                f"GET {path} HTTP/1.1",
                f"Host: {host_hdr}",
                "Upgrade: websocket",
                "Connection: Upgrade",
                f"Sec-WebSocket-Key: {ws_key}",
                "Sec-WebSocket-Version: 13",
            ]
            if self.token:
                lines.append(f"Authorization: Bearer {self.token}")
            req = ("\r\n".join(lines) + "\r\n\r\n").encode("ascii")
            sock.sendall(req)

            # Read HTTP upgrade response headers byte-by-byte to avoid over-reading WS frames
            hdr_buf = bytearray()
            while b"\r\n\r\n" not in hdr_buf:
                b = sock.recv(1)
                if not b:
                    raise ConnectionError("EOF during WebSocket handshake")
                hdr_buf.extend(b)
                if len(hdr_buf) > 16384:
                    raise ConnectionError("WebSocket handshake header too large")
            hdr_text = hdr_buf.decode("iso-8859-1", errors="replace")
            status_line = hdr_text.split("\r\n", 1)[0]
            parts = status_line.split(" ", 2)
            status_code = int(parts[1]) if len(parts) >= 2 and parts[1].isdigit() else 0
            if status_code in (401, 403):
                raise ReverseAuthRejected(f"reverse WS handshake rejected (HTTP {status_code})")
            if status_code != 101:
                raise ConnectionError(f"unexpected WebSocket handshake status: {status_line!r}")

            headers: dict[str, str] = {}
            for line in hdr_text.split("\r\n")[1:]:
                if ":" in line:
                    k, v = line.split(":", 1)
                    headers[k.strip().lower()] = v.strip()
            expected_accept = ws_accept_key(ws_key)
            if headers.get("sec-websocket-accept", "") != expected_accept:
                raise ConnectionError("invalid Sec-WebSocket-Accept from server")

            with self._send_lock:
                self._sock = sock
            self._connected_ev.set()

            self.send_json({
                "t": "agent_hello",
                "node_ip": self.node_ip,
                "hostname": self.hostname,
                "version": self.version,
                "server_id": self.server_id,
                "sessions": self._sessions_fn(),
            })

            local_stop = threading.Event()
            hb_thread = threading.Thread(
                target=self._heartbeat_worker,
                args=(local_stop, stop_event),
                daemon=True,
                name="kore-rev-hb",
            )
            hb_thread.start()

            try:
                self._read_loop(sock, stop_event)
            finally:
                local_stop.set()
        finally:
            self._connected_ev.clear()
            self._cleanup_resources()
            with self._send_lock:
                if self._sock is sock:
                    self._sock = None
            try:
                sock.close()
            except OSError:
                pass

    def wait_connected(self, timeout: float = 5.0) -> bool:
        return self._connected_ev.wait(timeout)

    def _heartbeat_worker(self, local_stop: threading.Event, global_stop: threading.Event | None) -> None:
        while not local_stop.wait(self.heartbeat_s):
            if global_stop is not None and global_stop.is_set():
                return
            ok = self.send_json({
                "t": "agent_heartbeat",
                "node_ip": self.node_ip,
                "sessions": self._sessions_fn(),
            })
            if not ok:
                return

    def _read_loop(self, sock: socket.socket, stop_event: threading.Event | None) -> None:
        frag_op: int | None = None
        frag_buf = bytearray()
        while True:
            if stop_event is not None and stop_event.is_set():
                self._raw_send(ws_encode_frame(OP_CLOSE, b"", masked=True))
                return
            frame = ws_read_frame(sock, expect_masked=False)
            if frame is None:
                return
            fin, opcode, payload = frame
            if opcode == OP_CLOSE:
                self._raw_send(ws_encode_frame(OP_CLOSE, b"", masked=True))
                return
            if opcode == OP_PING:
                self._raw_send(ws_encode_frame(OP_PONG, payload[:125], masked=True))
                continue
            if opcode == OP_PONG:
                continue
            if opcode == OP_CONT:
                if frag_op is None:
                    return
                frag_buf.extend(payload)
                if len(frag_buf) > _WS_MAX_MSG:
                    return
                if not fin:
                    continue
                opcode = frag_op
                payload = bytes(frag_buf)
                frag_op = None
                frag_buf.clear()
            elif not fin:
                frag_op = opcode
                frag_buf = bytearray(payload)
                continue

            if opcode == OP_TEXT:
                try:
                    msg = json.loads(payload.decode("utf-8"))
                except (UnicodeDecodeError, ValueError):
                    continue
                if isinstance(msg, dict):
                    self._dispatch_msg(msg)

    def _dispatch_msg(self, msg: dict[str, Any]) -> None:
        mtype = str(msg.get("t") or "")
        if mtype == "rpc_req":
            threading.Thread(target=self._handle_rpc, args=(msg,), daemon=True).start()
        elif mtype == "tap_open":
            threading.Thread(target=self._handle_tap_open, args=(msg,), daemon=True).start()
        elif mtype == "tap_close":
            sid = str(msg.get("stream_id") or "")
            with self._res_lock:
                ev = self._active_taps.pop(sid, None)
            if ev is not None:
                ev.set()
        elif mtype == "tunnel_open":
            threading.Thread(target=self._handle_tunnel_open, args=(msg,), daemon=True).start()
        elif mtype == "tunnel_data":
            tid = str(msg.get("tun_id") or "")
            with self._res_lock:
                tsock = self._active_tunnels.get(tid)
            if tsock is not None:
                try:
                    raw = base64.b64decode(str(msg.get("b64") or "").encode("ascii"))
                    if raw:
                        tsock.sendall(raw)
                except Exception:  # noqa: BLE001
                    self._close_local_tunnel(tid)
        elif mtype == "tunnel_close":
            self._close_local_tunnel(str(msg.get("tun_id") or ""))

    def _handle_rpc(self, msg: dict[str, Any]) -> None:
        req_id = str(msg.get("req_id") or "")
        op = str(msg.get("op") or "")
        params = msg.get("params") if isinstance(msg.get("params"), dict) else {}
        if self._rpc_handler is None:
            self.send_json({"t": "rpc_res", "req_id": req_id, "ok": False, "error": "no rpc handler"})
            return
        try:
            res = self._rpc_handler(op, params)
            self.send_json({"t": "rpc_res", "req_id": req_id, "ok": True, "result": res})
        except Exception as exc:  # noqa: BLE001
            self.send_json({"t": "rpc_res", "req_id": req_id, "ok": False, "error": f"{type(exc).__name__}: {exc}"})

    def _handle_tap_open(self, msg: dict[str, Any]) -> None:
        stream_id = str(msg.get("stream_id") or "")
        if not stream_id:
            return
        stop_ev = threading.Event()
        with self._res_lock:
            self._active_taps[stream_id] = stop_ev

        def emit(kind: str, seq: int = 0, payload: str = "") -> bool:
            if stop_ev.is_set():
                return False
            return self.send_json({
                "t": "tap_frame",
                "stream_id": stream_id,
                "kind": kind,
                "seq": int(seq),
                "payload": payload,
            })

        try:
            if self._tap_handler is None:
                emit("e", 0, "tap handler not configured")
            else:
                self._tap_handler(stream_id, msg, emit, stop_ev)
        except Exception as exc:  # noqa: BLE001
            emit("e", 0, f"{type(exc).__name__}: {exc}")
        finally:
            with self._res_lock:
                self._active_taps.pop(stream_id, None)
            self.send_json({"t": "tap_close", "stream_id": stream_id})

    def _handle_tunnel_open(self, msg: dict[str, Any]) -> None:
        tun_id = str(msg.get("tun_id") or "")
        host = str(msg.get("target_host") or "127.0.0.1")
        port = int(msg.get("target_port") or 0)
        try:
            tsock = socket.create_connection((host, port), timeout=10.0)
        except OSError as exc:
            self.send_json({"t": "tunnel_open_ack", "tun_id": tun_id, "ok": False, "error": str(exc)})
            return
        with self._res_lock:
            self._active_tunnels[tun_id] = tsock
        self.send_json({"t": "tunnel_open_ack", "tun_id": tun_id, "ok": True})
        try:
            while True:
                data = tsock.recv(32768)
                if not data:
                    break
                ok = self.send_json({
                    "t": "tunnel_data",
                    "tun_id": tun_id,
                    "b64": base64.b64encode(data).decode("ascii"),
                })
                if not ok:
                    break
        except OSError:
            pass
        finally:
            self._close_local_tunnel(tun_id)
            self.send_json({"t": "tunnel_close", "tun_id": tun_id})

    def _close_local_tunnel(self, tun_id: str) -> None:
        with self._res_lock:
            tsock = self._active_tunnels.pop(tun_id, None)
        if tsock is not None:
            try:
                tsock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            try:
                tsock.close()
            except OSError:
                pass

    def _cleanup_resources(self) -> None:
        with self._res_lock:
            taps = list(self._active_taps.values())
            self._active_taps.clear()
            tunnels = list(self._active_tunnels.values())
            self._active_tunnels.clear()
        for ev in taps:
            ev.set()
        for tsock in tunnels:
            try:
                tsock.close()
            except OSError:
                pass

    def close(self) -> None:
        self._cleanup_resources()
        with self._send_lock:
            sock = self._sock
            self._sock = None
        if sock is not None:
            try:
                sock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            try:
                sock.close()
            except OSError:
                pass

    def run_forever(
        self,
        stop_event: threading.Event,
        *,
        on_disconnect: Callable[[str], None] | None = None,
    ) -> int:
        """Reconnect with exponential backoff (1s -> 30s + jitter). Returns 3 on auth rejection."""
        attempt = 0
        while not stop_event.is_set():
            started = time.monotonic()
            try:
                self.connect_once(stop_event)
                reason = "connection closed"
            except ReverseAuthRejected as exc:
                if on_disconnect:
                    on_disconnect(str(exc))
                return 3
            except Exception as exc:  # noqa: BLE001
                reason = f"{type(exc).__name__}: {exc}"
            if stop_event.is_set():
                return 0
            if time.monotonic() - started > 5.0:
                attempt = 0
            delay = min(self.backoff_max_s, self.backoff_base_s * (2 ** min(attempt, 8)))
            delay = delay * (0.8 + random.random() * 0.4)
            attempt += 1
            if on_disconnect:
                on_disconnect(f"{reason}; retrying in {delay:.1f}s")
            stop_event.wait(delay)
        return 0


# ----------------------------------------------------------------- Agent HTTP Keep-Alive Pool (REX-24)


class AgentHttpError(RuntimeError):
    """HTTP error raised by AgentHttpPool when agent returns non-2xx status."""

    def __init__(self, status: int, reason: str, body: bytes = b"") -> None:
        self.code = status
        self.status = status
        self.reason = reason
        self.body = body
        super().__init__(f"HTTP Error {status}: {reason}")


class _PooledConn:
    __slots__ = ("conn", "last_used")

    def __init__(self, conn: http.client.HTTPConnection) -> None:
        self.conn = conn
        self.last_used = time.monotonic()


class AgentHttpPool:
    """Thread-safe stdlib HTTP/HTTPS keep-alive connection pool for kore-bridge -> kore-agent."""

    def __init__(
        self,
        *,
        max_per_host: int = 8,
        idle_ttl_s: float = 60.0,
        ssl_context: ssl.SSLContext | None = None,
    ) -> None:
        self.max_per_host = max(1, int(max_per_host))
        self.idle_ttl_s = float(idle_ttl_s)
        self._ssl_context = ssl_context
        self._lock = threading.Lock()
        self._pools: dict[tuple[str, str, int], collections.deque[_PooledConn]] = {}
        self._created_count = 0
        self._reused_count = 0

    def stats(self) -> dict[str, int]:
        with self._lock:
            pooled = sum(len(q) for q in self._pools.values())
            return {
                "created": self._created_count,
                "reused": self._reused_count,
                "pooled": pooled,
            }

    def _parse_target(self, url: str) -> tuple[str, str, int, str]:
        u = urlsplit(url)
        scheme = (u.scheme or "http").lower()
        host = u.hostname or "127.0.0.1"
        port = u.port or (443 if scheme == "https" else 80)
        base_path = (u.path or "").rstrip("/")
        return scheme, host, port, base_path

    def _make_conn(self, scheme: str, host: str, port: int, timeout: float) -> http.client.HTTPConnection:
        with self._lock:
            self._created_count += 1
        if scheme == "https":
            ctx = self._ssl_context or build_ssl_context(server_side=False)
            return http.client.HTTPSConnection(host, port, timeout=timeout, context=ctx)
        return http.client.HTTPConnection(host, port, timeout=timeout)

    def _acquire(self, scheme: str, host: str, port: int, timeout: float) -> tuple[http.client.HTTPConnection, bool]:
        key = (scheme, host, port)
        now = time.monotonic()
        with self._lock:
            q = self._pools.get(key)
            while q:
                entry = q.pop()
                if now - entry.last_used > self.idle_ttl_s or entry.conn.sock is None:
                    try:
                        entry.conn.close()
                    except Exception:  # noqa: BLE001
                        pass
                    continue
                self._reused_count += 1
                if entry.conn.sock is not None:
                    try:
                        entry.conn.sock.settimeout(timeout)
                    except OSError:
                        try:
                            entry.conn.close()
                        except Exception:  # noqa: BLE001
                            pass
                        continue
                entry.conn.timeout = timeout
                return entry.conn, True
        return self._make_conn(scheme, host, port, timeout), False

    def _release(self, scheme: str, host: str, port: int, conn: http.client.HTTPConnection) -> None:
        key = (scheme, host, port)
        if conn.sock is None:
            try:
                conn.close()
            except Exception:  # noqa: BLE001
                pass
            return
        with self._lock:
            q = self._pools.setdefault(key, collections.deque())
            if len(q) >= self.max_per_host:
                try:
                    conn.close()
                except Exception:  # noqa: BLE001
                    pass
                return
            q.append(_PooledConn(conn))

    def request(
        self,
        url: str,
        path: str,
        *,
        method: str = "GET",
        body: bytes | None = None,
        headers: dict[str, str] | None = None,
        query: dict[str, Any] | None = None,
        timeout: float = 45.0,
    ) -> tuple[int, dict[str, str], bytes]:
        scheme, host, port, base_path = self._parse_target(url)
        full_path = f"{base_path}{path}" if path.startswith("/") else f"{base_path}/{path}"
        if query:
            full_path += "?" + urlencode(query)
        req_headers = {"Connection": "keep-alive"}
        if headers:
            req_headers.update(headers)
        if body is not None and "Content-Length" not in req_headers:
            req_headers["Content-Length"] = str(len(body))

        for attempt in range(2):
            conn, reused = self._acquire(scheme, host, port, timeout)
            try:
                conn.request(method, full_path, body=body, headers=req_headers)
                resp = conn.getresponse()
                data = resp.read()
                status = resp.status
                reason = resp.reason
                resp_headers = {k.lower(): v for k, v in resp.getheaders()}
                conn_hdr = resp_headers.get("connection", "").lower()
                if resp.will_close or conn_hdr == "close":
                    conn.close()
                else:
                    self._release(scheme, host, port, conn)
                return status, resp_headers, data
            except (
                http.client.RemoteDisconnected,
                http.client.CannotSendRequest,
                http.client.BadStatusLine,
                BrokenPipeError,
                ConnectionResetError,
            ):
                try:
                    conn.close()
                except Exception:  # noqa: BLE001
                    pass
                if reused and attempt == 0:
                    continue
                raise
            except Exception:
                try:
                    conn.close()
                except Exception:  # noqa: BLE001
                    pass
                raise
        raise RuntimeError("unreachable")

    def post_json(
        self,
        url: str,
        path: str,
        payload: dict[str, Any],
        *,
        token: str = "",
        headers: dict[str, str] | None = None,
        timeout: float = 45.0,
    ) -> Any:
        hdrs = {"Content-Type": "application/json"}
        if token:
            hdrs["Authorization"] = f"Bearer {token}"
        if headers:
            hdrs.update(headers)
        raw_body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        status, _, data = self.request(
            url, path, method="POST", body=raw_body, headers=hdrs, timeout=timeout
        )
        if status < 200 or status >= 300:
            raise AgentHttpError(status, http.client.responses.get(status, "Error"), data)
        return json.loads(data.decode("utf-8"))

    def open_stream(
        self,
        url: str,
        path: str,
        *,
        query: dict[str, Any] | None = None,
        token: str = "",
        headers: dict[str, str] | None = None,
        timeout: float = 6.0,
    ) -> http.client.HTTPResponse:
        """Open a dedicated streaming GET connection (not returned to keep-alive pool)."""
        scheme, host, port, base_path = self._parse_target(url)
        full_path = f"{base_path}{path}" if path.startswith("/") else f"{base_path}/{path}"
        if query:
            full_path += "?" + urlencode(query)
        hdrs: dict[str, str] = {"Connection": "close"}
        if token:
            hdrs["Authorization"] = f"Bearer {token}"
        if headers:
            hdrs.update(headers)
        conn = self._make_conn(scheme, host, port, timeout)
        try:
            conn.request("GET", full_path, headers=hdrs)
            resp = conn.getresponse()
            if resp.status < 200 or resp.status >= 300:
                body = resp.read()
                conn.close()
                raise AgentHttpError(resp.status, resp.reason, body)
            return resp
        except Exception:
            try:
                conn.close()
            except Exception:  # noqa: BLE001
                pass
            raise

    def close_all(self) -> None:
        with self._lock:
            pools = list(self._pools.values())
            self._pools.clear()
        for q in pools:
            while q:
                entry = q.popleft()
                try:
                    entry.conn.close()
                except Exception:  # noqa: BLE001
                    pass


_DEFAULT_POOL_LOCK = threading.Lock()
_DEFAULT_POOL: AgentHttpPool | None = None


def get_agent_http_pool() -> AgentHttpPool:
    global _DEFAULT_POOL
    if _DEFAULT_POOL is None:
        with _DEFAULT_POOL_LOCK:
            if _DEFAULT_POOL is None:
                _DEFAULT_POOL = AgentHttpPool()
    return _DEFAULT_POOL
