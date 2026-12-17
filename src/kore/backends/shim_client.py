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
import stat
import struct
import subprocess
import sys
import tempfile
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
_CACHED_SHIM_FROM_ENV: bool = False
_FALLBACK_SOCK_DIR: str | None = None
_FALLBACK_CACHE_DIR: str | None = None


def _is_safe_private_dir(path: str) -> bool:
    """Return True iff *path* is an existing non-symlink 0700 dir owned by euid."""
    try:
        st = os.lstat(path)
    except OSError:
        return False
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISDIR(st.st_mode):
        return False
    if st.st_uid != os.geteuid():
        return False
    if (st.st_mode & 0o077) != 0:
        return False
    return True


def _is_safe_executable(path: str) -> bool:
    """Return True iff *path* is a non-symlink regular file owned by euid, not g/o-writable, and +x."""
    try:
        st = os.lstat(path)
    except OSError:
        return False
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        return False
    if st.st_uid != os.geteuid():
        return False
    if (st.st_mode & 0o022) != 0:
        return False
    return os.access(path, os.X_OK)


def _ensure_safe_dir(preferred: str, *, fallback_prefix: str) -> str:
    """Return *preferred* if it passes private-dir lstat checks, else a fresh 0700 mkdtemp."""
    if not os.path.lexists(preferred):
        try:
            os.makedirs(preferred, mode=0o700, exist_ok=True)
        except OSError:
            pass
    if _is_safe_private_dir(preferred):
        return preferred
    d = tempfile.mkdtemp(prefix=fallback_prefix)
    os.chmod(d, 0o700)
    return d


def shim_socket_path(shims_dir: str, session_name: str) -> str:
    """Return a short deterministic Unix socket path <= 104 bytes."""
    global _FALLBACK_SOCK_DIR
    digest = hashlib.sha256(session_name.encode("utf-8")).hexdigest()[:12]
    path = os.path.join(os.path.abspath(shims_dir), f"{digest}.sock")
    if len(path.encode("utf-8")) > MAX_UNIX_SOCK_PATH:
        # Fallback to /tmp/ks-<euid> if runtime_dir is deeply nested; validate via lstat
        euid = os.geteuid()
        alt_dir = f"/tmp/ks-{euid}"
        if not os.path.lexists(alt_dir):
            try:
                os.makedirs(alt_dir, mode=0o700, exist_ok=True)
            except OSError:
                pass
        if _is_safe_private_dir(alt_dir):
            chosen_dir = alt_dir
        else:
            if not (_FALLBACK_SOCK_DIR and _is_safe_private_dir(_FALLBACK_SOCK_DIR)):
                _FALLBACK_SOCK_DIR = tempfile.mkdtemp(prefix=f"ks-{euid}-")
                os.chmod(_FALLBACK_SOCK_DIR, 0o700)
            chosen_dir = _FALLBACK_SOCK_DIR
        path = os.path.join(chosen_dir, f"{digest}.sock")
    return path


def _shim_cache_dir() -> str:
    global _FALLBACK_CACHE_DIR
    euid = os.geteuid()
    hot_root = os.environ.get("DSHOK_HOT_ROOT", "").strip()
    if hot_root and os.path.isdir(hot_root):
        preferred = os.path.join(hot_root, "kore", "bin")
    else:
        preferred = f"/tmp/kore-shim-cache-{euid}"
    if not os.path.lexists(preferred):
        try:
            os.makedirs(preferred, mode=0o700, exist_ok=True)
        except OSError:
            pass
    if _is_safe_private_dir(preferred):
        return preferred
    if not (_FALLBACK_CACHE_DIR and _is_safe_private_dir(_FALLBACK_CACHE_DIR)):
        _FALLBACK_CACHE_DIR = tempfile.mkdtemp(prefix=f"kore-shim-cache-{euid}-")
        os.chmod(_FALLBACK_CACHE_DIR, 0o700)
    return _FALLBACK_CACHE_DIR


