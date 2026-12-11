"""Independent persistent per-node Native PTY daemon, client, backend, and tap.

100% Python stdlib only.

Architecture:
- `PtyDaemon` runs as a detached background process (`start_new_session=True`),
  listening on a host-local Unix domain socket (`$KORE_RUNTIME_DIR/pty/daemon.sock`,
  mode 0600) with PID file `daemon.pid`. Because it is independent of the workbench
  HTTP server, Native PTY sessions survive `kore server --restart` and `kore upgrade`.
- All live PTY master fds and client control/stream sockets are multiplexed in a
  single non-blocking `selectors.DefaultSelector` event loop.
- Every output chunk, resize, and exit event receives a monotonic `seq` stored in a
  bounded in-memory ring (default 4 MiB/session) so reconnecting clients can pass
  `since_seq` (or 0 for full replay) and receive zero lost frames in exact order.
- Exclusive resize lease prevents background tabs from thrashing PTY dimensions
  unless `force=True`, the owner disconnects, or the lease expires (default 30s).
- `NativePtyTap` matches `PaneTap`'s exact `start()` / `pull(max_wait)` / `close()`
  interface and emits the exact `r/o/g/h/e` wire protocol for zero-change xterm.js
  integration.
"""

from __future__ import annotations

import argparse
import base64
import errno
import fcntl
import json
import os
import pty
import re
import secrets
import selectors
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import termios
import threading
import time
from collections import deque
from dataclasses import dataclass
from typing import Any, Callable, Iterator

try:
    from kore.backends.base import (
        AgentProvider,
        SessionMeta,
        SessionSpec,
        SessionView,
        build_provider_command,
        normalize_session_name,
        provider_env_overrides,
        runtime_dir as _default_kore_runtime_dir,
    )
except ModuleNotFoundError:
    # Support isolated invocation (`python3 -I /path/to/src/kore/backends/native_pty.py --daemon`)
    # where neither script dir nor PYTHONPATH is on sys.path.
    _pkg_src = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
    if _pkg_src not in sys.path:
        sys.path.insert(0, _pkg_src)
    from kore.backends.base import (
        AgentProvider,
        SessionMeta,
        SessionSpec,
        SessionView,
        build_provider_command,
        normalize_session_name,
        provider_env_overrides,
        runtime_dir as _default_kore_runtime_dir,
    )

DEFAULT_RING_MAX_BYTES = 4 * 1024 * 1024  # 4 MiB per session
DEFAULT_RESIZE_LEASE_TTL = 30.0
DEFAULT_STREAM_OUTBUF_MAX = 8 * 1024 * 1024
MAX_UNIX_SOCK_PATH = 104
_ANSI_STRIP_RE = re.compile(
    r"\x1b(?:\][^\x07\x1b]*(?:\x07|\x1b\\)|\[[0-?]*[ -/]*[@-~]|[@-Z\\-_])"
)


def pty_runtime_dir(runtime_dir: str | None = None) -> str:
    """Resolve the host-local runtime directory for the PTY daemon."""
    if runtime_dir:
        return os.path.abspath(runtime_dir)
    return os.path.join(_default_kore_runtime_dir(), "pty")


def _set_winsize(fd: int, cols: int, rows: int) -> None:
    """Apply TIOCSWINSZ on a PTY fd (ws_row, ws_col, ws_xpixel, ws_ypixel)."""
    winsz = struct.pack("HHHH", int(rows), int(cols), 0, 0)
    fcntl.ioctl(fd, termios.TIOCSWINSZ, winsz)


def _trim_front_escape_safe(data: bytes, keep_bytes: int) -> bytes:
    """Trim bytes from the front while avoiding mid-UTF-8 or mid-CSI cuts."""
    if len(data) <= keep_bytes:
        return data
    view = data[-keep_bytes:]
    idx = 0
    n = len(view)
    # Skip leading UTF-8 continuation bytes (10xxxxxx).
    while idx < n and (view[idx] & 0xC0) == 0x80:
        idx += 1
    # If we cut right inside an escape sequence before its final byte, skip past it.
    if idx < n and view[idx] == 0x1B:
        return view[idx:]
    # Check if a CSI tail (digits/semicolons/? followed by CSI final byte) sits right at front
    # without a preceding ESC; if so and it precedes a newline/ESC, advance past it.
    scan = idx
    while scan < min(n, idx + 32) and view[scan] in b"0123456789;?:":
        scan += 1
    if scan > idx and scan < n and 0x40 <= view[scan] <= 0x7E:
        idx = scan + 1
    return view[idx:]


@dataclass
class _RingEvent:
    seq: int
    kind: str  # "output" | "resize" | "exit"
    ts: float
    data: bytes = b""
    cols: int = 0
    rows: int = 0
    owner: str = ""
    code: int | None = None

    def byte_cost(self) -> int:
        if self.kind == "output":
            return len(self.data)
        return 64

    def to_wire(self, *, replay: bool = False) -> dict[str, Any]:
        if self.kind == "output":
            ev: dict[str, Any] = {
                "type": "output",
                "seq": self.seq,
                "ts": self.ts,
                "data_b64": base64.b64encode(self.data).decode("ascii"),
            }
        elif self.kind == "resize":
            ev = {
                "type": "resize",
                "seq": self.seq,
                "ts": self.ts,
                "cols": self.cols,
                "rows": self.rows,
            }
            if self.owner:
                ev["owner"] = self.owner
        else:
            ev = {
                "type": "exit",
                "seq": self.seq,
                "ts": self.ts,
                "code": 0 if self.code is None else self.code,
            }
        if replay:
            ev["replay"] = True
        return ev


class EventRing:
    """Bounded monotonic-sequence event ring for replayable PTY output/resize/exit."""

    def __init__(self, max_bytes: int = DEFAULT_RING_MAX_BYTES, initial_cols: int = 120, initial_rows: int = 36) -> None:
        self.max_bytes = max(4096, int(max_bytes))
        self.seq: int = 0
        self.base_seq: int = 0
        self.base_geom: tuple[int, int] = (int(initial_cols), int(initial_rows))
        self._entries: deque[_RingEvent] = deque()
        self._bytes: int = 0

    @property
    def buffered_bytes(self) -> int:
        return self._bytes

    def _append(self, entry: _RingEvent) -> _RingEvent:
        self._entries.append(entry)
        self._bytes += entry.byte_cost()
        self._enforce_cap()
        return entry

    def _enforce_cap(self) -> None:
        while len(self._entries) > 1 and self._bytes > self.max_bytes:
            old = self._entries.popleft()
            self._bytes -= old.byte_cost()
            self.base_seq = old.seq
            if old.kind == "resize":
                self.base_geom = (old.cols, old.rows)
        if len(self._entries) == 1 and self._bytes > self.max_bytes:
            only = self._entries[0]
            if only.kind == "output" and len(only.data) > self.max_bytes:
                trimmed = _trim_front_escape_safe(only.data, self.max_bytes)
                self._bytes -= len(only.data) - len(trimmed)
                only.data = trimmed

    def append_output(self, data: bytes, ts: float | None = None) -> _RingEvent:
        self.seq += 1
        return self._append(
            _RingEvent(seq=self.seq, kind="output", ts=time.time() if ts is None else ts, data=data)
        )

    def append_resize(self, cols: int, rows: int, owner: str = "", ts: float | None = None) -> _RingEvent:
        self.seq += 1
        return self._append(
            _RingEvent(
                seq=self.seq,
                kind="resize",
                ts=time.time() if ts is None else ts,
                cols=int(cols),
                rows=int(rows),
                owner=owner,
            )
        )

    def append_exit(self, code: int, ts: float | None = None) -> _RingEvent:
        self.seq += 1
        return self._append(
            _RingEvent(seq=self.seq, kind="exit", ts=time.time() if ts is None else ts, code=int(code))
        )

    def events_since(self, since_seq: int) -> tuple[list[dict[str, Any]], bool]:
        """Return (wire_events, truncated) for all buffered events with seq > since_seq."""
        since = max(0, int(since_seq))
        truncated = since > 0 and since < self.base_seq
        out = [ev.to_wire(replay=True) for ev in self._entries if ev.seq > since]
        return out, truncated

    def tail_text(
        self,
        *,
        lines: int = 120,
        ansi: bool = False,
        max_bytes: int = 262144,
    ) -> str:
        """Extract the trailing text lines from buffered output chunks.

        Gives Native PTY sessions first-class read/preview/SSE-fallback support
        without needing tmux capture-pane.
        """
        cap = max(4096, int(max_bytes or 262144))
        chunks: list[bytes] = []
        total = 0
        for ev in reversed(self._entries):
            if ev.kind != "output" or not ev.data:
                continue
            chunks.append(ev.data)
            total += len(ev.data)
            if total >= cap:
                break
        if not chunks:
            return ""
        chunks.reverse()
        raw = b"".join(chunks)
        if len(raw) > cap:
            raw = _trim_front_escape_safe(raw, cap)
        text = raw.decode("utf-8", errors="replace").replace("\r\n", "\n")
        if not ansi:
            text = _ANSI_STRIP_RE.sub("", text)
            # Simulate basic carriage-return overwrite on single lines for clean previews
            cleaned_lines: list[str] = []
            for line in text.split("\n"):
                if "\r" in line:
                    line = line.rsplit("\r", 1)[-1]
                cleaned_lines.append(line)
            line_list = cleaned_lines
        else:
            line_list = text.split("\n")
        want = max(1, int(lines or 120))
        return "\n".join(line_list[-want:])


