"""Client, transport abstraction, auto-builder, and pure-Python fallback for kore-pty-shim.

Provides a unified ``PtyTransport`` contract implemented by:
  - ``ShimTransport``: talks to a detached per-session ``kore-pty-shim`` process
    (compiled C99 binary when ``gcc`` is available, or pure-Python stdlib fallback)
    over a 0600 Unix domain socket (``<runtime_dir>/pty/s/<hash12>.sock``).
    Survives ``PtyDaemon`` reloads, OOMs, and ``kill -9`` with zero byte loss.
  - ``DirectPtyTransport``: wraps a direct kernel PTY ``master_fd`` + ``Popen``
    for legacy/explicit ``KORE_PTY_SHIM=0`` operation.

100% Python stdlib only.
"""
from __future__ import annotations

import abc
import errno
import fcntl
import hashlib
import json
import os
import pty
import select
import selectors
import shutil
import signal
import socket
import struct
import subprocess
import sys
import termios
import time
from typing import Any

# Binary frame types (must match kore_pty_shim.c)
C2S_ATTACH = 0x01
C2S_INPUT = 0x02
C2S_RESIZE = 0x03
C2S_SIGNAL = 0x04
C2S_GET_META = 0x05
C2S_DETACH = 0x06
C2S_KILL_AND_EXIT = 0x07
C2S_ACK_EXIT = 0x08

S2C_ATTACH_ACK = 0x81
S2C_DATA = 0x82
S2C_REPLAY_DONE = 0x83
S2C_EXITED = 0x84
S2C_META = 0x85
S2C_ERROR = 0x86

FRAME_HDR_STRUCT = struct.Struct("<BBHI")
META_BIN_STRUCT = struct.Struct("<QQIIIHHBBiBB")
MAX_FRAME_PAYLOAD = 4 * 1024 * 1024
MAX_UNIX_SOCK_PATH = 104
MODE_CANONICAL_ECHO = 0x20

_SHIM_SOURCE_PATH = os.path.join(
    os.path.dirname(os.path.abspath(__file__)), "shim", "kore_pty_shim.c"
)
_CACHED_SHIM_BIN: str | None = None
_CACHED_SHIM_CHECKED: bool = False


def shim_socket_path(shims_dir: str, session_name: str) -> str:
    """Return a short deterministic Unix socket path <= 104 bytes."""
    digest = hashlib.sha256(session_name.encode("utf-8")).hexdigest()[:12]
    path = os.path.join(os.path.abspath(shims_dir), f"{digest}.sock")
    if len(path.encode("utf-8")) > MAX_UNIX_SOCK_PATH:
        # Fallback to /tmp/ks-<uid> if runtime_dir is deeply nested
        alt_dir = f"/tmp/ks-{os.getuid()}"
        os.makedirs(alt_dir, mode=0o700, exist_ok=True)
        path = os.path.join(alt_dir, f"{digest}.sock")
    return path


def _shim_cache_dir() -> str:
    hot_root = os.environ.get("DSHOK_HOT_ROOT", "").strip()
    if hot_root and os.path.isdir(hot_root):
        d = os.path.join(hot_root, "kore", "bin")
    else:
        d = f"/tmp/kore-shim-cache-{os.getuid()}"
    os.makedirs(d, mode=0o700, exist_ok=True)
    return d


def ensure_shim_binary(*, force_rebuild: bool = False) -> str | None:
    """Compile or return cached C99 ``kore-pty-shim`` binary on local SSD.

    Returns the executable path on success, or ``None`` if ``gcc`` / source is
    unavailable (caller transparently falls back to pure-Python shim).
    """
    global _CACHED_SHIM_BIN, _CACHED_SHIM_CHECKED
    if _CACHED_SHIM_CHECKED and not force_rebuild:
        if _CACHED_SHIM_BIN and os.path.isfile(_CACHED_SHIM_BIN) and os.access(_CACHED_SHIM_BIN, os.X_OK):
            return _CACHED_SHIM_BIN
        if _CACHED_SHIM_BIN is None:
            return None

    env_bin = os.environ.get("KORE_PTY_SHIM_BIN", "").strip()
    if env_bin and os.path.isfile(env_bin) and os.access(env_bin, os.X_OK):
        _CACHED_SHIM_BIN = env_bin
        _CACHED_SHIM_CHECKED = True
        return env_bin

    if not os.path.isfile(_SHIM_SOURCE_PATH):
        _CACHED_SHIM_BIN = None
        _CACHED_SHIM_CHECKED = True
        return None

    try:
        with open(_SHIM_SOURCE_PATH, "rb") as fh:
            src_hash = hashlib.sha256(fh.read()).hexdigest()[:12]
    except OSError:
        _CACHED_SHIM_BIN = None
        _CACHED_SHIM_CHECKED = True
        return None

    cache_dir = _shim_cache_dir()
    out_path = os.path.join(cache_dir, f"kore-pty-shim-{src_hash}")
    if not force_rebuild and os.path.isfile(out_path) and os.access(out_path, os.X_OK):
        _CACHED_SHIM_BIN = out_path
        _CACHED_SHIM_CHECKED = True
        return out_path

    cc = shutil.which("gcc") or shutil.which("cc") or shutil.which("clang")
    if not cc:
        _CACHED_SHIM_BIN = None
        _CACHED_SHIM_CHECKED = True
        return None

    lock_path = os.path.join(cache_dir, f".build-{src_hash}.lock")
    try:
        with open(lock_path, "a+", encoding="utf-8") as lf:
            fcntl.flock(lf.fileno(), fcntl.LOCK_EX)
            try:
                if not force_rebuild and os.path.isfile(out_path) and os.access(out_path, os.X_OK):
                    _CACHED_SHIM_BIN = out_path
                    _CACHED_SHIM_CHECKED = True
                    return out_path
                tmp_out = f"{out_path}.tmp.{os.getpid()}"
                cmd = [
                    cc,
                    "-std=c99",
                    "-O2",
                    "-Wall",
                    "-Wextra",
                    _SHIM_SOURCE_PATH,
                    "-o",
                    tmp_out,
                    "-lutil",
                ]
                res = subprocess.run(cmd, capture_output=True, text=True, timeout=30)
                if res.returncode != 0:
                    try:
                        os.unlink(tmp_out)
                    except OSError:
                        pass
                    _CACHED_SHIM_BIN = None
                    _CACHED_SHIM_CHECKED = True
                    return None
                os.chmod(tmp_out, 0o755)
                os.replace(tmp_out, out_path)
                _CACHED_SHIM_BIN = out_path
                _CACHED_SHIM_CHECKED = True
                return out_path
            finally:
                fcntl.flock(lf.fileno(), fcntl.LOCK_UN)
    except Exception:  # noqa: BLE001
        _CACHED_SHIM_BIN = None
        _CACHED_SHIM_CHECKED = True
        return None