def ensure_shim_binary(*, force_rebuild: bool = False) -> str | None:
    """Compile or return cached C99 ``kore-pty-shim`` binary on local SSD.

    Returns the executable path on success, or ``None`` if ``gcc`` / source is
    unavailable (caller transparently falls back to pure-Python shim).
    """
    global _CACHED_SHIM_BIN, _CACHED_SHIM_CHECKED, _CACHED_SHIM_FROM_ENV
    if _CACHED_SHIM_CHECKED and not force_rebuild:
        if _CACHED_SHIM_BIN:
            if _CACHED_SHIM_FROM_ENV:
                if os.path.isfile(_CACHED_SHIM_BIN) and os.access(_CACHED_SHIM_BIN, os.X_OK):
                    return _CACHED_SHIM_BIN
            elif _is_safe_executable(_CACHED_SHIM_BIN):
                return _CACHED_SHIM_BIN
        if _CACHED_SHIM_BIN is None:
            return None

    env_bin = os.environ.get("KORE_PTY_SHIM_BIN", "").strip()
    if env_bin and os.path.isfile(env_bin) and os.access(env_bin, os.X_OK):
        _CACHED_SHIM_BIN = env_bin
        _CACHED_SHIM_CHECKED = True
        _CACHED_SHIM_FROM_ENV = True
        return env_bin

    if not os.path.isfile(_SHIM_SOURCE_PATH):
        _CACHED_SHIM_BIN = None
        _CACHED_SHIM_CHECKED = True
        _CACHED_SHIM_FROM_ENV = False
        return None

    try:
        with open(_SHIM_SOURCE_PATH, "rb") as fh:
            src_hash = hashlib.sha256(fh.read()).hexdigest()[:12]
    except OSError:
        _CACHED_SHIM_BIN = None
        _CACHED_SHIM_CHECKED = True
        _CACHED_SHIM_FROM_ENV = False
        return None

    cache_dir = _shim_cache_dir()
    if not _is_safe_private_dir(cache_dir):
        cache_dir = tempfile.mkdtemp(prefix=f"kore-shim-cache-{os.geteuid()}-")
        os.chmod(cache_dir, 0o700)
    out_path = os.path.join(cache_dir, f"kore-pty-shim-{src_hash}")
    if not force_rebuild and _is_safe_executable(out_path):
        _CACHED_SHIM_BIN = out_path
        _CACHED_SHIM_CHECKED = True
        _CACHED_SHIM_FROM_ENV = False
        return out_path
    if os.path.lexists(out_path) and not _is_safe_executable(out_path):
        # Never trust or overwrite an untrusted pre-planted file/symlink in place
        cache_dir = tempfile.mkdtemp(prefix=f"kore-shim-cache-{os.geteuid()}-")
        os.chmod(cache_dir, 0o700)
        out_path = os.path.join(cache_dir, f"kore-pty-shim-{src_hash}")

    cc = shutil.which("gcc") or shutil.which("cc") or shutil.which("clang")
    if not cc:
        _CACHED_SHIM_BIN = None
        _CACHED_SHIM_CHECKED = True
        _CACHED_SHIM_FROM_ENV = False
        return None

    lock_path = os.path.join(cache_dir, f".build-{src_hash}.lock")
    try:
        lfd = os.open(lock_path, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
        with os.fdopen(lfd, "r+", encoding="utf-8") as lf:
            fcntl.flock(lf.fileno(), fcntl.LOCK_EX)
            try:
                if not force_rebuild and _is_safe_executable(out_path):
                    _CACHED_SHIM_BIN = out_path
                    _CACHED_SHIM_CHECKED = True
                    _CACHED_SHIM_FROM_ENV = False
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
                    _CACHED_SHIM_FROM_ENV = False
                    return None
                os.chmod(tmp_out, 0o700)
                os.replace(tmp_out, out_path)
                if not _is_safe_executable(out_path):
                    _CACHED_SHIM_BIN = None
                    _CACHED_SHIM_CHECKED = True
                    _CACHED_SHIM_FROM_ENV = False
                    return None
                _CACHED_SHIM_BIN = out_path
                _CACHED_SHIM_CHECKED = True
                _CACHED_SHIM_FROM_ENV = False
                return out_path
            finally:
                fcntl.flock(lf.fileno(), fcntl.LOCK_UN)
    except Exception:  # noqa: BLE001
        _CACHED_SHIM_BIN = None
        _CACHED_SHIM_CHECKED = True
        _CACHED_SHIM_FROM_ENV = False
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
        self._broken: bool = False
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
        return not self._broken and len(self._out_buf) > 0

    def _queue_frame(self, ftype: int, payload: bytes = b"") -> bool:
        if self._sock is None or self._broken:
            raise BrokenPipeError(errno.EPIPE, "shim socket closed")
        frame = pack_frame(ftype, payload)
        self._out_buf += frame
        self.flush_writes()
        return True

    def flush_writes(self) -> bool:
        """Flush queued framed writes to the shim socket non-blockingly.

        Returns ``True`` when flushed, ``False`` on transient ``BlockingIOError``,
        and raises ``OSError`` on fatal socket errors (clearing pending writes and
        marking the transport broken so ``has_pending_write()`` becomes ``False``).
        """
        if self._broken:
            self._out_buf.clear()
            raise BrokenPipeError(errno.EPIPE, "shim socket broken")
        if self._sock is None or not self._out_buf:
            return True
        while self._out_buf:
            try:
                sent = self._sock.send(self._out_buf)
            except BlockingIOError:
                return False
            except OSError:
                self._out_buf.clear()
                self._broken = True
                raise
            if sent <= 0:
                self._out_buf.clear()
                self._broken = True
                raise BrokenPipeError(errno.EPIPE, "shim socket closed")
            del self._out_buf[:sent]
        return True

    def read_chunks(self, max_bytes: int = 262144) -> tuple[list[tuple[int, bytes]], bool, int | None]:
        chunks: list[tuple[int, bytes]] = []
        eof = self._broken
        if self._sock is not None and not self._broken:
            total = 0
            while total < max_bytes:
                try:
                    raw = self._sock.recv(65536)
                except BlockingIOError:
                    break
                except OSError:
                    eof = True
                    self._broken = True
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
        if self._broken:
            raise BrokenPipeError(errno.EPIPE, "shim socket broken")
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
        try:
            self._queue_frame(C2S_SIGNAL, struct.pack("<iB", int(sig), 1))
        except OSError:
            pass

    def detach(self) -> None:
        sock = self._sock
        self._sock = None
        if sock is not None:
            if not self._broken:
                try:
                    sock.setblocking(True)
                    sock.settimeout(0.1)
                    if self._out_buf:
                        sock.sendall(self._out_buf)
                        self._out_buf.clear()
                    sock.sendall(pack_frame(C2S_DETACH))
                except OSError:
                    self._broken = True
                    self._out_buf.clear()
            else:
                self._out_buf.clear()
            try:
                sock.close()
            except OSError:
                pass

    def ack_exit(self) -> None:
        sent = False
        if self._sock is not None and not self._broken:
            try:
                self._sock.setblocking(True)
                self._sock.settimeout(0.2)
                if self._out_buf:
                    self._sock.sendall(self._out_buf)
                    self._out_buf.clear()
                self._sock.sendall(pack_frame(C2S_ACK_EXIT))
                sent = True
            except OSError:
                self._broken = True
                self._out_buf.clear()
                try:
                    self._sock.close()
                except OSError:
                    pass
                self._sock = None
            finally:
                if self._sock is not None:
                    try:
                        self._sock.setblocking(False)
                    except OSError:
                        pass
        if not sent:
            # Best-effort short probe ack over a fresh Unix socket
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
        sock = self._sock
        self._sock = None
        if sock is not None:
            if not self._broken:
                try:
                    sock.setblocking(True)
                    sock.settimeout(0.2)
                    if self._out_buf:
                        sock.sendall(self._out_buf)
                        self._out_buf.clear()
                    sock.sendall(pack_frame(C2S_KILL_AND_EXIT, struct.pack("<I", max(0, int(grace_ms)))))
                    sent = True
                except OSError:
                    self._broken = True
                    self._out_buf.clear()
            else:
                self._out_buf.clear()
            try:
                sock.close()
            except OSError:
                pass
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


def _systemd_user_bus_available(env: dict[str, str] | None = None) -> bool:
    """Return True only when Linux ``systemd-run --user`` has a reachable user D-Bus session."""
    if not sys.platform.startswith("linux"):
        return False
    if not shutil.which("systemd-run"):
        return False
    bus_env = (env or {}).get("DBUS_SESSION_BUS_ADDRESS") or os.environ.get("DBUS_SESSION_BUS_ADDRESS", "")
    if str(bus_env).strip():
        return True
    try:
        return os.path.exists(f"/run/user/{os.getuid()}/bus")
    except (AttributeError, OSError):
        return False


def _launch_shim_and_read_handshake(
    cmd: list[str],
    env: dict[str, str],
    timeout_s: float = 5.0,
) -> tuple[int, bytes, str]:
    """Spawn *cmd* detached (posix_spawn-safe) and read its single-line JSON readiness handshake."""
    proc = subprocess.Popen(
        cmd,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=env,
        start_new_session=True,
        close_fds=True,
    )
    assert proc.stdout is not None
    ready_line = b""
    deadline = time.monotonic() + timeout_s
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

    err_txt = ""
    if b"\n" not in ready_line:
        try:
            proc.kill()
        except OSError:
            pass
        try:
            proc.wait(timeout=1.0)
        except Exception:  # noqa: BLE001
            pass
        if proc.stderr is not None:
            try:
                fd_err = proc.stderr.fileno()
                r, _, _ = select.select([fd_err], [], [], 0.05)
                if r:
                    err_txt = os.read(fd_err, 2048).decode("utf-8", errors="replace")
            except OSError:
                pass
            finally:
                try:
                    proc.stderr.close()
                except OSError:
                    pass
        return proc.pid, ready_line, err_txt

    try:
        if proc.stderr is not None:
            proc.stderr.close()
    except OSError:
        pass
    try:
        proc.wait(timeout=1.0)
    except Exception:  # noqa: BLE001
        pass
    return proc.pid, ready_line, err_txt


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
    direct_cmd = shim_cmd
    scoped_cmd: list[str] | None = None
    if use_systemd_scope and _systemd_user_bus_available(env):
        unit = systemd_unit or f"kore-shim-{hashlib.sha256(session_name.encode()).hexdigest()[:10]}"
        scoped_cmd = ["systemd-run", "--user", "--scope", "--quiet", f"--unit={unit}", "--", *direct_cmd]

    # Spawn without preexec_fn (posix_spawn-safe inside multi-threaded PtyDaemon!)
    proc_pid = 0
    ready_line = b""
    err_txt = ""
    if scoped_cmd is not None:
        try:
            proc_pid, ready_line, err_txt = _launch_shim_and_read_handshake(scoped_cmd, env)
        except OSError as exc:
            err_txt = str(exc)
            ready_line = b""
        if b"\n" not in ready_line:
            # Fall back cleanly to un-scoped launch when systemd-run fails on headless/container hosts.
            kill_shim_socket(sock_path, grace_ms=100)
            try:
                if os.path.exists(sock_path):
                    os.unlink(sock_path)
            except OSError:
                pass
            scoped_cmd = None

    if scoped_cmd is None:
        proc_pid, ready_line, err_txt = _launch_shim_and_read_handshake(direct_cmd, env)

    if b"\n" not in ready_line:
        raise RuntimeError(f"kore-pty-shim failed to start: {err_txt or ready_line!r}")

    first_line = ready_line.split(b"\n", 1)[0].decode("utf-8", errors="replace")
    try:
        ready_info = json.loads(first_line)
    except ValueError as exc:
        kill_shim_socket(sock_path, grace_ms=100)
        raise RuntimeError(f"kore-pty-shim invalid handshake JSON: {first_line!r}") from exc
    if not isinstance(ready_info, dict) or not ready_info.get("ok"):
        kill_shim_socket(sock_path, grace_ms=100)
        raise RuntimeError(f"kore-pty-shim handshake rejected: {ready_info!r}")

    try:
        transport, replay, ack = attach_shim(sock_path, since_byte_seq=0, timeout=3.0)
    except Exception:
        kill_shim_socket(sock_path, grace_ms=100)
        raise
    ack["shim_pid"] = int(ready_info.get("shim_pid") or ack.get("shim_pid") or proc_pid)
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
            ring_cap = max(65536, min(64 * 1024 * 1024, int(argv[i + 1])))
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
    try:
        parsed_meta = json.loads(meta_json) if meta_json else {}
        if not isinstance(parsed_meta, dict):
            parsed_meta = {}
    except (ValueError, TypeError):
        parsed_meta = {}

    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    if os.path.lexists(sock_path):
        try:
            os.unlink(sock_path)
        except OSError:
            pass
    prev_umask = os.umask(0o077)
    try:
        srv.bind(sock_path)
    finally:
        os.umask(prev_umask)
    os.chmod(sock_path, 0o600)
    bound_dev: int | None = None
    bound_ino: int | None = None
    try:
        bst = os.lstat(sock_path)
        bound_dev = bst.st_dev
        bound_ino = bst.st_ino
    except OSError:
        pass

    def _unlink_owned_socket() -> None:
        if bound_dev is None or bound_ino is None:
            return
        try:
            cst = os.lstat(sock_path)
            if cst.st_dev == bound_dev and cst.st_ino == bound_ino:
                os.unlink(sock_path)
        except OSError:
            pass

    srv.listen(16)
    srv.setblocking(False)
    os.set_inheritable(srv.fileno(), False)

    master_fd = -1
    sel: selectors.BaseSelector | None = None
    clients: dict[int, dict[str, Any]] = {}
    attached_fd: int | None = None

    def _close_c(fd: int) -> None:
        nonlocal attached_fd
        rec = clients.pop(fd, None)
        if not rec:
            return
        if attached_fd == fd:
            attached_fd = None
        if sel is not None:
            try:
                sel.unregister(rec["sock"])
            except Exception:  # noqa: BLE001
                pass
        try:
            rec["sock"].close()
        except OSError:
            pass

    try:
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
        max_pty_out = 4 * 1024 * 1024
        max_client_in = MAX_FRAME_PAYLOAD + FRAME_HDR_STRUCT.size
        replay_low_water = 2 * 1024 * 1024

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

        def _signal_child(sig_num: int, to_pg: bool) -> None:
            if not child_alive or pid <= 1 or not (0 < sig_num < 64):
                return
            if to_pg:
                fg = _fg_pgid()
                if fg > 1 and fg != pid:
                    try:
                        os.killpg(fg, sig_num)
                    except OSError:
                        pass
                try:
                    os.killpg(pid, sig_num)
                except OSError:
                    pass
            else:
                try:
                    os.kill(pid, sig_num)
                except OSError:
                    pass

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

        def _update_client_sel(fd: int) -> None:
            rec = clients.get(fd)
            if not rec or sel is None:
                return
            mask = selectors.EVENT_READ
            if rec["out"] or rec["replaying"]:
                mask |= selectors.EVENT_WRITE
            try:
                sel.modify(rec["sock"], mask, ("client", fd))
            except Exception:  # noqa: BLE001
                pass

        def _queue_c(fd: int, data: bytes) -> bool:
            rec = clients.get(fd)
            if not rec:
                return False
            if len(rec["out"]) + len(data) > 8 * 1024 * 1024:
                _close_c(fd)
                return False
            rec["out"] += data
            _update_client_sel(fd)
            return True

        def _pump_replay(fd: int) -> None:
            rec = clients.get(fd)
            while rec is not None and rec["replaying"] and len(rec["out"]) < replay_low_water:
                if rec["replay_cur_seq"] < base_seq:
                    rec["replay_cur_seq"] = base_seq
                rec["replay_end_seq"] = head_seq
                if rec["replay_cur_seq"] < head_seq:
                    off = rec["replay_cur_seq"] - base_seq
                    part = bytes(ring[off : off + 65536])
                    if not part:
                        break
                    rec["replay_cur_seq"] += len(part)
                    if not _queue_c(fd, pack_frame(S2C_DATA, struct.pack("<Q", rec["replay_cur_seq"]) + part)):
                        return
                    rec = clients.get(fd)
                else:
                    if not _queue_c(fd, pack_frame(S2C_REPLAY_DONE, struct.pack("<Q", head_seq))):
                        return
                    rec = clients.get(fd)
                    if rec is None:
                        return
                    rec["replaying"] = False
                    if not child_alive or rec["replay_send_exited"]:
                        rec["replay_send_exited"] = False
                        _queue_c(fd, pack_frame(S2C_EXITED, struct.pack("<iQ", exit_code, head_seq)))
                    break

        def _append_ring(chunk: bytes) -> None:
            nonlocal ring, base_seq, head_seq
            ring += chunk
            head_seq += len(chunk)
            if len(ring) > ring_cap:
                drop = len(ring) - ring_cap
                del ring[:drop]
                base_seq += drop

        def _deliver_pty_chunk(chunk: bytes) -> None:
            _append_ring(chunk)
            if attached_fd is not None and attached_fd in clients:
                arec = clients[attached_fd]
                if arec["replaying"]:
                    arec["replay_end_seq"] = head_seq
                    _pump_replay(attached_fd)
                else:
                    _queue_c(attached_fd, pack_frame(S2C_DATA, struct.pack("<Q", head_seq) + chunk))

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
                        clients[cfd] = {
                            "sock": cs,
                            "in": bytearray(),
                            "out": bytearray(),
                            "close_after_flush": False,
                            "replaying": False,
                            "replay_cur_seq": 0,
                            "replay_end_seq": 0,
                            "replay_send_exited": False,
                        }
                        sel.register(cs, selectors.EVENT_READ, ("client", cfd))
                elif kind == "pty":
                    if mask & selectors.EVENT_READ and master_fd >= 0:
                        drained = 0
                        while drained < 262144:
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
                            drained += len(chunk)
                            _deliver_pty_chunk(chunk)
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
                        peer_eof = False
                        avail_in = max_client_in - len(rec["in"])
                        if avail_in <= 0:
                            _close_c(cfd)
                            continue
                        try:
                            data = rec["sock"].recv(min(65536, avail_in))
                        except BlockingIOError:
                            data = None
                        except OSError:
                            data = b""
                        if data == b"":
                            peer_eof = True
                        elif data:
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
                                if _queue_c(cfd, pack_frame(S2C_ATTACH_ACK, _meta_bin(gap))):
                                    rec["replaying"] = True
                                    rec["replay_cur_seq"] = replay_from
                                    rec["replay_end_seq"] = head_seq
                                    rec["replay_send_exited"] = not child_alive
                                    _pump_replay(cfd)
                            elif ft == C2S_INPUT and master_fd >= 0 and pl:
                                if len(pty_out) + len(pl) <= max_pty_out:
                                    pty_out += pl
                                    try:
                                        sel.modify(
                                            master_fd, selectors.EVENT_READ | selectors.EVENT_WRITE, ("pty", None)
                                        )
                                    except Exception:  # noqa: BLE001
                                        pass
                            elif ft == C2S_RESIZE and len(pl) >= 8:
                                r_cols, r_rows, px_w, px_h = struct.unpack_from("<HHHH", pl, 0)
                                cols = max(2, r_cols)
                                rows = max(1, r_rows)
                                if master_fd >= 0:
                                    try:
                                        fcntl.ioctl(
                                            master_fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, px_w, px_h)
                                        )
                                        _signal_child(signal.SIGWINCH, True)
                                    except OSError:
                                        pass
                            elif ft == C2S_SIGNAL and len(pl) >= 5:
                                sig_num, to_pg = struct.unpack_from("<iB", pl, 0)
                                _signal_child(sig_num, bool(to_pg))
                            elif ft == C2S_GET_META:
                                tail = json.dumps(
                                    {
                                        "shim_pid": os.getpid(),
                                        "child_pid": pid,
                                        "child_start_ticks": child_ticks,
                                        "meta": parsed_meta,
                                    }
                                ).encode("utf-8")
                                _queue_c(cfd, pack_frame(S2C_META, _meta_bin(0) + tail))
                            elif ft == C2S_DETACH:
                                _close_c(cfd)
                                break
                            elif ft == C2S_KILL_AND_EXIT:
                                grace = struct.unpack_from("<I", pl, 0)[0] if len(pl) >= 4 else 350
                                grace = min(5000, grace)
                                if not child_alive:
                                    should_exit = True
                                else:
                                    killing = True
                                    kill_deadline = time.monotonic() + ((grace if grace > 0 else 350) / 1000.0)
                                    _signal_child(signal.SIGHUP, True)
                                    _signal_child(signal.SIGTERM, True)
                            elif ft == C2S_ACK_EXIT and not child_alive:
                                should_exit = True
                        if peer_eof and cfd in clients:
                            if rec["out"] or rec["replaying"]:
                                rec["close_after_flush"] = True
                                _update_client_sel(cfd)
                            else:
                                _close_c(cfd)
                            continue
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
                        if cfd in clients and rec["replaying"]:
                            _pump_replay(cfd)
                        if cfd in clients:
                            if not rec["out"] and not rec["replaying"] and rec["close_after_flush"]:
                                _close_c(cfd)
                            else:
                                _update_client_sel(cfd)

            if child_alive:
                try:
                    wp, wstat = os.waitpid(pid, os.WNOHANG)
                except ChildProcessError:
                    wp, wstat = pid, 0
                if wp == pid:
                    if master_fd >= 0:
                        final_drained = 0
                        while final_drained < 524288:
                            try:
                                ch = os.read(master_fd, 65536)
                            except OSError:
                                break
                            if not ch:
                                break
                            final_drained += len(ch)
                            _deliver_pty_chunk(ch)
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
                    exit_code = (
                        os.WEXITSTATUS(wstat)
                        if os.WIFEXITED(wstat)
                        else (-os.WTERMSIG(wstat) if os.WIFSIGNALED(wstat) else 0)
                    )
                    exited_at = time.monotonic()
                    if attached_fd is not None and attached_fd in clients:
                        arec = clients[attached_fd]
                        if arec["replaying"]:
                            arec["replay_send_exited"] = True
                            _pump_replay(attached_fd)
                        else:
                            _queue_c(attached_fd, pack_frame(S2C_EXITED, struct.pack("<iQ", exit_code, head_seq)))
                    if killing:
                        should_exit = True
                elif killing and time.monotonic() >= kill_deadline:
                    _signal_child(signal.SIGKILL, True)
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
        if sel is not None:
            try:
                sel.close()
            except Exception:  # noqa: BLE001
                pass
        _unlink_owned_socket()
    return 0


if __name__ == "__main__":
    if len(sys.argv) >= 2 and sys.argv[1] == "--shim-fallback":
        raise SystemExit(_run_python_fallback_shim(sys.argv[2:]))