class _ClientConn:
    """One non-blocking Unix socket client connection inside PtyDaemon."""

    def __init__(self, sock: socket.socket) -> None:
        self.sock = sock
        self.fd = sock.fileno()
        self.in_buf = bytearray()
        self.out_buf = bytearray()
        self.mode: str = "control"  # "control" | "stream"
        self.session_name: str = ""
        self.client_id: str = ""
        self.close_after_flush: bool = False


class _PtySession:
    """One live (or recently exited) PTY child managed by PtyDaemon."""

    def __init__(
        self,
        *,
        name: str,
        provider: AgentProvider,
        cwd: str,
        resolved_cwd: str,
        cols: int,
        rows: int,
        role: str,
        default_view: SessionView,
        node_ip: str,
        command: list[str],
        proc: subprocess.Popen,
        master_fd: int,
        ring_max_bytes: int,
        resize_lease_ttl: float,
        ephemeral: bool = False,
    ) -> None:
        self.id = name
        self.name = name
        self.provider: AgentProvider = provider
        self.cwd = cwd
        self.resolved_cwd = resolved_cwd
        self.cols = int(cols)
        self.rows = int(rows)
        self.role = role
        self.default_view: SessionView = default_view
        self.node_ip = node_ip
        self.command = list(command)
        self.proc = proc
        self.pid: int = proc.pid
        self.pgid: int = proc.pid  # start_new_session=True makes pid == pgid
        self.master_fd: int | None = master_fd
        self.created_at = time.time()
        self.status: str = "running"
        self.exit_code: int | None = None
        self.ring = EventRing(max_bytes=ring_max_bytes, initial_cols=cols, initial_rows=rows)
        self.write_buf = bytearray()
        self.subscribers: list[_ClientConn] = []
        self.resize_owner: str = ""
        self.resize_owner_ts: float = 0.0
        self.resize_lease_ttl: float = float(resize_lease_ttl)
        self.provider_session_id: str = ""
        self.transcript_path: str = ""
        self.ephemeral: bool = bool(ephemeral)

    def active_resize_owner(self, now: float | None = None) -> str:
        if not self.resize_owner:
            return ""
        cur = time.time() if now is None else now
        if cur - self.resize_owner_ts >= self.resize_lease_ttl:
            self.resize_owner = ""
            self.resize_owner_ts = 0.0
            return ""
        return self.resize_owner

    def to_meta_dict(self) -> dict[str, Any]:
        return {
            "id": self.id,
            "name": self.name,
            "backend": "native-pty",
            "provider": self.provider,
            "node_ip": self.node_ip,
            "cwd": self.cwd,
            "resolved_cwd": self.resolved_cwd,
            "cols": self.cols,
            "rows": self.rows,
            "status": self.status,
            "pid": self.pid,
            "pgid": self.pgid,
            "exit_code": self.exit_code,
            "created_at": self.created_at,
            "role": self.role,
            "default_view": self.default_view,
            "provider_session_id": self.provider_session_id,
            "transcript_path": self.transcript_path,
            "seq": self.ring.seq,
            "resize_owner": self.active_resize_owner(),
            "subscribers": len(self.subscribers),
            "ephemeral": self.ephemeral,
        }


def _child_preexec() -> None:
    """Configure child session: reset signals and attach slave PTY as CTTY."""
    for sig in (signal.SIGPIPE, signal.SIGHUP, signal.SIGTERM, signal.SIGINT):
        try:
            signal.signal(sig, signal.SIG_DFL)
        except (ValueError, OSError):
            pass
    try:
        fcntl.ioctl(0, termios.TIOCSCTTY, 0)
    except OSError:
        pass