def pack_frame(ftype: int, payload: bytes = b"", flags: int = 0) -> bytes:
    return FRAME_HDR_STRUCT.pack(ftype & 0xFF, flags & 0xFF, 0, len(payload)) + payload


def unpack_meta_bin(data: bytes) -> dict[str, Any]:
    if len(data) < META_BIN_STRUCT.size:
        raise ValueError(f"truncated shim meta ({len(data)} < {META_BIN_STRUCT.size})")
    (
        base_seq,
        head_seq,
        child_pid,
        pgid,
        fg_pgid,
        cols,
        rows,
        mode_bits,
        alive,
        exit_code,
        gap,
        _rsv,
    ) = META_BIN_STRUCT.unpack_from(data, 0)
    out: dict[str, Any] = {
        "base_byte_seq": int(base_seq),
        "head_byte_seq": int(head_seq),
        "child_pid": int(child_pid),
        "pgid": int(pgid),
        "fg_pgid": int(fg_pgid),
        "cols": int(cols),
        "rows": int(rows),
        "mode_bits": int(mode_bits),
        "alive": bool(alive),
        "exit_code": None if alive else int(exit_code),
        "gap": bool(gap),
    }
    if len(data) > META_BIN_STRUCT.size:
        tail = data[META_BIN_STRUCT.size :].decode("utf-8", errors="replace").strip()
        if tail:
            try:
                extra = json.loads(tail)
                if isinstance(extra, dict):
                    out["shim_pid"] = int(extra.get("shim_pid") or 0)
                    out["child_start_ticks"] = int(extra.get("child_start_ticks") or 0)
                    meta = extra.get("meta")
                    if isinstance(meta, dict):
                        out["meta"] = meta
            except (ValueError, TypeError):
                pass
    return out


def _recv_exact(sock: socket.socket, n: int) -> bytes:
    buf = bytearray()
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            raise EOFError("shim socket closed unexpectedly")
        buf += chunk
    return bytes(buf)


def _recv_one_frame_blocking(sock: socket.socket) -> tuple[int, int, bytes]:
    hdr = _recv_exact(sock, FRAME_HDR_STRUCT.size)
    ftype, flags, _rsv, plen = FRAME_HDR_STRUCT.unpack(hdr)
    if plen > MAX_FRAME_PAYLOAD:
        raise ValueError(f"shim frame too large: {plen}")
    payload = _recv_exact(sock, plen) if plen > 0 else b""
    return ftype, flags, payload


def probe_shim_meta(sock_path: str, timeout: float = 1.0) -> dict[str, Any] | None:
    """Non-disruptively query live metadata from a running ``kore-pty-shim``."""
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.settimeout(timeout)
    try:
        sock.connect(sock_path)
        sock.sendall(pack_frame(C2S_GET_META))
        ftype, _flags, payload = _recv_one_frame_blocking(sock)
        if ftype != S2C_META:
            return None
        info = unpack_meta_bin(payload)
        info["sock_path"] = sock_path
        return info
    except Exception:  # noqa: BLE001
        return None
    finally:
        try:
            sock.close()
        except OSError:
            pass


def discover_live_shims(shims_dir: str, *, cleanup_stale: bool = True) -> list[dict[str, Any]]:
    """Scan *shims_dir* for live ``kore-pty-shim`` sockets and prune dead ones."""
    results: list[dict[str, Any]] = []
    if not os.path.isdir(shims_dir):
        return results
    try:
        entries = sorted(os.listdir(shims_dir))
    except OSError:
        return results
    for fn in entries:
        if not fn.endswith(".sock"):
            continue
        sp = os.path.join(shims_dir, fn)
        info = probe_shim_meta(sp, timeout=0.6)
        if info is not None:
            results.append(info)
        elif cleanup_stale:
            try:
                os.unlink(sp)
            except OSError:
                pass
    return results


def kill_shim_socket(sock_path: str, *, grace_ms: int = 350, timeout: float = 1.0) -> bool:
    """Send ``KILL_AND_EXIT`` to a shim socket without attaching."""
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.settimeout(timeout)
    try:
        sock.connect(sock_path)
        sock.sendall(pack_frame(C2S_KILL_AND_EXIT, struct.pack("<I", max(0, int(grace_ms)))))
        return True
    except OSError:
        return False
    finally:
        try:
            sock.close()
        except OSError:
            pass


def _read_pid_start_ticks(pid: int) -> int:
    if pid <= 1:
        return 0
    try:
        with open(f"/proc/{pid}/stat", "r", encoding="utf-8", errors="replace") as fh:
            raw = fh.read()
        rp = raw.rfind(")")
        if rp < 0:
            return 0
        fields = raw[rp + 1 :].split()
        if len(fields) >= 20:
            return int(fields[19])
    except (OSError, ValueError):
        pass
    return 0


class PtyTransport(abc.ABC):
    """Unified I/O & lifecycle transport for a live ``_PtySession``."""

    is_shim: bool = False

    @property
    @abc.abstractmethod
    def io_fd(self) -> int | None: ...

    @property
    @abc.abstractmethod
    def pid(self) -> int: ...

    @property
    @abc.abstractmethod
    def pgid(self) -> int: ...

    @property
    @abc.abstractmethod
    def pid_start_ticks(self) -> int: ...

    @property
    def shim_pid(self) -> int:
        return 0

    @property
    def shim_sock(self) -> str:
        return ""

    @property
    def byte_seq(self) -> int:
        return 0

    @property
    def base_byte_seq(self) -> int:
        return 0

    @abc.abstractmethod
    def read_chunks(self, max_bytes: int = 262144) -> tuple[list[tuple[int, bytes]], bool, int | None]:
        """Non-blocking read returning ``(list_of_(end_byte_seq, bytes), eof_or_exited, exit_code)``."""

    @abc.abstractmethod
    def write_bytes(self, data: bytes) -> int:
        """Non-blocking write to PTY input. Returns bytes consumed (may be 0 on EAGAIN)."""

    @abc.abstractmethod
    def set_winsize(self, cols: int, rows: int, pixel_w: int = 0, pixel_h: int = 0) -> None: ...

    @abc.abstractmethod
    def probe_mode_bits(self) -> int: ...

    @abc.abstractmethod
    def probe_fg_pgid(self) -> int: ...

    @abc.abstractmethod
    def poll_exit(self) -> int | None: ...

    @abc.abstractmethod
    def signal_group(self, sig: int) -> None: ...

    @abc.abstractmethod
    def detach(self) -> None:
        """Close daemon-side handle WITHOUT killing the child (shim-safe)."""

    @abc.abstractmethod
    def kill_and_close(self, grace_ms: int = 350) -> None: ...

    def ack_exit(self) -> None:
        pass

    def close_fd(self) -> None:
        self.detach()


class DirectPtyTransport(PtyTransport):
    """Legacy direct kernel PTY ``master_fd`` + ``subprocess.Popen`` transport."""

    is_shim: bool = False

    def __init__(self, master_fd: int, proc: subprocess.Popen[Any]) -> None:
        self._fd: int | None = master_fd
        self.proc = proc
        self._pid = int(proc.pid)
        self._pgid = int(proc.pid)
        self._ticks = _read_pid_start_ticks(self._pid)
        self._byte_seq = 0

    @property
    def io_fd(self) -> int | None:
        return self._fd

    @property
    def pid(self) -> int:
        return self._pid

    @property
    def pgid(self) -> int:
        return self._pgid

    @property
    def pid_start_ticks(self) -> int:
        return self._ticks

    @property
    def byte_seq(self) -> int:
        return self._byte_seq

    def read_chunks(self, max_bytes: int = 262144) -> tuple[list[tuple[int, bytes]], bool, int | None]:
        fd = self._fd
        if fd is None:
            return [], True, self.poll_exit()
        chunks: list[tuple[int, bytes]] = []
        total = 0
        eof = False
        while total < max_bytes:
            try:
                data = os.read(fd, 65536)
            except BlockingIOError:
                break
            except OSError:
                eof = True
                break
            if not data:
                eof = True
                break
            self._byte_seq += len(data)
            total += len(data)
            chunks.append((self._byte_seq, data))
        return chunks, eof, (self.poll_exit() if eof else None)

    def write_bytes(self, data: bytes) -> int:
        fd = self._fd
        if fd is None or not data:
            return 0
        try:
            return os.write(fd, data)
        except BlockingIOError:
            return 0

    def set_winsize(self, cols: int, rows: int, pixel_w: int = 0, pixel_h: int = 0) -> None:
        fd = self._fd
        if fd is None:
            return
        try:
            ws = struct.pack("HHHH", max(1, int(rows)), max(2, int(cols)), max(0, int(pixel_w)), max(0, int(pixel_h)))
            fcntl.ioctl(fd, termios.TIOCSWINSZ, ws)
        except OSError:
            pass
        try:
            fg = os.tcgetpgrp(fd)
            if fg > 1:
                os.killpg(fg, signal.SIGWINCH)
        except OSError:
            pass
        try:
            os.killpg(self._pgid, signal.SIGWINCH)
        except OSError:
            pass

    def probe_mode_bits(self) -> int:
        fd = self._fd
        if fd is None:
            return 0
        try:
            attrs = termios.tcgetattr(fd)
            lflag = int(attrs[3])
            if (lflag & termios.ICANON) and (lflag & termios.ECHO):
                return MODE_CANONICAL_ECHO
        except (OSError, termios.error):
            pass
        return 0

    def probe_fg_pgid(self) -> int:
        fd = self._fd
        if fd is not None:
            try:
                fg = os.tcgetpgrp(fd)
                if fg > 0:
                    return int(fg)
            except OSError:
                pass
        return self._pgid

    def poll_exit(self) -> int | None:
        code = self.proc.poll()
        return None if code is None else int(code)

    def signal_group(self, sig: int) -> None:
        fg = self.probe_fg_pgid()
        if fg > 1 and fg != self._pgid:
            try:
                os.killpg(fg, sig)
            except OSError:
                pass
        try:
            os.killpg(self._pgid, sig)
        except OSError:
            pass

    def detach(self) -> None:
        fd = self._fd
        self._fd = None
        if fd is not None:
            try:
                os.close(fd)
            except OSError:
                pass

    def kill_and_close(self, grace_ms: int = 350) -> None:
        self.signal_group(signal.SIGHUP)
        self.signal_group(signal.SIGTERM)
        self.detach()