class PtyDaemon:
    """Independent per-node PTY daemon multiplexed by selectors.DefaultSelector."""

    def __init__(
        self,
        runtime_dir: str | None = None,
        *,
        node_ip: str = "127.0.0.1",
        ring_max_bytes: int = DEFAULT_RING_MAX_BYTES,
        resize_lease_ttl: float = DEFAULT_RESIZE_LEASE_TTL,
    ) -> None:
        self.runtime_dir = pty_runtime_dir(runtime_dir)
        self.socket_path = os.path.join(self.runtime_dir, "daemon.sock")
        self.pid_path = os.path.join(self.runtime_dir, "daemon.pid")
        self.sessions_dir = os.path.join(self.runtime_dir, "sessions")
        if len(self.socket_path.encode("utf-8")) > MAX_UNIX_SOCK_PATH:
            raise ValueError(
                f"Unix socket path too long ({len(self.socket_path)} bytes > {MAX_UNIX_SOCK_PATH}): "
                f"{self.socket_path}"
            )
        self.node_ip = node_ip
        self.ring_max_bytes = int(ring_max_bytes)
        self.resize_lease_ttl = float(resize_lease_ttl)
        self.started_at = time.time()
        self._selector = selectors.DefaultSelector()
        self._server_sock: socket.socket | None = None
        self._sessions: dict[str, _PtySession] = {}
        self._fd_to_session: dict[int, _PtySession] = {}
        self._clients: dict[int, _ClientConn] = {}
        self._stop = False
        self._kill_on_shutdown = True

    # ------------------------------------------------------------------ lifecycle

    def _prepare_runtime_dir(self) -> None:
        os.makedirs(self.runtime_dir, mode=0o700, exist_ok=True)
        os.makedirs(self.sessions_dir, mode=0o700, exist_ok=True)
        try:
            os.chmod(self.runtime_dir, 0o700)
        except OSError:
            pass

    def _write_pidfile(self) -> None:
        tmp = f"{self.pid_path}.tmp.{os.getpid()}"
        with open(tmp, "w", encoding="utf-8") as f:
            f.write(f"{os.getpid()}\n")
        os.replace(tmp, self.pid_path)

    def _persist_session(self, sess: _PtySession) -> None:
        path = os.path.join(self.sessions_dir, f"{sess.name}.json")
        tmp = f"{path}.tmp.{os.getpid()}"
        try:
            with open(tmp, "w", encoding="utf-8") as f:
                json.dump(sess.to_meta_dict(), f, ensure_ascii=False)
            os.replace(tmp, path)
        except OSError:
            pass

    def _remove_session_file(self, name: str) -> None:
        path = os.path.join(self.sessions_dir, f"{name}.json")
        try:
            os.unlink(path)
        except FileNotFoundError:
            pass
        except OSError:
            pass

    def _bind_socket(self) -> None:
        self._prepare_runtime_dir()
        if os.path.exists(self.socket_path):
            try:
                os.unlink(self.socket_path)
            except OSError:
                pass
        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        srv.bind(self.socket_path)
        os.chmod(self.socket_path, 0o600)
        srv.listen(128)
        srv.setblocking(False)
        self._server_sock = srv
        self._selector.register(srv, selectors.EVENT_READ, ("accept", None))
        self._write_pidfile()

    def _install_signals(self) -> None:
        def _handle_stop(signum: int, frame: Any) -> None:  # noqa: ARG001
            self._stop = True

        for sig in (signal.SIGTERM, signal.SIGINT):
            try:
                signal.signal(sig, _handle_stop)
            except (ValueError, OSError):
                pass
        try:
            signal.signal(signal.SIGPIPE, signal.SIG_IGN)
        except (ValueError, OSError):
            pass

    def serve_forever(self) -> None:
        self._install_signals()
        self._bind_socket()
        try:
            while not self._stop:
                try:
                    events = self._selector.select(timeout=0.1)
                except InterruptedError:
                    continue
                for key, mask in events:
                    kind, obj = key.data
                    if kind == "accept":
                        self._accept_clients()
                    elif kind == "pty":
                        if mask & selectors.EVENT_READ:
                            self._on_pty_readable(obj)
                        if mask & selectors.EVENT_WRITE:
                            self._on_pty_writable(obj)
                    elif kind == "client":
                        if mask & selectors.EVENT_READ:
                            self._on_client_readable(obj)
                        if mask & selectors.EVENT_WRITE:
                            self._on_client_writable(obj)
                self._reap_children()
        finally:
            self.cleanup()

    def cleanup(self) -> None:
        if self._kill_on_shutdown:
            for name in list(self._sessions.keys()):
                try:
                    self._kill_session(name, remove=True)
                except Exception:  # noqa: BLE001
                    pass
        for conn in list(self._clients.values()):
            self._close_client(conn)
        if self._server_sock is not None:
            try:
                self._selector.unregister(self._server_sock)
            except Exception:  # noqa: BLE001
                pass
            try:
                self._server_sock.close()
            except OSError:
                pass
            self._server_sock = None
        try:
            self._selector.close()
        except Exception:  # noqa: BLE001
            pass
        for path in (self.socket_path, self.pid_path):
            try:
                if os.path.exists(path):
                    os.unlink(path)
            except OSError:
                pass

    # ------------------------------------------------------------------ selector helpers

    def _update_client_events(self, conn: _ClientConn) -> None:
        if conn.fd not in self._clients:
            return
        mask = selectors.EVENT_READ
        if conn.out_buf:
            mask |= selectors.EVENT_WRITE
        try:
            self._selector.modify(conn.sock, mask, ("client", conn))
        except (KeyError, ValueError, OSError):
            pass

    def _update_pty_events(self, sess: _PtySession) -> None:
        if sess.master_fd is None or sess.master_fd not in self._fd_to_session:
            return
        mask = selectors.EVENT_READ
        if sess.write_buf:
            mask |= selectors.EVENT_WRITE
        try:
            self._selector.modify(sess.master_fd, mask, ("pty", sess))
        except (KeyError, ValueError, OSError):
            pass

    def _queue_json(self, conn: _ClientConn, obj: dict[str, Any]) -> None:
        if conn.fd not in self._clients:
            return
        line = (json.dumps(obj, ensure_ascii=False) + "\n").encode("utf-8")
        if len(conn.out_buf) + len(line) > DEFAULT_STREAM_OUTBUF_MAX:
            # Drop slow/stuck stream consumer rather than growing daemon memory unboundedly.
            self._close_client(conn)
            return
        conn.out_buf += line
        self._update_client_events(conn)

    def _broadcast(self, sess: _PtySession, obj: dict[str, Any]) -> None:
        if not sess.subscribers:
            return
        line = (json.dumps(obj, ensure_ascii=False) + "\n").encode("utf-8")
        for conn in list(sess.subscribers):
            if conn.fd not in self._clients:
                try:
                    sess.subscribers.remove(conn)
                except ValueError:
                    pass
                continue
            if len(conn.out_buf) + len(line) > DEFAULT_STREAM_OUTBUF_MAX:
                self._close_client(conn)
                continue
            conn.out_buf += line
            self._update_client_events(conn)

    # ------------------------------------------------------------------ client I/O

    def _accept_clients(self) -> None:
        assert self._server_sock is not None
        while True:
            try:
                sock, _ = self._server_sock.accept()
            except BlockingIOError:
                break
            except OSError:
                break
            sock.setblocking(False)
            conn = _ClientConn(sock)
            self._clients[conn.fd] = conn
            self._selector.register(sock, selectors.EVENT_READ, ("client", conn))

    def _close_client(self, conn: _ClientConn) -> None:
        self._clients.pop(conn.fd, None)
        try:
            self._selector.unregister(conn.sock)
        except Exception:  # noqa: BLE001
            pass
        if conn.session_name:
            sess = self._sessions.get(conn.session_name)
            if sess is not None:
                try:
                    sess.subscribers.remove(conn)
                except ValueError:
                    pass
                if conn.client_id and sess.resize_owner == conn.client_id:
                    sess.resize_owner = ""
                    sess.resize_owner_ts = 0.0
        try:
            conn.sock.close()
        except OSError:
            pass

    def _on_client_readable(self, conn: _ClientConn) -> None:
        try:
            chunk = conn.sock.recv(65536)
        except BlockingIOError:
            return
        except OSError:
            self._close_client(conn)
            return
        if not chunk:
            self._close_client(conn)
            return
        conn.in_buf += chunk
        while b"\n" in conn.in_buf:
            idx = conn.in_buf.index(b"\n")
            raw_line = bytes(conn.in_buf[:idx]).strip()
            del conn.in_buf[: idx + 1]
            if not raw_line:
                continue
            try:
                req = json.loads(raw_line.decode("utf-8"))
            except (UnicodeDecodeError, json.JSONDecodeError) as exc:
                self._queue_json(conn, {"ok": False, "error": f"invalid JSON: {exc}"})
                continue
            if not isinstance(req, dict):
                self._queue_json(conn, {"ok": False, "error": "request must be a JSON object"})
                continue
            self._handle_request(conn, req)
            if conn.fd not in self._clients:
                return

    def _on_client_writable(self, conn: _ClientConn) -> None:
        if not conn.out_buf:
            self._update_client_events(conn)
            return
        try:
            sent = conn.sock.send(conn.out_buf)
        except BlockingIOError:
            return
        except OSError:
            self._close_client(conn)
            return
        if sent > 0:
            del conn.out_buf[:sent]
        if not conn.out_buf:
            if conn.close_after_flush:
                self._close_client(conn)
            else:
                self._update_client_events(conn)

    # ------------------------------------------------------------------ PTY I/O

    def _on_pty_readable(self, sess: _PtySession) -> None:
        fd = sess.master_fd
        if fd is None:
            return
        read_total = 0
        max_per_tick = 262144
        while read_total < max_per_tick:
            try:
                chunk = os.read(fd, 65536)
            except BlockingIOError:
                break
            except OSError as exc:
                if exc.errno == errno.EIO:
                    self._handle_pty_eof(sess)
                    return
                self._handle_pty_eof(sess)
                return
            if not chunk:
                self._handle_pty_eof(sess)
                return
            read_total += len(chunk)
            ev = sess.ring.append_output(chunk)
            self._broadcast(sess, ev.to_wire(replay=False))

    def _on_pty_writable(self, sess: _PtySession) -> None:
        fd = sess.master_fd
        if fd is None or not sess.write_buf:
            self._update_pty_events(sess)
            return
        try:
            written = os.write(fd, sess.write_buf)
        except BlockingIOError:
            return
        except OSError:
            self._handle_pty_eof(sess)
            return
        if written > 0:
            del sess.write_buf[:written]
        if not sess.write_buf:
            self._update_pty_events(sess)

    def _close_master_fd(self, sess: _PtySession) -> None:
        fd = sess.master_fd
        if fd is None:
            return
        sess.master_fd = None
        self._fd_to_session.pop(fd, None)
        try:
            self._selector.unregister(fd)
        except Exception:  # noqa: BLE001
            pass
        try:
            os.close(fd)
        except OSError:
            pass

    def _handle_pty_eof(self, sess: _PtySession) -> None:
        self._close_master_fd(sess)
        if sess.status == "exited":
            return
        code = sess.proc.poll()
        if code is None:
            # Slave just closed; give the kernel a brief moment to complete child exit.
            deadline = time.monotonic() + 0.15
            while code is None and time.monotonic() < deadline:
                time.sleep(0.01)
                code = sess.proc.poll()
        if code is None:
            code = -1
        sess.exit_code = int(code)
        sess.status = "exited"
        ev = sess.ring.append_exit(sess.exit_code)
        self._broadcast(sess, ev.to_wire(replay=False))
        self._persist_session(sess)

    def _reap_children(self) -> None:
        for sess in list(self._sessions.values()):
            if sess.status == "exited":
                continue
            code = sess.proc.poll()
            if code is not None:
                # Drain any remaining buffered bytes from master_fd before marking exit.
                if sess.master_fd is not None:
                    while True:
                        try:
                            chunk = os.read(sess.master_fd, 65536)
                        except (BlockingIOError, OSError):
                            break
                        if not chunk:
                            break
                        ev = sess.ring.append_output(chunk)
                        self._broadcast(sess, ev.to_wire(replay=False))
                self._close_master_fd(sess)
                sess.exit_code = int(code)
                sess.status = "exited"
                ev = sess.ring.append_exit(sess.exit_code)
                self._broadcast(sess, ev.to_wire(replay=False))
                self._persist_session(sess)

    # ------------------------------------------------------------------ RPC operations

    def _handle_request(self, conn: _ClientConn, req: dict[str, Any]) -> None:
        op = str(req.get("op") or "")
        try:
            if op == "ping":
                self._queue_json(
                    conn,
                    {
                        "ok": True,
                        "pid": os.getpid(),
                        "started_at": self.started_at,
                        "sessions": len(self._sessions),
                        "runtime_dir": self.runtime_dir,
                    },
                )
            elif op == "list":
                self._queue_json(
                    conn,
                    {
                        "ok": True,
                        "sessions": [s.to_meta_dict() for s in self._sessions.values()],
                    },
                )
            elif op == "info":
                name = str(req.get("name") or "")
                sess = self._find_session(name)
                if sess is None:
                    self._queue_json(conn, {"ok": False, "error": f"session {name!r} not found"})
                else:
                    self._queue_json(conn, {"ok": True, "session": sess.to_meta_dict()})
            elif op == "create":
                sess = self._create_session(req)
                self._queue_json(conn, {"ok": True, "session": sess.to_meta_dict()})
            elif op == "write":
                name = str(req.get("name") or conn.session_name or "")
                data_b64 = str(req.get("data_b64") or "")
                data = base64.b64decode(data_b64.encode("ascii")) if data_b64 else b""
                n = self._write_session(name, data)
                if conn.mode != "stream":
                    self._queue_json(conn, {"ok": True, "written": n})
            elif op == "resize":
                name = str(req.get("name") or conn.session_name or "")
                cols = int(req.get("cols") or 0)
                rows = int(req.get("rows") or 0)
                owner = str(req.get("owner") or conn.client_id or "")
                force = bool(req.get("force", False))
                res = self._resize_session(name, cols, rows, owner=owner, force=force)
                if conn.mode != "stream":
                    self._queue_json(conn, res)
            elif op == "release_resize":
                name = str(req.get("name") or conn.session_name or "")
                owner = str(req.get("owner") or conn.client_id or "")
                res = self._release_resize(name, owner)
                if conn.mode != "stream":
                    self._queue_json(conn, res)
            elif op == "kill":
                name = str(req.get("name") or "")
                remove = bool(req.get("remove", True))
                killed = self._kill_session(name, remove=remove)
                self._queue_json(conn, {"ok": killed, "name": name, "killed": killed})
            elif op == "read":
                name = str(req.get("name") or conn.session_name or "")
                sess = self._find_session(name)
                if sess is None:
                    self._queue_json(conn, {"ok": False, "error": f"session {name!r} not found"})
                else:
                    lines = max(1, min(5000, int(req.get("lines") or 120)))
                    ansi = bool(req.get("ansi", False))
                    max_bytes = max(4096, min(2 * 1024 * 1024, int(req.get("max_bytes") or 262144)))
                    text = sess.ring.tail_text(lines=lines, ansi=ansi, max_bytes=max_bytes)
                    self._queue_json(
                        conn,
                        {
                            "ok": True,
                            "name": sess.name,
                            "text": text,
                            "cols": sess.cols,
                            "rows": sess.rows,
                            "status": sess.status,
                            "seq": sess.ring.seq,
                        },
                    )
            elif op == "promote":
                name = str(req.get("name") or "")
                sess = self._find_session(name)
                if sess is None:
                    self._queue_json(conn, {"ok": False, "error": f"session {name!r} not found"})
                else:
                    sess.ephemeral = False
                    self._persist_session(sess)
                    self._queue_json(conn, {"ok": True, "session": sess.to_meta_dict()})
            elif op == "attach":
                self._attach_client(conn, req)
            elif op == "detach":
                conn.close_after_flush = True
                self._queue_json(conn, {"ok": True})
            elif op == "shutdown":
                self._kill_on_shutdown = bool(req.get("kill_sessions", True))
                self._queue_json(conn, {"ok": True, "shutting_down": True})
                # Flush response before exiting loop.
                self._flush_conn_now(conn)
                self._stop = True
            else:
                self._queue_json(conn, {"ok": False, "error": f"unknown op {op!r}"})
        except Exception as exc:  # noqa: BLE001
            self._queue_json(conn, {"ok": False, "error": f"{type(exc).__name__}: {exc}"})

    def _flush_conn_now(self, conn: _ClientConn) -> None:
        deadline = time.monotonic() + 0.5
        while conn.out_buf and time.monotonic() < deadline:
            try:
                sent = conn.sock.send(conn.out_buf)
                if sent > 0:
                    del conn.out_buf[:sent]
            except BlockingIOError:
                time.sleep(0.01)
            except OSError:
                break

    def _find_session(self, name: str) -> _PtySession | None:
        if name in self._sessions:
            return self._sessions[name]
        try:
            norm = normalize_session_name(name)
            return self._sessions.get(norm)
        except ValueError:
            return None

    def _create_session(self, req: dict[str, Any]) -> _PtySession:
        raw_name = str(req.get("name") or "")
        name = normalize_session_name(raw_name)
        if name in self._sessions:
            raise FileExistsError(f"session {name!r} already exists")

        cwd = str(req.get("cwd") or "~")
        resolved_cwd = os.path.expanduser(cwd)
        if not os.path.isabs(resolved_cwd):
            resolved_cwd = os.path.join(os.path.expanduser("~"), resolved_cwd)
        if not os.path.isdir(resolved_cwd):
            raise FileNotFoundError(f"cwd does not exist: {resolved_cwd}")

        provider: AgentProvider = req.get("provider") or "shell"  # type: ignore[assignment]
        view: SessionView = req.get("view") or "terminal"  # type: ignore[assignment]
        role = str(req.get("role") or "")
        cols = max(1, min(500, int(req.get("cols") or 120)))
        rows = max(1, min(300, int(req.get("rows") or 36)))
        resume_id = str(req.get("resume_id") or "")

        raw_cmd = req.get("command")
        if raw_cmd:
            argv = [str(a) for a in raw_cmd]
        else:
            argv = build_provider_command(provider, resume_id=resume_id)

        child_env = dict(os.environ)
        for _k in ("TMUX", "TMUX_PANE"):
            child_env.pop(_k, None)
        child_env["TERM"] = "xterm-256color"
        child_env["COLORTERM"] = "truecolor"
        child_env.setdefault("LANG", "en_US.UTF-8")
        child_env["KORE_SESSION"] = name
        child_env["KORE_BACKEND"] = "native-pty"
        child_env.update(provider_env_overrides(provider))
        extra_env = req.get("env")
        if isinstance(extra_env, dict):
            for k, v in extra_env.items():
                child_env[str(k)] = str(v)

        master_fd, slave_fd = pty.openpty()
        try:
            _set_winsize(slave_fd, cols, rows)
            os.set_blocking(master_fd, False)
            proc = subprocess.Popen(
                argv,
                stdin=slave_fd,
                stdout=slave_fd,
                stderr=slave_fd,
                cwd=resolved_cwd,
                env=child_env,
                start_new_session=True,
                close_fds=True,
                preexec_fn=_child_preexec,
            )
        except Exception:
            try:
                os.close(master_fd)
            except OSError:
                pass
            try:
                os.close(slave_fd)
            except OSError:
                pass
            raise
        finally:
            try:
                os.close(slave_fd)
            except OSError:
                pass

        try:
            _set_winsize(master_fd, cols, rows)
        except OSError:
            pass

        sess = _PtySession(
            name=name,
            provider=provider,
            cwd=cwd,
            resolved_cwd=resolved_cwd,
            cols=cols,
            rows=rows,
            role=role,
            default_view=view,
            node_ip=self.node_ip,
            command=argv,
            proc=proc,
            master_fd=master_fd,
            ring_max_bytes=self.ring_max_bytes,
            resize_lease_ttl=self.resize_lease_ttl,
            ephemeral=bool(req.get("ephemeral", False)),
        )
        self._sessions[name] = sess
        self._fd_to_session[master_fd] = sess
        self._selector.register(master_fd, selectors.EVENT_READ, ("pty", sess))
        self._persist_session(sess)
        return sess

    def _write_session(self, name: str, data: bytes) -> int:
        sess = self._find_session(name)
        if sess is None:
            raise KeyError(f"session {name!r} not found")
        if sess.master_fd is None or sess.status == "exited":
            raise RuntimeError(f"session {sess.name!r} is not running")
        if not data:
            return 0
        sess.write_buf += data
        self._on_pty_writable(sess)
        if sess.write_buf:
            self._update_pty_events(sess)
        return len(data)

    def _resize_session(
        self, name: str, cols: int, rows: int, *, owner: str = "", force: bool = False
    ) -> dict[str, Any]:
        sess = self._find_session(name)
        if sess is None:
            return {"ok": False, "error": f"session {name!r} not found"}
        if cols < 1 or cols > 500 or rows < 1 or rows > 300:
            return {"ok": False, "error": f"invalid dimensions {cols}x{rows}"}

        now = time.time()
        cur_owner = sess.active_resize_owner(now)
        if cur_owner and not force and owner != cur_owner:
            return {
                "ok": False,
                "rejected": True,
                "reason": "resize_lease_held",
                "owner": cur_owner,
                "cols": sess.cols,
                "rows": sess.rows,
            }

        if owner:
            sess.resize_owner = owner
            sess.resize_owner_ts = now
        elif force:
            sess.resize_owner = ""
            sess.resize_owner_ts = 0.0

        if sess.master_fd is not None:
            try:
                _set_winsize(sess.master_fd, cols, rows)
            except OSError as exc:
                return {"ok": False, "error": f"TIOCSWINSZ failed: {exc}"}
            # Kernel sends SIGWINCH on TIOCSWINSZ change, but explicitly signaling the
            # foreground process group guarantees shells/apps notice even on identical size.
            try:
                fg_pgrp = os.tcgetpgrp(sess.master_fd)
                if fg_pgrp > 0:
                    os.killpg(fg_pgrp, signal.SIGWINCH)
            except OSError:
                try:
                    os.killpg(sess.pgid, signal.SIGWINCH)
                except OSError:
                    pass

        sess.cols = cols
        sess.rows = rows
        ev = sess.ring.append_resize(cols, rows, owner=owner, ts=now)
        self._broadcast(sess, ev.to_wire(replay=False))
        self._persist_session(sess)
        return {
            "ok": True,
            "cols": cols,
            "rows": rows,
            "owner": sess.resize_owner,
            "seq": ev.seq,
        }

    def _release_resize(self, name: str, owner: str) -> dict[str, Any]:
        sess = self._find_session(name)
        if sess is None:
            return {"ok": False, "error": f"session {name!r} not found"}
        if not owner or sess.resize_owner == owner:
            sess.resize_owner = ""
            sess.resize_owner_ts = 0.0
            self._persist_session(sess)
            return {"ok": True}
        return {"ok": False, "reason": "not_owner", "owner": sess.resize_owner}

    def _kill_session(self, name: str, *, remove: bool = True) -> bool:
        sess = self._find_session(name)
        if sess is None:
            return False

        # Send SIGHUP + SIGTERM to the entire child process group, wait briefly, then SIGKILL.
        if sess.proc.poll() is None:
            for sig in (signal.SIGHUP, signal.SIGTERM):
                try:
                    os.killpg(sess.pgid, sig)
                except (ProcessLookupError, PermissionError, OSError):
                    pass
            deadline = time.monotonic() + 0.35
            while sess.proc.poll() is None and time.monotonic() < deadline:
                time.sleep(0.02)
            if sess.proc.poll() is None:
                try:
                    os.killpg(sess.pgid, signal.SIGKILL)
                except (ProcessLookupError, PermissionError, OSError):
                    pass
                try:
                    sess.proc.wait(timeout=1.0)
                except Exception:  # noqa: BLE001
                    pass

        code = sess.proc.poll()
        self._close_master_fd(sess)
        if sess.status != "exited":
            sess.exit_code = -signal.SIGTERM if code is None else int(code)
            sess.status = "exited"
            ev = sess.ring.append_exit(sess.exit_code)
            self._broadcast(sess, ev.to_wire(replay=False))

        for conn in list(sess.subscribers):
            conn.close_after_flush = True
            self._update_client_events(conn)
        sess.subscribers.clear()

        if remove:
            self._sessions.pop(sess.name, None)
            self._remove_session_file(sess.name)
        else:
            self._persist_session(sess)
        return True

    def _attach_client(self, conn: _ClientConn, req: dict[str, Any]) -> None:
        name = str(req.get("name") or "")
        sess = self._find_session(name)
        if sess is None:
            self._queue_json(conn, {"type": "error", "ok": False, "error": f"session {name!r} not found"})
            conn.close_after_flush = True
            return

        since_seq = max(0, int(req.get("since_seq") or 0))
        client_id = str(req.get("client_id") or f"c-{secrets.token_hex(6)}")
        conn.mode = "stream"
        conn.session_name = sess.name
        conn.client_id = client_id
        if conn not in sess.subscribers:
            sess.subscribers.append(conn)

        replay_events, truncated = sess.ring.events_since(since_seq)
        self._queue_json(
            conn,
            {
                "type": "ready",
                "ok": True,
                "name": sess.name,
                "cols": sess.cols,
                "rows": sess.rows,
                "initial_cols": sess.ring.base_geom[0],
                "initial_rows": sess.ring.base_geom[1],
                "status": sess.status,
                "pid": sess.pid,
                "seq": sess.ring.seq,
                "truncated": truncated,
                "client_id": client_id,
            },
        )
        for ev in replay_events:
            self._queue_json(conn, ev)
        self._queue_json(conn, {"type": "replay_done", "seq": sess.ring.seq})