class ShimTransport(PtyTransport):
    """Detached per-session ``kore-pty-shim`` Unix socket transport."""

    is_shim: bool = True

    def __init__(
        self,
        sock: socket.socket,
        *,
        sock_path: str,
        shim_pid: int,
        child_pid: int,
        pgid: int,
        child_start_ticks: int,
        base_byte_seq: int = 0,
        head_byte_seq: int = 0,
        mode_bits: int = MODE_CANONICAL_ECHO,
        fg_pgid: int = 0,
        alive: bool = True,
        exit_code: int | None = None,
        initial_in_buf: bytes = b"",
    ) -> None:
        self._sock: socket.socket | None = sock
        self._sock.setblocking(False)
        self._sock_path = sock_path
        self._shim_pid = int(shim_pid)
        self._pid = int(child_pid)
        self._pgid = int(pgid or child_pid)
        self._ticks = int(child_start_ticks or _read_pid_start_ticks(self._pid))
        self._base_byte_seq = int(base_byte_seq)
        self._byte_seq = int(head_byte_seq)
        self._cached_mode_bits = int(mode_bits)
        self._cached_fg_pgid = int(fg_pgid or self._pgid)
        self._alive = bool(alive)
        self._exit_code: int | None = exit_code
        self._in_buf = bytearray(initial_in_buf)
        self._out_buf = bytearray()
        self._last_meta_probe = 0.0

    @property
    def io_fd(self) -> int | None:
        if self._sock is None:
            return None
        try:
            fd = self._sock.fileno()
            return fd if fd >= 0 else None
        except OSError:
            return None

    @property
    def pid(self) -> int:
        return self._pid

    @property
    def pgid(self) -> int:
        return self._pgid

    @property
    def pid_start_ticks(self) -> int:
        return self._ticks

    @property
    def shim_pid(self) -> int:
        return self._shim_pid

    @property
    def shim_sock(self) -> str:
        return self._sock_path

    @property
    def byte_seq(self) -> int:
        return self._byte_seq

    @property
    def base_byte_seq(self) -> int:
        return self._base_byte_seq

    def has_pending_write(self) -> bool:
        return len(self._out_buf) > 0

    def _queue_frame(self, ftype: int, payload: bytes = b"") -> bool:
        if self._sock is None:
            return False
        frame = pack_frame(ftype, payload)
        self._out_buf += frame
        self.flush_writes()
        return True

    def flush_writes(self) -> bool:
        """Flush queued framed writes to the shim socket non-blockingly."""
        if self._sock is None or not self._out_buf:
            return True
        while self._out_buf:
            try:
                sent = self._sock.send(self._out_buf)
            except BlockingIOError:
                return False
            except OSError:
                return False
            if sent <= 0:
                return False
            del self._out_buf[:sent]
        return True

    def read_chunks(self, max_bytes: int = 262144) -> tuple[list[tuple[int, bytes]], bool, int | None]:
        chunks: list[tuple[int, bytes]] = []
        eof = False
        if self._sock is not None:
            total = 0
            while total < max_bytes:
                try:
                    raw = self._sock.recv(65536)
                except BlockingIOError:
                    break
                except OSError:
                    eof = True
                    break
                if not raw:
                    eof = True
                    break
                self._in_buf += raw
                total += len(raw)

        # Parse all complete frames in self._in_buf
        while len(self._in_buf) >= FRAME_HDR_STRUCT.size:
            ftype, _flags, _rsv, plen = FRAME_HDR_STRUCT.unpack_from(self._in_buf, 0)
            if plen > MAX_FRAME_PAYLOAD:
                eof = True
                break
            total_len = FRAME_HDR_STRUCT.size + plen
            if len(self._in_buf) < total_len:
                break
            payload = bytes(self._in_buf[FRAME_HDR_STRUCT.size : total_len])
            del self._in_buf[:total_len]
            if ftype == S2C_DATA and len(payload) > 8:
                end_seq = struct.unpack_from("<Q", payload, 0)[0]
                data = payload[8:]
                self._byte_seq = max(self._byte_seq, int(end_seq))
                chunks.append((self._byte_seq, data))
            elif ftype == S2C_REPLAY_DONE and len(payload) >= 8:
                head_seq = struct.unpack_from("<Q", payload, 0)[0]
                self._byte_seq = max(self._byte_seq, int(head_seq))
            elif ftype == S2C_EXITED and len(payload) >= 12:
                ec, head_seq = struct.unpack_from("<iQ", payload, 0)
                self._byte_seq = max(self._byte_seq, int(head_seq))
                self._alive = False
                self._exit_code = int(ec)
                eof = True
            elif ftype == S2C_META and len(payload) >= META_BIN_STRUCT.size:
                info = unpack_meta_bin(payload)
                self._cached_mode_bits = int(info.get("mode_bits") or 0)
                self._cached_fg_pgid = int(info.get("fg_pgid") or self._pgid)
                self._base_byte_seq = int(info.get("base_byte_seq") or self._base_byte_seq)
                self._byte_seq = max(self._byte_seq, int(info.get("head_byte_seq") or 0))
                if not info.get("alive", True):
                    self._alive = False
                    self._exit_code = info.get("exit_code")
                    eof = True

        return chunks, eof, self._exit_code

    def write_bytes(self, data: bytes) -> int:
        if self._sock is None or not data:
            return 0
        if len(self._out_buf) > MAX_FRAME_PAYLOAD:
            self.flush_writes()
            if len(self._out_buf) > MAX_FRAME_PAYLOAD:
                return 0
        chunk = bytes(data[:65536])
        self._queue_frame(C2S_INPUT, chunk)
        return len(chunk)

    def set_winsize(self, cols: int, rows: int, pixel_w: int = 0, pixel_h: int = 0) -> None:
        pl = struct.pack(
            "<HHHH",
            max(2, int(cols)),
            max(1, int(rows)),
            max(0, int(pixel_w)),
            max(0, int(pixel_h)),
        )
        self._queue_frame(C2S_RESIZE, pl)

    def _refresh_meta_if_stale(self, max_age_s: float = 0.25) -> None:
        now = time.monotonic()
        if (now - self._last_meta_probe) < max_age_s:
            return
        self._last_meta_probe = now
        info = probe_shim_meta(self._sock_path, timeout=0.15)
        if info is not None:
            self._cached_mode_bits = int(info.get("mode_bits") or 0)
            self._cached_fg_pgid = int(info.get("fg_pgid") or self._pgid)
            self._base_byte_seq = int(info.get("base_byte_seq") or self._base_byte_seq)
            self._byte_seq = max(self._byte_seq, int(info.get("head_byte_seq") or 0))
            if not info.get("alive", True):
                self._alive = False
                self._exit_code = info.get("exit_code")

    def probe_mode_bits(self) -> int:
        self._refresh_meta_if_stale()
        return self._cached_mode_bits

    def probe_fg_pgid(self) -> int:
        self._refresh_meta_if_stale()
        return self._cached_fg_pgid

    def poll_exit(self) -> int | None:
        if not self._alive:
            return 0 if self._exit_code is None else int(self._exit_code)
        return None

    def signal_group(self, sig: int) -> None:
        self._queue_frame(C2S_SIGNAL, struct.pack("<iB", int(sig), 1))

    def detach(self) -> None:
        sock = self._sock
        self._sock = None
        if sock is not None:
            try:
                sock.setblocking(True)
                sock.settimeout(0.1)
                if self._out_buf:
                    sock.sendall(self._out_buf)
                    self._out_buf.clear()
                sock.sendall(pack_frame(C2S_DETACH))
            except OSError:
                pass
            try:
                sock.close()
            except OSError:
                pass

    def ack_exit(self) -> None:
        if self._sock is not None:
            try:
                self._sock.setblocking(True)
                self._sock.settimeout(0.2)
                self._sock.sendall(pack_frame(C2S_ACK_EXIT))
            except OSError:
                pass
        else:
            # Best-effort short probe ack
            s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            s.settimeout(0.2)
            try:
                s.connect(self._sock_path)
                s.sendall(pack_frame(C2S_ACK_EXIT))
            except OSError:
                pass
            finally:
                try:
                    s.close()
                except OSError:
                    pass

    def kill_and_close(self, grace_ms: int = 350) -> None:
        sent = False
        if self._sock is not None:
            try:
                self._sock.setblocking(True)
                self._sock.settimeout(0.2)
                self._sock.sendall(pack_frame(C2S_KILL_AND_EXIT, struct.pack("<I", max(0, int(grace_ms)))))
                sent = True
            except OSError:
                pass
            try:
                self._sock.close()
            except OSError:
                pass
            self._sock = None
        if not sent:
            kill_shim_socket(self._sock_path, grace_ms=grace_ms, timeout=0.3)


def attach_shim(
    sock_path: str,
    *,
    since_byte_seq: int = 0,
    timeout: float = 3.0,
) -> tuple[ShimTransport, list[tuple[int, bytes]], dict[str, Any]]:
    """Connect to an existing ``kore-pty-shim``, perform ``ATTACH``, and collect replay.

    Returns ``(transport, replay_chunks, ack_info)`` where ``replay_chunks`` is
    a list of ``(end_byte_seq, bytes)`` up to ``REPLAY_DONE``.
    """
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.settimeout(timeout)
    try:
        sock.connect(sock_path)
        sock.sendall(pack_frame(C2S_ATTACH, struct.pack("<Q", max(0, int(since_byte_seq)))))
        ftype, _flags, ack_pl = _recv_one_frame_blocking(sock)
        if ftype != S2C_ATTACH_ACK:
            raise RuntimeError(f"unexpected shim attach frame: 0x{ftype:02x}")
        ack = unpack_meta_bin(ack_pl)
        replay: list[tuple[int, bytes]] = []
        alive = bool(ack.get("alive", True))
        exit_code = ack.get("exit_code")
        head_seq = int(ack.get("head_byte_seq") or 0)

        while True:
            ft, _fl, pl = _recv_one_frame_blocking(sock)
            if ft == S2C_DATA and len(pl) > 8:
                end_seq = struct.unpack_from("<Q", pl, 0)[0]
                head_seq = max(head_seq, int(end_seq))
                replay.append((int(end_seq), pl[8:]))
            elif ft == S2C_REPLAY_DONE:
                if len(pl) >= 8:
                    head_seq = max(head_seq, int(struct.unpack_from("<Q", pl, 0)[0]))
                break
            elif ft == S2C_EXITED and len(pl) >= 12:
                ec, hq = struct.unpack_from("<iQ", pl, 0)
                alive = False
                exit_code = int(ec)
                head_seq = max(head_seq, int(hq))
                break
            elif ft == S2C_ERROR:
                raise RuntimeError(f"shim attach error: {pl.decode('utf-8', errors='replace')}")

        # Fetch JSON meta tail (shim_pid, child_start_ticks, meta) via non-disruptive probe
        probe = probe_shim_meta(sock_path, timeout=0.5) or {}
        shim_pid = int(probe.get("shim_pid") or 0)
        child_ticks = int(probe.get("child_start_ticks") or 0)
        if "meta" in probe:
            ack["meta"] = probe["meta"]
        ack["shim_pid"] = shim_pid
        ack["child_start_ticks"] = child_ticks
        ack["alive"] = alive
        ack["exit_code"] = exit_code
        ack["head_byte_seq"] = head_seq

        transport = ShimTransport(
            sock,
            sock_path=sock_path,
            shim_pid=shim_pid,
            child_pid=int(ack.get("child_pid") or 0),
            pgid=int(ack.get("pgid") or ack.get("child_pid") or 0),
            child_start_ticks=child_ticks,
            base_byte_seq=int(ack.get("base_byte_seq") or 0),
            head_byte_seq=head_seq,
            mode_bits=int(ack.get("mode_bits") or 0),
            fg_pgid=int(ack.get("fg_pgid") or 0),
            alive=alive,
            exit_code=exit_code,
        )
        return transport, replay, ack
    except Exception:
        try:
            sock.close()
        except OSError:
            pass
        raise