def run_daemon(
    runtime_dir: str | None = None,
    *,
    node_ip: str = "127.0.0.1",
    ring_max_bytes: int = DEFAULT_RING_MAX_BYTES,
    resize_lease_ttl: float = DEFAULT_RESIZE_LEASE_TTL,
) -> int:
    """Run the PTY daemon in the current process until stopped."""
    daemon = PtyDaemon(
        runtime_dir=runtime_dir,
        node_ip=node_ip,
        ring_max_bytes=ring_max_bytes,
        resize_lease_ttl=resize_lease_ttl,
    )
    daemon.serve_forever()
    return 0


# ===================================================================== Stream & Client


class PtyStream:
    """Attached streaming Unix-socket client for one Native PTY session."""

    def __init__(self, sock: socket.socket, ready: dict[str, Any]) -> None:
        self._sock = sock
        self.ready = ready
        self.name = str(ready.get("name") or "")
        self.client_id = str(ready.get("client_id") or "")
        self.cols = int(ready.get("cols") or 120)
        self.rows = int(ready.get("rows") or 36)
        self.last_seq = 0
        self._buf = bytearray()
        self._closed = False
        self._send_lock = threading.Lock()

    def _send_json(self, obj: dict[str, Any]) -> None:
        raw = (json.dumps(obj, ensure_ascii=False) + "\n").encode("utf-8")
        with self._send_lock:
            self._sock.sendall(raw)

    def read_event(self, timeout: float | None = None) -> dict[str, Any] | None:
        """Read the next JSON event line. Returns None on timeout, {'type': 'eof'} on EOF."""
        deadline = None if timeout is None else (time.monotonic() + max(0.0, timeout))
        while True:
            if b"\n" in self._buf:
                idx = self._buf.index(b"\n")
                line = bytes(self._buf[:idx]).strip()
                del self._buf[: idx + 1]
                if not line:
                    continue
                ev = json.loads(line.decode("utf-8"))
                if isinstance(ev, dict) and "seq" in ev:
                    try:
                        self.last_seq = max(self.last_seq, int(ev["seq"]))
                    except (TypeError, ValueError):
                        pass
                return ev
            if self._closed:
                return {"type": "eof"}
            if deadline is not None:
                rem = deadline - time.monotonic()
                if rem <= 0:
                    return None
                self._sock.settimeout(rem)
            else:
                self._sock.settimeout(None)
            try:
                chunk = self._sock.recv(65536)
            except socket.timeout:
                return None
            except OSError:
                return {"type": "eof"}
            if not chunk:
                return {"type": "eof"}
            self._buf += chunk

    def read_replay(self, timeout: float = 5.0) -> list[dict[str, Any]]:
        """Consume all replayed events until `replay_done`."""
        events: list[dict[str, Any]] = []
        deadline = time.monotonic() + timeout
        while True:
            rem = deadline - time.monotonic()
            if rem <= 0:
                break
            ev = self.read_event(timeout=rem)
            if ev is None:
                break
            etype = ev.get("type")
            if etype in ("replay_done", "eof"):
                break
            events.append(ev)
        return events

    def write(self, data: bytes) -> None:
        if not data:
            return
        self._send_json(
            {
                "op": "write",
                "name": self.name,
                "data_b64": base64.b64encode(data).decode("ascii"),
            }
        )

    def resize(self, cols: int, rows: int, *, force: bool = False) -> None:
        self._send_json(
            {
                "op": "resize",
                "name": self.name,
                "cols": int(cols),
                "rows": int(rows),
                "owner": self.client_id,
                "force": bool(force),
            }
        )

    def close(self) -> None:
        if self._closed:
            return
        self._closed = True
        try:
            self._sock.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        try:
            self._sock.close()
        except OSError:
            pass

    def __enter__(self) -> PtyStream:
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.close()