def spawn_shim(
    *,
    shims_dir: str,
    session_name: str,
    argv: list[str],
    cwd: str,
    env: dict[str, str],
    cols: int = 120,
    rows: int = 36,
    pixel_w: int = 0,
    pixel_h: int = 0,
    ring_bytes: int = 4 * 1024 * 1024,
    meta: dict[str, Any] | None = None,
    use_systemd_scope: bool = False,
    systemd_unit: str = "",
) -> tuple[ShimTransport, list[tuple[int, bytes]], dict[str, Any]]:
    """Spawn a detached ``kore-pty-shim`` (C99 preferred, Python fallback) and attach."""
    os.makedirs(shims_dir, mode=0o700, exist_ok=True)
    sock_path = shim_socket_path(shims_dir, session_name)
    meta_json = json.dumps(meta or {"name": session_name}, ensure_ascii=False, separators=(",", ":"))

    shim_bin = ensure_shim_binary()
    if shim_bin and os.environ.get("KORE_PTY_SHIM_FORCE_PYTHON") != "1":
        base_cmd = [shim_bin]
    else:
        base_cmd = [sys.executable or "python3", "-I", os.path.abspath(__file__), "--shim-fallback"]

    shim_cmd = [
        *base_cmd,
        "--sock",
        sock_path,
        "--cols",
        str(max(2, int(cols))),
        "--rows",
        str(max(1, int(rows))),
        "--px-w",
        str(max(0, int(pixel_w))),
        "--px-h",
        str(max(0, int(pixel_h))),
        "--cwd",
        cwd,
        "--ring-bytes",
        str(max(65536, int(ring_bytes))),
        "--meta-json",
        meta_json,
        "--",
        *argv,
    ]
    if use_systemd_scope and shutil.which("systemd-run"):
        unit = systemd_unit or f"kore-shim-{hashlib.sha256(session_name.encode()).hexdigest()[:10]}"
        shim_cmd = ["systemd-run", "--user", "--scope", "--quiet", f"--unit={unit}", "--", *shim_cmd]

    # Spawn without preexec_fn (posix_spawn-safe inside multi-threaded PtyDaemon!)
    proc = subprocess.Popen(
        shim_cmd,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=env,
        start_new_session=True,
        close_fds=True,
    )
    assert proc.stdout is not None
    ready_line = b""
    deadline = time.monotonic() + 5.0
    fd_out = proc.stdout.fileno()
    try:
        while time.monotonic() < deadline:
            rem = max(0.05, deadline - time.monotonic())
            r, _, _ = select.select([fd_out], [], [], min(0.25, rem))
            if r:
                chunk = os.read(fd_out, 4096)
                if not chunk:
                    break
                ready_line += chunk
                if b"\n" in ready_line:
                    break
            elif proc.poll() is not None:
                break
    finally:
        try:
            proc.stdout.close()
        except OSError:
            pass

    if b"\n" not in ready_line:
        err_txt = ""
        try:
            if proc.stderr is not None:
                err_txt = proc.stderr.read(2048).decode("utf-8", errors="replace")
        except OSError:
            pass
        try:
            proc.kill()
        except OSError:
            pass
        raise RuntimeError(f"kore-pty-shim failed to start: {err_txt or ready_line!r}")

    try:
        if proc.stderr is not None:
            proc.stderr.close()
    except OSError:
        pass
    try:
        proc.wait(timeout=1.0)
    except Exception:  # noqa: BLE001
        pass

    first_line = ready_line.split(b"\n", 1)[0].decode("utf-8", errors="replace")
    ready_info = json.loads(first_line)
    if not isinstance(ready_info, dict) or not ready_info.get("ok"):
        raise RuntimeError(f"kore-pty-shim handshake rejected: {ready_info!r}")

    transport, replay, ack = attach_shim(sock_path, since_byte_seq=0, timeout=3.0)
    ack["shim_pid"] = int(ready_info.get("shim_pid") or ack.get("shim_pid") or proc.pid)
    ack["child_pid"] = int(ready_info.get("child_pid") or ack.get("child_pid") or 0)
    ack["child_start_ticks"] = int(ready_info.get("child_start_ticks") or ack.get("child_start_ticks") or 0)
    ack["sock_path"] = sock_path
    return transport, replay, ack


# ===================================================================== Pure-Python fallback shim


def _run_python_fallback_shim(argv: list[str]) -> int:
    """Wire-identical pure-Python stdlib shim when no C compiler is present."""
    sock_path = ""
    cols = 120
    rows = 36
    px_w = 0
    px_h = 0
    cwd = ""
    ring_cap = 4 * 1024 * 1024
    meta_json = "{}"
    cmd: list[str] = []

    i = 0
    while i < len(argv):
        a = argv[i]
        if a == "--":
            cmd = argv[i + 1 :]
            break
        if a == "--sock" and i + 1 < len(argv):
            sock_path = argv[i + 1]
            i += 2
        elif a == "--cols" and i + 1 < len(argv):
            cols = max(2, int(argv[i + 1]))
            i += 2
        elif a == "--rows" and i + 1 < len(argv):
            rows = max(1, int(argv[i + 1]))
            i += 2
        elif a == "--px-w" and i + 1 < len(argv):
            px_w = max(0, int(argv[i + 1]))
            i += 2
        elif a == "--px-h" and i + 1 < len(argv):
            px_h = max(0, int(argv[i + 1]))
            i += 2
        elif a == "--cwd" and i + 1 < len(argv):
            cwd = argv[i + 1]
            i += 2
        elif a == "--ring-bytes" and i + 1 < len(argv):
            ring_cap = max(65536, int(argv[i + 1]))
            i += 2
        elif a == "--meta-json" and i + 1 < len(argv):
            meta_json = argv[i + 1]
            i += 2
        else:
            i += 1

    if not sock_path or not cmd:
        sys.stderr.write("shim-fallback: missing --sock or -- <cmd>\n")
        return 2

    # Double-fork so fallback shim also reparents cleanly with zero zombies/ResourceWarnings
    r_fd, w_fd = os.pipe()
    os.set_inheritable(r_fd, False)
    os.set_inheritable(w_fd, False)
    dpid = os.fork()
    if dpid > 0:
        os.close(w_fd)
        buf = b""
        while b"\n" not in buf and len(buf) < 4096:
            ch = os.read(r_fd, 4096)
            if not ch:
                break
            buf += ch
        os.close(r_fd)
        if not buf:
            return 1
        os.write(1, buf)
        return 0
    os.close(r_fd)
    os.setsid()

    signal.signal(signal.SIGPIPE, signal.SIG_IGN)
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    if os.path.exists(sock_path):
        try:
            os.unlink(sock_path)
        except OSError:
            pass
    srv.bind(sock_path)
    os.chmod(sock_path, 0o600)
    srv.listen(16)
    srv.setblocking(False)
    os.set_inheritable(srv.fileno(), False)

    master_fd, slave_fd = pty.openpty()
    os.set_inheritable(master_fd, False)
    try:
        fcntl.ioctl(slave_fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, px_w, px_h))
    except OSError:
        pass

    pid = os.fork()
    if pid == 0:
        os.close(master_fd)
        signal.signal(signal.SIGPIPE, signal.SIG_DFL)
        os.setsid()
        try:
            fcntl.ioctl(slave_fd, termios.TIOCSCTTY, 0)
        except OSError:
            pass
        os.dup2(slave_fd, 0)
        os.dup2(slave_fd, 1)
        os.dup2(slave_fd, 2)
        if slave_fd > 2:
            os.close(slave_fd)
        if cwd:
            try:
                os.chdir(cwd)
            except OSError:
                pass
        try:
            os.execvp(cmd[0], cmd)
        except OSError:
            os._exit(127)

    os.close(slave_fd)
    os.set_blocking(master_fd, False)
    child_ticks = _read_pid_start_ticks(pid)

    ready = json.dumps(
        {
            "ok": True,
            "shim_pid": os.getpid(),
            "child_pid": pid,
            "child_start_ticks": child_ticks,
            "sock": sock_path,
        }
    )
    os.write(w_fd, (ready + "\n").encode("utf-8"))
    os.close(w_fd)
    devnull = os.open("/dev/null", os.O_RDWR)
    os.dup2(devnull, 0)
    os.dup2(devnull, 1)
    os.dup2(devnull, 2)
    if devnull > 2:
        os.close(devnull)

    sel = selectors.DefaultSelector()
    sel.register(srv, selectors.EVENT_READ, ("accept", None))
    sel.register(master_fd, selectors.EVENT_READ, ("pty", None))

    ring = bytearray()
    base_seq = 0
    head_seq = 0
    child_alive = True
    exit_code = 0
    exited_at = 0.0
    killing = False
    kill_deadline = 0.0
    should_exit = False
    pty_out = bytearray()
    clients: dict[int, dict[str, Any]] = {}
    attached_fd: int | None = None

    def _mode_bits() -> int:
        if master_fd < 0:
            return 0
        try:
            lf = int(termios.tcgetattr(master_fd)[3])
            return MODE_CANONICAL_ECHO if ((lf & termios.ICANON) and (lf & termios.ECHO)) else 0
        except (OSError, termios.error):
            return 0

    def _fg_pgid() -> int:
        if master_fd >= 0:
            try:
                fg = os.tcgetpgrp(master_fd)
                if fg > 0:
                    return fg
            except OSError:
                pass
        return pid

    def _meta_bin(gap: int = 0) -> bytes:
        return META_BIN_STRUCT.pack(
            base_seq,
            head_seq,
            pid,
            pid,
            _fg_pgid(),
            cols,
            rows,
            _mode_bits(),
            1 if child_alive else 0,
            exit_code,
            gap,
            0,
        )

    def _close_c(fd: int) -> None:
        nonlocal attached_fd
        rec = clients.pop(fd, None)
        if not rec:
            return
        if attached_fd == fd:
            attached_fd = None
        try:
            sel.unregister(rec["sock"])
        except Exception:  # noqa: BLE001
            pass
        try:
            rec["sock"].close()
        except OSError:
            pass

    def _queue_c(fd: int, data: bytes) -> None:
        rec = clients.get(fd)
        if not rec:
            return
        rec["out"] += data
        if len(rec["out"]) > 8 * 1024 * 1024:
            _close_c(fd)
            return
        try:
            sel.modify(rec["sock"], selectors.EVENT_READ | selectors.EVENT_WRITE, ("client", fd))
        except Exception:  # noqa: BLE001
            pass

    def _append_ring(chunk: bytes) -> None:
        nonlocal ring, base_seq, head_seq
        ring += chunk
        head_seq += len(chunk)
        if len(ring) > ring_cap:
            drop = len(ring) - ring_cap
            del ring[:drop]
            base_seq += drop

    try:
        while not should_exit:
            events = sel.select(timeout=0.05)
            for key, mask in events:
                kind, arg = key.data
                if kind == "accept":
                    while True:
                        try:
                            cs, _ = srv.accept()
                        except BlockingIOError:
                            break
                        cs.setblocking(False)
                        cfd = cs.fileno()
                        clients[cfd] = {"sock": cs, "in": bytearray(), "out": bytearray()}
                        sel.register(cs, selectors.EVENT_READ, ("client", cfd))
                elif kind == "pty":
                    if mask & selectors.EVENT_READ and master_fd >= 0:
                        while True:
                            try:
                                chunk = os.read(master_fd, 65536)
                            except BlockingIOError:
                                break
                            except OSError:
                                chunk = b""
                            if not chunk:
                                try:
                                    sel.unregister(master_fd)
                                except Exception:  # noqa: BLE001
                                    pass
                                os.close(master_fd)
                                master_fd = -1
                                break
                            _append_ring(chunk)
                            if attached_fd is not None and attached_fd in clients:
                                _queue_c(attached_fd, pack_frame(S2C_DATA, struct.pack("<Q", head_seq) + chunk))
                    if mask & selectors.EVENT_WRITE and master_fd >= 0 and pty_out:
                        try:
                            w = os.write(master_fd, pty_out)
                            if w > 0:
                                del pty_out[:w]
                        except (BlockingIOError, OSError):
                            pass
                        if master_fd >= 0:
                            m = selectors.EVENT_READ | (selectors.EVENT_WRITE if pty_out else 0)
                            try:
                                sel.modify(master_fd, m, ("pty", None))
                            except Exception:  # noqa: BLE001
                                pass
                elif kind == "client":
                    cfd = arg
                    rec = clients.get(cfd)
                    if not rec:
                        continue
                    if mask & selectors.EVENT_READ:
                        try:
                            data = rec["sock"].recv(65536)
                        except BlockingIOError:
                            data = None
                        except OSError:
                            data = b""
                        if data == b"":
                            _close_c(cfd)
                            continue
                        if data:
                            rec["in"] += data
                        while cfd in clients and len(rec["in"]) >= FRAME_HDR_STRUCT.size:
                            ft, _fl, _r, plen = FRAME_HDR_STRUCT.unpack_from(rec["in"], 0)
                            if plen > MAX_FRAME_PAYLOAD:
                                _close_c(cfd)
                                break
                            if len(rec["in"]) < FRAME_HDR_STRUCT.size + plen:
                                break
                            pl = bytes(rec["in"][FRAME_HDR_STRUCT.size : FRAME_HDR_STRUCT.size + plen])
                            del rec["in"][: FRAME_HDR_STRUCT.size + plen]
                            if ft == C2S_ATTACH:
                                since = struct.unpack_from("<Q", pl, 0)[0] if len(pl) >= 8 else 0
                                if attached_fd is not None and attached_fd != cfd:
                                    _close_c(attached_fd)
                                attached_fd = cfd
                                gap = 1 if (since < base_seq or since > head_seq) else 0
                                replay_from = base_seq if gap else since
                                _queue_c(cfd, pack_frame(S2C_ATTACH_ACK, _meta_bin(gap)))
                                off = replay_from - base_seq
                                cur_seq = replay_from
                                while off < len(ring):
                                    part = bytes(ring[off : off + 65536])
                                    off += len(part)
                                    cur_seq += len(part)
                                    _queue_c(cfd, pack_frame(S2C_DATA, struct.pack("<Q", cur_seq) + part))
                                _queue_c(cfd, pack_frame(S2C_REPLAY_DONE, struct.pack("<Q", head_seq)))
                                if not child_alive:
                                    _queue_c(cfd, pack_frame(S2C_EXITED, struct.pack("<iQ", exit_code, head_seq)))
                            elif ft == C2S_INPUT and master_fd >= 0 and pl:
                                pty_out += pl
                                try:
                                    sel.modify(master_fd, selectors.EVENT_READ | selectors.EVENT_WRITE, ("pty", None))
                                except Exception:  # noqa: BLE001
                                    pass
                            elif ft == C2S_RESIZE and len(pl) >= 8:
                                cols, rows, px_w, px_h = struct.unpack_from("<HHHH", pl, 0)
                                if master_fd >= 0:
                                    try:
                                        fcntl.ioctl(master_fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, px_w, px_h))
                                        fg = _fg_pgid()
                                        if fg > 1:
                                            os.killpg(fg, signal.SIGWINCH)
                                        if pid > 1 and fg != pid:
                                            os.killpg(pid, signal.SIGWINCH)
                                    except OSError:
                                        pass
                            elif ft == C2S_SIGNAL and len(pl) >= 5:
                                sig_num, to_pg = struct.unpack_from("<iB", pl, 0)
                                try:
                                    if to_pg:
                                        os.killpg(pid, sig_num)
                                    else:
                                        os.kill(pid, sig_num)
                                except OSError:
                                    pass
                            elif ft == C2S_GET_META:
                                tail = json.dumps(
                                    {
                                        "shim_pid": os.getpid(),
                                        "child_pid": pid,
                                        "child_start_ticks": child_ticks,
                                        "meta": json.loads(meta_json) if meta_json else {},
                                    }
                                ).encode("utf-8")
                                _queue_c(cfd, pack_frame(S2C_META, _meta_bin(0) + tail))
                            elif ft == C2S_DETACH:
                                _close_c(cfd)
                                break
                            elif ft == C2S_KILL_AND_EXIT:
                                grace = struct.unpack_from("<I", pl, 0)[0] if len(pl) >= 4 else 350
                                if not child_alive:
                                    should_exit = True
                                else:
                                    killing = True
                                    kill_deadline = time.monotonic() + (grace / 1000.0)
                                    for s_num in (signal.SIGHUP, signal.SIGTERM):
                                        try:
                                            os.killpg(pid, s_num)
                                        except OSError:
                                            pass
                            elif ft == C2S_ACK_EXIT and not child_alive:
                                should_exit = True
                    if mask & selectors.EVENT_WRITE and cfd in clients:
                        rec = clients[cfd]
                        if rec["out"]:
                            try:
                                s = rec["sock"].send(rec["out"])
                                if s > 0:
                                    del rec["out"][:s]
                            except BlockingIOError:
                                pass
                            except OSError:
                                _close_c(cfd)
                                continue
                        if cfd in clients and not rec["out"]:
                            try:
                                sel.modify(rec["sock"], selectors.EVENT_READ, ("client", cfd))
                            except Exception:  # noqa: BLE001
                                pass

            if child_alive:
                try:
                    wp, wstat = os.waitpid(pid, os.WNOHANG)
                except ChildProcessError:
                    wp, wstat = pid, 0
                if wp == pid:
                    if master_fd >= 0:
                        while True:
                            try:
                                ch = os.read(master_fd, 65536)
                            except OSError:
                                break
                            if not ch:
                                break
                            _append_ring(ch)
                            if attached_fd is not None and attached_fd in clients:
                                _queue_c(attached_fd, pack_frame(S2C_DATA, struct.pack("<Q", head_seq) + ch))
                        try:
                            sel.unregister(master_fd)
                        except Exception:  # noqa: BLE001
                            pass
                        try:
                            os.close(master_fd)
                        except OSError:
                            pass
                        master_fd = -1
                    child_alive = False
                    exit_code = os.WEXITSTATUS(wstat) if os.WIFEXITED(wstat) else (
                        -os.WTERMSIG(wstat) if os.WIFSIGNALED(wstat) else 0
                    )
                    exited_at = time.monotonic()
                    if attached_fd is not None and attached_fd in clients:
                        _queue_c(attached_fd, pack_frame(S2C_EXITED, struct.pack("<iQ", exit_code, head_seq)))
                    if killing:
                        should_exit = True
                elif killing and time.monotonic() >= kill_deadline:
                    try:
                        os.killpg(pid, signal.SIGKILL)
                    except OSError:
                        pass
                    kill_deadline = time.monotonic() + 0.25
            else:
                if killing or (time.monotonic() - exited_at >= 120.0):
                    should_exit = True
    finally:
        for fd in list(clients.keys()):
            _close_c(fd)
        if master_fd >= 0:
            try:
                os.close(master_fd)
            except OSError:
                pass
        try:
            srv.close()
        except OSError:
            pass
        try:
            sel.close()
        except Exception:  # noqa: BLE001
            pass
        try:
            os.unlink(sock_path)
        except OSError:
            pass
    return 0


if __name__ == "__main__":
    if len(sys.argv) >= 2 and sys.argv[1] == "--shim-fallback":
        raise SystemExit(_run_python_fallback_shim(sys.argv[2:]))