class NativePtyClient:
    """Unix-socket client for the independent per-node PtyDaemon."""

    def __init__(
        self,
        runtime_dir: str | None = None,
        *,
        node_ip: str = "127.0.0.1",
        auto_start: bool = True,
        daemon_timeout: float = 5.0,
        ring_max_bytes: int = DEFAULT_RING_MAX_BYTES,
        resize_lease_ttl: float = DEFAULT_RESIZE_LEASE_TTL,
    ) -> None:
        self.runtime_dir = pty_runtime_dir(runtime_dir)
        self.node_ip = node_ip
        self.auto_start = auto_start
        self.daemon_timeout = float(daemon_timeout)
        self.ring_max_bytes = int(ring_max_bytes)
        self.resize_lease_ttl = float(resize_lease_ttl)

    @property
    def socket_path(self) -> str:
        return os.path.join(self.runtime_dir, "daemon.sock")

    @property
    def pid_path(self) -> str:
        return os.path.join(self.runtime_dir, "daemon.pid")

    @property
    def log_path(self) -> str:
        return os.path.join(self.runtime_dir, "daemon.log")

    @property
    def lock_path(self) -> str:
        return os.path.join(self.runtime_dir, "daemon.lock")

    def _raw_rpc(self, req: dict[str, Any], timeout: float = 5.0) -> dict[str, Any]:
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(timeout)
        try:
            sock.connect(self.socket_path)
            payload = (json.dumps(req, ensure_ascii=False) + "\n").encode("utf-8")
            sock.sendall(payload)
            buf = bytearray()
            while b"\n" not in buf:
                chunk = sock.recv(65536)
                if not chunk:
                    raise RuntimeError("pty daemon closed connection before responding")
                buf += chunk
            line = bytes(buf[: buf.index(b"\n")]).decode("utf-8")
            res = json.loads(line)
            if not isinstance(res, dict):
                raise RuntimeError(f"unexpected daemon response: {res!r}")
            return res
        finally:
            try:
                sock.close()
            except OSError:
                pass

    def _rpc(self, req: dict[str, Any], timeout: float = 5.0) -> dict[str, Any]:
        if self.auto_start:
            self.ensure_daemon()
        return self._raw_rpc(req, timeout=timeout)

    def ping(self, timeout: float = 2.0) -> dict[str, Any]:
        return self._raw_rpc({"op": "ping"}, timeout=timeout)

    def is_running(self) -> bool:
        try:
            res = self.ping(timeout=1.0)
            return bool(res.get("ok"))
        except OSError:
            return False
        except Exception:  # noqa: BLE001
            return False

    def ensure_daemon(self) -> dict[str, Any]:
        """Ensure the detached PtyDaemon is running for this runtime_dir."""
        try:
            res = self.ping(timeout=1.0)
            if res.get("ok"):
                return res
        except Exception:  # noqa: BLE001
            pass

        os.makedirs(self.runtime_dir, mode=0o700, exist_ok=True)
        with open(self.lock_path, "w", encoding="utf-8") as lock_f:
            fcntl.flock(lock_f.fileno(), fcntl.LOCK_EX)
            try:
                # Re-check after acquiring lock in case a sibling spawned it.
                try:
                    res = self.ping(timeout=1.0)
                    if res.get("ok"):
                        return res
                except Exception:  # noqa: BLE001
                    pass

                # Clean up stale socket if no live process owns it.
                if os.path.exists(self.socket_path):
                    try:
                        os.unlink(self.socket_path)
                    except OSError:
                        pass

                cmd = [
                    sys.executable or "python3",
                    "-I",
                    os.path.abspath(__file__),
                    "--daemon",
                    "--runtime-dir",
                    self.runtime_dir,
                    "--node-ip",
                    self.node_ip,
                    "--ring-max-bytes",
                    str(self.ring_max_bytes),
                    "--resize-lease-ttl",
                    str(self.resize_lease_ttl),
                ]
                with open(self.log_path, "ab") as log_f:
                    subprocess.Popen(
                        cmd,
                        stdin=subprocess.DEVNULL,
                        stdout=log_f,
                        stderr=log_f,
                        start_new_session=True,
                        close_fds=True,
                    )

                deadline = time.monotonic() + self.daemon_timeout
                last_err = ""
                while time.monotonic() < deadline:
                    try:
                        res = self.ping(timeout=0.5)
                        if res.get("ok"):
                            return res
                    except Exception as exc:  # noqa: BLE001
                        last_err = f"{type(exc).__name__}: {exc}"
                    time.sleep(0.03)

                log_tail = ""
                try:
                    with open(self.log_path, "r", encoding="utf-8", errors="replace") as lf:
                        log_tail = lf.read()[-1000:]
                except OSError:
                    pass
                raise RuntimeError(
                    f"failed to start PtyDaemon at {self.socket_path} within {self.daemon_timeout}s "
                    f"(last_err={last_err!r}, log={log_tail!r})"
                )
            finally:
                fcntl.flock(lock_f.fileno(), fcntl.LOCK_UN)

    def list_sessions(self) -> list[dict[str, Any]]:
        res = self._rpc({"op": "list"})
        if not res.get("ok"):
            raise RuntimeError(str(res.get("error") or "list failed"))
        return list(res.get("sessions") or [])

    def info(self, name: str) -> dict[str, Any] | None:
        res = self._rpc({"op": "info", "name": name})
        if not res.get("ok"):
            return None
        return res.get("session")

    def create(self, spec: SessionSpec) -> dict[str, Any]:
        req: dict[str, Any] = {
            "op": "create",
            "name": spec.name,
            "cwd": spec.cwd,
            "role": spec.role,
            "provider": spec.provider,
            "view": spec.view,
            "cols": spec.cols,
            "rows": spec.rows,
            "resume_id": spec.resume_id,
            "ephemeral": bool(spec.ephemeral),
        }
        if spec.command is not None:
            req["command"] = list(spec.command)
        if spec.env is not None:
            req["env"] = dict(spec.env)
        res = self._rpc(req, timeout=10.0)
        if not res.get("ok"):
            err = str(res.get("error") or "create failed")
            if "FileExistsError" in err or "already exists" in err:
                raise FileExistsError(err)
            raise RuntimeError(err)
        return dict(res["session"])

    def write(self, name: str, data: bytes) -> int:
        res = self._rpc(
            {
                "op": "write",
                "name": name,
                "data_b64": base64.b64encode(data).decode("ascii"),
            }
        )
        if not res.get("ok"):
            raise RuntimeError(str(res.get("error") or "write failed"))
        return int(res.get("written") or 0)

    def resize(
        self, name: str, cols: int, rows: int, *, owner: str = "", force: bool = False
    ) -> dict[str, Any]:
        return self._rpc(
            {
                "op": "resize",
                "name": name,
                "cols": int(cols),
                "rows": int(rows),
                "owner": owner,
                "force": bool(force),
            }
        )

    def release_resize(self, name: str, owner: str) -> dict[str, Any]:
        return self._rpc({"op": "release_resize", "name": name, "owner": owner})

    def kill(self, name: str, *, remove: bool = True) -> bool:
        res = self._rpc({"op": "kill", "name": name, "remove": bool(remove)}, timeout=10.0)
        return bool(res.get("ok"))

    def read_tail(
        self,
        name: str,
        *,
        lines: int = 120,
        ansi: bool = False,
        max_bytes: int = 262144,
    ) -> dict[str, Any]:
        return self._rpc(
            {
                "op": "read",
                "name": name,
                "lines": int(lines),
                "ansi": bool(ansi),
                "max_bytes": int(max_bytes),
            },
            timeout=5.0,
        )

    def promote(self, name: str) -> dict[str, Any]:
        return self._rpc({"op": "promote", "name": name}, timeout=5.0)

    def open_stream(
        self, name: str, *, since_seq: int = 0, client_id: str = "", timeout: float = 5.0
    ) -> PtyStream:
        if self.auto_start:
            self.ensure_daemon()
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(timeout)
        try:
            sock.connect(self.socket_path)
            req = {
                "op": "attach",
                "name": name,
                "since_seq": max(0, int(since_seq)),
                "client_id": client_id or f"c-{secrets.token_hex(6)}",
            }
            sock.sendall((json.dumps(req, ensure_ascii=False) + "\n").encode("utf-8"))
            buf = bytearray()
            while b"\n" not in buf:
                chunk = sock.recv(65536)
                if not chunk:
                    raise RuntimeError("pty daemon closed stream before ready")
                buf += chunk
            idx = buf.index(b"\n")
            first_line = bytes(buf[:idx]).decode("utf-8")
            rest = bytes(buf[idx + 1 :])
            ready = json.loads(first_line)
            if not isinstance(ready, dict) or not ready.get("ok"):
                err = ready.get("error") if isinstance(ready, dict) else "attach failed"
                raise RuntimeError(str(err or "attach failed"))
            stream = PtyStream(sock, ready)
            if rest:
                stream._buf += rest
            return stream
        except Exception:
            try:
                sock.close()
            except OSError:
                pass
            raise

    def shutdown(self, *, kill_sessions: bool = True) -> bool:
        if not self.is_running():
            return False
        try:
            res = self._raw_rpc(
                {"op": "shutdown", "kill_sessions": bool(kill_sessions)}, timeout=5.0
            )
            return bool(res.get("ok"))
        except OSError:
            return True


# ===================================================================== NativePtyBackend


class NativePtyBackend:
    """SessionBackend implementation backed by the persistent per-node PtyDaemon."""

    def __init__(
        self,
        runtime_dir: str | None = None,
        *,
        node_ip: str = "127.0.0.1",
        client: NativePtyClient | None = None,
        ring_max_bytes: int = DEFAULT_RING_MAX_BYTES,
        resize_lease_ttl: float = DEFAULT_RESIZE_LEASE_TTL,
    ) -> None:
        self.client = client or NativePtyClient(
            runtime_dir=runtime_dir,
            node_ip=node_ip,
            ring_max_bytes=ring_max_bytes,
            resize_lease_ttl=resize_lease_ttl,
        )

    def list_sessions(self) -> list[SessionMeta]:
        return [SessionMeta.from_dict(rec) for rec in self.client.list_sessions()]

    def create(self, spec: SessionSpec) -> SessionMeta:
        rec = self.client.create(spec)
        return SessionMeta.from_dict(rec)

    def write(self, session_id: str, data: bytes) -> None:
        self.client.write(session_id, data)

    def resize(
        self,
        session_id: str,
        cols: int,
        rows: int,
        *,
        owner: str = "",
        force: bool = False,
    ) -> dict[str, Any]:
        return self.client.resize(session_id, cols, rows, owner=owner, force=force)

    def kill(self, session_id: str) -> bool:
        return self.client.kill(session_id)

    def read_tail(
        self,
        session_id: str,
        *,
        lines: int = 120,
        ansi: bool = False,
        max_bytes: int = 262144,
    ) -> dict[str, Any]:
        return self.client.read_tail(session_id, lines=lines, ansi=ansi, max_bytes=max_bytes)

    def promote(self, session_id: str) -> dict[str, Any]:
        return self.client.promote(session_id)

    def get_meta(self, session_id: str) -> SessionMeta | None:
        rec = self.client.info(session_id)
        return SessionMeta.from_dict(rec) if rec else None

    def attach(
        self, session_id: str, *, since_seq: int = 0, client_id: str = ""
    ) -> PtyStream:
        return self.client.open_stream(session_id, since_seq=since_seq, client_id=client_id)

    def tap(
        self,
        session_id: str,
        hist_lines: int = 400,
        max_bytes: int = 262144,
        *,
        since_seq: int = 0,
        client_id: str = "",
    ) -> NativePtyTap:
        return NativePtyTap(
            session_id,
            hist_lines=hist_lines,
            max_bytes=max_bytes,
            client=self.client,
            since_seq=since_seq,
            client_id=client_id,
        )


# ===================================================================== NativePtyTap


class NativePtyTap:
    """Drop-in equivalent of kore-agent's `PaneTap` for Native PTY sessions.

    Implements the exact `start()` / `pull(max_wait)` / `close()` contract AND
    provides `iter_protocol_lines()` / `stream_to()` speaking the verbatim
    `r/o/g/h/e` protocol (`r <cols>x<rows>`, `o <b64>`, `g <cols>x<rows>`,
    `h <ts>`, `e <err>`).
    """

    def __init__(
        self,
        session: str,
        hist_lines: int = 400,
        max_bytes: int = 262144,
        *,
        client: NativePtyClient | None = None,
        runtime_dir: str | None = None,
        since_seq: int = 0,
        client_id: str = "",
    ) -> None:
        self.session = session
        self.hist_lines = int(hist_lines)
        self.max_bytes = max(1024, int(max_bytes))
        self._client = client or NativePtyClient(runtime_dir=runtime_dir)
        self.since_seq = max(0, int(since_seq))
        self.client_id = client_id or f"tap-{secrets.token_hex(6)}"

        self._stream: PtyStream | None = None
        self._thread: threading.Thread | None = None
        self._queue: deque[tuple[str, Any]] = deque()
        self._queued_bytes = 0
        self.lock = threading.Lock()
        self.ev = threading.Event()
        self.pane = session
        self.geom = ""
        self.dead = ""
        self.dropped = 0
        self.last_seq = self.since_seq

    def _pump(self) -> None:
        assert self._stream is not None
        stream = self._stream
        while True:
            try:
                ev = stream.read_event(timeout=0.5)
            except Exception as exc:  # noqa: BLE001
                with self.lock:
                    if not self.dead:
                        self.dead = f"pty stream error: {type(exc).__name__}: {exc}"
                self.ev.set()
                return
            if ev is None:
                if self.dead:
                    return
                continue
            etype = ev.get("type")
            if "seq" in ev:
                try:
                    self.last_seq = max(self.last_seq, int(ev["seq"]))
                except (TypeError, ValueError):
                    pass
            if etype == "output":
                data_b64 = ev.get("data_b64") or ""
                if not data_b64:
                    continue
                chunk = base64.b64decode(data_b64.encode("ascii"))
                if not chunk:
                    continue
                with self.lock:
                    if self._queued_bytes + len(chunk) > self.max_bytes:
                        # Drop oldest data chunks on clean chunk boundaries.
                        while self._queue and self._queued_bytes + len(chunk) > self.max_bytes:
                            kind, val = self._queue.popleft()
                            if kind == "data":
                                self._queued_bytes -= len(val)
                                self.dropped += len(val)
                            else:
                                # Preserve geometry updates even when dropping output backlog.
                                self._queue.appendleft((kind, val))
                                break
                        if len(chunk) > self.max_bytes:
                            trimmed = _trim_front_escape_safe(chunk, self.max_bytes)
                            self.dropped += len(chunk) - len(trimmed)
                            chunk = trimmed
                    self._queue.append(("data", chunk))
                    self._queued_bytes += len(chunk)
                self.ev.set()
            elif etype == "resize":
                cols = int(ev.get("cols") or 0)
                rows = int(ev.get("rows") or 0)
                if cols > 0 and rows > 0:
                    g = f"{cols}x{rows}"
                    with self.lock:
                        self.geom = g
                        self._queue.append(("geom", g))
                    self.ev.set()
            elif etype == "exit":
                code = ev.get("code")
                with self.lock:
                    self.dead = self.dead or f"process exited (code={code})"
                self.ev.set()
                return
            elif etype == "eof":
                with self.lock:
                    self.dead = self.dead or "pty stream closed"
                self.ev.set()
                return

    def start(self) -> dict[str, Any]:
        try:
            stream = self._client.open_stream(
                self.session, since_seq=self.since_seq, client_id=self.client_id
            )
        except Exception as exc:  # noqa: BLE001
            return {"ok": False, "error": str(exc)}

        self._stream = stream
        ready = stream.ready
        cols = int(ready.get("cols") or 120)
        rows = int(ready.get("rows") or 36)
        pid = int(ready.get("pid") or 0)
        self.pane = str(ready.get("name") or self.session)
        self.geom = f"{cols}x{rows}"

        replay = stream.read_replay(timeout=5.0)
        paint_buf = bytearray()
        for ev in replay:
            if "seq" in ev:
                try:
                    self.last_seq = max(self.last_seq, int(ev["seq"]))
                except (TypeError, ValueError):
                    pass
            etype = ev.get("type")
            if etype == "output":
                b64 = ev.get("data_b64") or ""
                if b64:
                    paint_buf += base64.b64decode(b64.encode("ascii"))
            elif etype == "resize":
                c = int(ev.get("cols") or 0)
                r = int(ev.get("rows") or 0)
                if c > 0 and r > 0:
                    cols, rows = c, r
                    self.geom = f"{cols}x{rows}"
            elif etype == "exit":
                self.dead = f"process exited (code={ev.get('code')})"

        paint = bytes(paint_buf)
        if len(paint) > self.max_bytes:
            paint = _trim_front_escape_safe(paint, self.max_bytes)

        self.last_seq = max(self.last_seq, int(ready.get("seq") or 0))
        if not self.dead:
            self._thread = threading.Thread(
                target=self._pump, daemon=True, name=f"kore-pty-tap-{self.pane}"
            )
            self._thread.start()

        return {
            "ok": True,
            "pane": self.pane,
            "cols": cols,
            "rows": rows,
            "paint": paint,
            "pid": pid,
            "dead": self.dead,
            "seq": self.last_seq,
        }

    def pull(self, max_wait: float = 2.0) -> dict[str, Any]:
        with self.lock:
            has_items = bool(self._queue) or bool(self.dead)
        if not has_items:
            self.ev.wait(max_wait)
        self.ev.clear()

        geom = ""
        out_parts: list[bytes] = []
        with self.lock:
            while self._queue:
                kind, val = self._queue[0]
                if kind == "geom":
                    if out_parts:
                        # Deliver bytes produced BEFORE the resize in this pull;
                        # the next pull emits the new geometry followed by post-resize bytes.
                        break
                    self._queue.popleft()
                    geom = val
                else:
                    self._queue.popleft()
                    self._queued_bytes -= len(val)
                    out_parts.append(val)
            dropped, self.dropped = self.dropped, 0
            dead = self.dead
            if self._queue:
                self.ev.set()

        return {
            "bytes": b"".join(out_parts),
            "geom": geom,
            "dead": dead,
            "dropped": dropped,
            "at": time.time(),
            "seq": self.last_seq,
        }

    def close(self) -> bool:
        with self.lock:
            self.dead = self.dead or "closed"
        self.ev.set()
        if self._stream is not None:
            try:
                self._stream.close()
            except Exception:  # noqa: BLE001
                pass
        if self._thread is not None and self._thread.is_alive():
            self._thread.join(timeout=1.0)
        return True

    def iter_protocol_lines(self, *, pull_wait: float = 2.0) -> Iterator[str]:
        """Yield verbatim `r/o/g/h/e` protocol lines (without trailing newline)."""
        try:
            res = self.start()
            if not res.get("ok"):
                yield f"e {res.get('error') or 'attach failed'}"
                return
            yield f"r {res['cols']}x{res['rows']}"
            paint = res.get("paint") or b""
            if paint:
                yield f"o {base64.b64encode(paint).decode('ascii')}"
            if res.get("dead"):
                yield f"e {res['dead']}"
                return
            while True:
                got = self.pull(pull_wait)
                if got.get("geom"):
                    yield f"g {got['geom']}"
                data = got.get("bytes") or b""
                if data:
                    yield f"o {base64.b64encode(data).decode('ascii')}"
                elif not got.get("dead"):
                    yield f"h {time.time():.3f}"
                if got.get("dead"):
                    yield f"e {got['dead']}"
                    return
        finally:
            self.close()

    def stream_to(
        self, emit: Callable[[str, str], bool], *, pull_wait: float = 2.0
    ) -> int:
        """Emit `r/o/g/h/e` events via a callback matching `_tap_say(kind, payload)`."""
        for line in self.iter_protocol_lines(pull_wait=pull_wait):
            kind, _, payload = line.partition(" ")
            if not emit(kind, payload):
                return 0
            if kind == "e":
                return 0
        return 0


# ===================================================================== CLI entrypoint


def _main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="native_pty", description="Kore independent persistent per-node PTY daemon"
    )
    parser.add_argument("--daemon", action="store_true", help="Run the PTY daemon")
    parser.add_argument("--runtime-dir", default="", help="Override host-local PTY runtime dir")
    parser.add_argument("--node-ip", default="127.0.0.1", help="Node IP metadata tag")
    parser.add_argument(
        "--ring-max-bytes", type=int, default=DEFAULT_RING_MAX_BYTES, help="Per-session event ring size"
    )
    parser.add_argument(
        "--resize-lease-ttl",
        type=float,
        default=DEFAULT_RESIZE_LEASE_TTL,
        help="Exclusive resize lease TTL in seconds",
    )
    args = parser.parse_args(argv)
    if args.daemon:
        return run_daemon(
            runtime_dir=args.runtime_dir or None,
            node_ip=args.node_ip,
            ring_max_bytes=args.ring_max_bytes,
            resize_lease_ttl=args.resize_lease_ttl,
        )
    parser.print_help()
    return 2


if __name__ == "__main__":
    sys.exit(_main())
