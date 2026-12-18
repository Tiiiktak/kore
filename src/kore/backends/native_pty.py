"""Independent persistent per-node Native PTY daemon, client, backend, and tap.

100% Python stdlib only.

Architecture (REX-01 .. REX-11 Parity):
- `PtyDaemon` runs as a detached background process (`start_new_session=True`),
  listening on a host-local Unix domain socket (`$KORE_RUNTIME_DIR/pty/daemon.sock`,
  mode 0600) with PID file `daemon.pid`.
- All live PTY master fds and client control/stream sockets are multiplexed in a
  single non-blocking `selectors.DefaultSelector` event loop with quiet-PTY (>2s idle)
  scheduling, slow-client isolation, authoritative PTY backpressure, 10/s meta-event
  coalescing, bounded 64 KiB VT query reply queues, and parallel SIGHUP shutdown.
- `EventRing` uses bounded paged storage with stdlib `zlib` cold-page compression,
  viewport-first binary snapshots (`encode_snapshot` / `GHOSTSNP`), local `format`
  slicing, and UTF-8 boundary-safe `BlobStore` (`blob_read`, 5 min TTL).
- Per-Block priority ownership queue (`take` / `request` / `disown` + 60s reclaim),
  `undoable_for_secs` (0..600s, default 60s) live-PTY hold buffer, opt-in
  `systemd-run --user --scope` cgroup OOM isolation, `/etc/machine-id` sharded
  `0600` debounced snapshots, `TIOCSWINSZ` pixel dimensions, Kitty `t=f`/`t=s`
  inline zlib transcoding, atomic `write_atomic` (`send --submit`), PID+start_time
  reuse protection, and inline `OSC 7501` / `OSC 7577` hooks.
- `NativePtyTap` & `in_process_tap()` maintain full backward compatibility with the
  `PaneTap` `start()` / `pull(max_wait)` / `close()` contract and verbatim
  `r/o/g/h/e` protocol while adding `since_seq`, `seq_gap`, and zero-subprocess
  in-process streaming.
"""

from __future__ import annotations

import argparse
import base64
from concurrent.futures import ThreadPoolExecutor, TimeoutError as FuturesTimeoutError
import errno
import fcntl
import json
import os
import pty
import re
import secrets
import select
import selectors
import shlex
import shutil
import signal
import socket
import stat
import struct
import subprocess
import sys
import tempfile
import termios
import threading
import time
import traceback
import zlib
from collections import deque
from dataclasses import dataclass, field
from typing import Any, Callable, Iterator

try:
    from kore.backends.base import (
        AgentProvider,
        SessionMeta,
        SessionSpec,
        SessionView,
        _kore_open_exists,
        _xterm_kore_ready,
        build_kore_terminal_env,
        build_provider_command,
        normalize_session_name,
        provider_env_overrides,
        render_shell_init,
        resolve_kore_bin_dir,
        runtime_dir as _default_kore_runtime_dir,
        strip_internal_daemon_env,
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
        _kore_open_exists,
        _xterm_kore_ready,
        build_kore_terminal_env,
        build_provider_command,
        normalize_session_name,
        provider_env_overrides,
        render_shell_init,
        resolve_kore_bin_dir,
        runtime_dir as _default_kore_runtime_dir,
        strip_internal_daemon_env,
    )

from kore.backends.shim_client import (
    DirectPtyTransport,
    PtyTransport,
    ShimTransport,
    attach_shim,
    discover_live_shims,
    ensure_shim_binary,
    kill_shim_socket,
    probe_shim_meta,
    spawn_shim,
)
from kore.protocols.binary_wire import (
    MODE_ALT_SCREEN,
    MODE_BRACKETED_PASTE,
    MODE_CANONICAL_ECHO,
    MODE_CURSOR_VISIBLE,
    MODE_MOUSE_ANY,
    MODE_MOUSE_SGR,
    encode_ghostsnp,
    encode_snapshot,
)
from kore.protocols.vt_store import VtCheckpoint, VtStore
from kore.protocols.entity_ids import (
    DEFAULT_BLOCK_REGISTRY,
    AsyncEntityMirror,
    EntityRegistry,
    _read_bytes_bounded,
    default_local_entity_registry_path,
    open_local_entity_registry,
)
from kore.protocols.machine_id import (
    _SHARED_FSTYPES,
    _SHARED_PREFIXES,
    _unescape_mount_field,
    get_machine_id,
    is_shared_filesystem,
    resolve_sharded_state_dir,
)
from kore.protocols.osc7 import Osc7Tracker
from kore.protocols.osc7501 import Osc7501Tracker
from kore.protocols.osc7577 import (
    BUILTIN_TRUST_RULES,
    Osc7577Tracker,
    ResumeIntent,
    ResumeTrustRule,
    evaluate_resume_trust,
    generate_osc7577_token,
    read_pid_start_ticks,
)
from kore.protocols.vt_engine import (
    MODE_KITTY_KB,
    MODE_SYNC_OUTPUT,
    VtEngine,
    _serialize_row,
    create_vt_engine,
)

DEFAULT_SUBMIT_DELAY_MS = 150
MAX_SUBMIT_DELAY_MS = 5000


def _render_vt_read_text(
    vt: Any,
    *,
    lines: int,
    ansi: bool,
    max_bytes: int,
    screen: bool = False,
) -> str:
    """Render clean read text directly from authoritative VtEngine cells.

    Honors ``screen=True`` (viewport-only) and alt-screen TUIs (never mixing stale primary
    scrollback into an active fullscreen alt-screen app), preserves line-by-line SGR ANSI
    when ``ansi=True``, and trims safely to ``lines`` and ``max_bytes``.
    """
    if vt is None:
        return ""
    viewport_only = bool(screen) or bool(getattr(vt, "in_alt_screen", False))
    if not ansi:
        vp_lines = list(vt.get_viewport_lines())
        vt_lines = vp_lines if viewport_only else (list(vt.get_scrollback_lines()) + vp_lines)
        while vt_lines and not vt_lines[-1]:
            vt_lines.pop()
        if not vt_lines:
            return ""
        text = "\n".join(vt_lines[-lines:])
    else:
        mirror = getattr(vt, "_mirror", vt)
        grid = getattr(mirror, "_grid", None)
        scrollback = getattr(mirror, "_scrollback", None)
        if grid is not None:
            rows_src = list(grid) if (viewport_only or scrollback is None) else (list(scrollback) + list(grid))
            ansi_lines = [_serialize_row(r) for r in rows_src]
            while ansi_lines and not ansi_lines[-1]:
                ansi_lines.pop()
            if not ansi_lines:
                return ""
            text = "\n".join(ansi_lines[-lines:])
        else:
            vp_b, sb_b = vt.serialize_viewport_and_scrollback(
                max_scrollback_bytes=0 if viewport_only else max_bytes
            )
            raw_vt = (
                (sb_b + (b"\n" if sb_b and not sb_b.endswith(b"\n") else b"") + vp_b)
                if not viewport_only
                else vp_b
            )
            if not raw_vt:
                return ""
            vt_txt = raw_vt.decode("utf-8", errors="replace").replace("\r\n", "\n")
            text = "\n".join(vt_txt.split("\n")[-lines:])
    encoded = text.encode("utf-8")
    if len(encoded) > max_bytes:
        text = _trim_front_escape_safe(encoded, max_bytes).decode("utf-8", errors="replace")
    return text

DEFAULT_RING_MAX_BYTES = 4 * 1024 * 1024  # 4 MiB default (configurable up to 64 MiB)
MAX_RING_BYTES = 64 * 1024 * 1024
DEFAULT_PAGE_SIZE = 65536
DEFAULT_RESIZE_LEASE_TTL = 30.0
DEFAULT_OWNERSHIP_GRACE_S = 60.0
DEFAULT_UNDOABLE_SECS = 60
MAX_UNDOABLE_SECS = 600
DEFAULT_STREAM_OUTBUF_MAX = 8 * 1024 * 1024
DEFAULT_ATTACH_REPLAY_MAX_BYTES = DEFAULT_STREAM_OUTBUF_MAX // 2
MAX_CLIENT_INBUF_BYTES = 4 * 1024 * 1024
MAX_PTY_WRITE_BUF_BYTES = 4 * 1024 * 1024
MAX_REAP_DRAIN_BYTES = 262144
CLIENT_BACKPRESSURE_WATERMARK = 512 * 1024
CLIENT_BACKPRESSURE_LOW_WATER = 256 * 1024
CLIENT_BACKPRESSURE_EVICT_S = 15.0
DEFAULT_VT_REPLY_MAX_BYTES = 65536
DEFAULT_META_EVENT_RATE_HZ = 10.0
QUIET_PTY_IDLE_S = 2.0
VT_CHECKPOINT_INTERVAL_S = 5.0
DAEMON_RELOADING_MAX_AGE_S = 15.0
DEFAULT_BLOB_TTL_S = 300.0
DEFAULT_CELL_WIDTH_PX = 8
DEFAULT_CELL_HEIGHT_PX = 16
DEFAULT_KITTY_MAX_RAW_BYTES = 8 * 1024 * 1024
MAX_PENDING_KITTY_JOBS = 16
MAX_UNIX_SOCK_PATH = 104
MAX_CLIENT_ID_BYTES = 256
_SHELL_INIT_SWEEP_AGE_S = 300.0
_SHELL_INIT_SWEEP_INTERVAL_S = 60.0
_SETSID_CTTY_CHECKED = False
_SETSID_CTTY_BIN: str | None = None


def _clamp_utf8(text: str, max_bytes: int) -> str:
    """Truncate *text* cleanly on a UTF-8 codepoint boundary to <= *max_bytes*."""
    s = str(text or "")
    raw = s.encode("utf-8", errors="replace")
    if len(raw) <= max_bytes:
        return s
    trimmed = raw[:max_bytes]
    while trimmed and (trimmed[-1] & 0xC0) == 0x80:
        trimmed = trimmed[:-1]
    while trimmed:
        try:
            return trimmed.decode("utf-8")
        except UnicodeDecodeError:
            trimmed = trimmed[:-1]
    return ""


def _detect_setsid_ctty_bin() -> str | None:
    """Detect Linux util-linux ``setsid --ctty`` once so Popen avoids multi-threaded preexec_fn."""
    global _SETSID_CTTY_CHECKED, _SETSID_CTTY_BIN
    if _SETSID_CTTY_CHECKED:
        return _SETSID_CTTY_BIN
    _SETSID_CTTY_CHECKED = True
    if not sys.platform.startswith("linux"):
        _SETSID_CTTY_BIN = None
        return None
    cand = shutil.which("setsid")
    if not cand:
        _SETSID_CTTY_BIN = None
        return None
    try:
        r = subprocess.run([cand, "--help"], capture_output=True, text=True, timeout=2.0)
        help_text = (r.stdout or "") + (r.stderr or "")
        if "--ctty" in help_text or "-c," in help_text:
            _SETSID_CTTY_BIN = cand
            return cand
    except Exception:  # noqa: BLE001
        pass
    _SETSID_CTTY_BIN = None
    return None


def _resolve_executable(exe: str, path_env: str = "") -> str | None:
    """Resolve *exe* against *path_env* without spawning a subprocess."""
    if not exe:
        return None
    if os.path.sep in exe or (os.path.altsep and os.path.altsep in exe):
        if os.path.isfile(exe) and os.access(exe, os.X_OK):
            return exe
        return None
    return shutil.which(exe, path=path_env if path_env else None)


def _sweep_stale_shell_init(runtime_base: str, *, max_age_s: float = _SHELL_INIT_SWEEP_AGE_S) -> None:
    """Remove leaked shell-init temp rcfiles/directories older than *max_age_s*."""
    init_root = os.path.join(runtime_base, "shell-init")
    if not os.path.isdir(init_root):
        return
    cutoff = time.time() - max(1.0, float(max_age_s))
    try:
        entries = list(os.scandir(init_root))
    except OSError:
        return
    for ent in entries:
        if not ent.name.startswith(("kore-rc-", "kore-zdot-")):
            continue
        try:
            st = ent.stat(follow_symlinks=False)
            if st.st_mtime >= cutoff:
                continue
            if stat.S_ISDIR(st.st_mode):
                shutil.rmtree(ent.path, ignore_errors=True)
            else:
                os.unlink(ent.path)
        except OSError:
            pass

_KITTY_FORBIDDEN_COMPONENTS: frozenset[str] = frozenset(
    {
        ".ssh",
        ".aws",
        ".kore",
        ".gnupg",
        ".kube",
        ".docker",
        ".netrc",
        ".npmrc",
        ".pypirc",
        ".git-credentials",
    }
)
_KITTY_FORBIDDEN_PREFIXES: tuple[str, ...] = (
    "/proc",
    "/etc",
    "/sys",
    "/run/secrets",
    "/var/run",
)
_KITTY_EXECUTOR_LOCK = threading.Lock()
_KITTY_EXECUTOR: ThreadPoolExecutor | None = None

_ANSI_STRIP_RE = re.compile(
    r"\x1b(?:\][^\x07\x1b]*(?:\x07|\x1b\\)|\[[0-?]*[ -/]*[@-~]|[@-Z\\-_])"
)
_OSC_TITLE_RE = re.compile(rb"\x1b\]([02]);([^\x07\x1b]{0,512})(?:\x07|\x1b\\)")
_SAFE_UNIT_RE = re.compile(r"[^A-Za-z0-9_.-]+")

# Compact binary event kinds for compressed cold EventRing pages
_EV_KIND_OUTPUT = 1
_EV_KIND_RESIZE = 2
_EV_KIND_EXIT = 3
_PAGE_EV_HDR = struct.Struct("!QBdHHiHI")


def _unix_socket_listening(sock_path: str) -> bool:
    """Return True if *sock_path* is an actively listening Unix domain socket."""
    try:
        st = os.stat(sock_path)
    except OSError:
        return False
    if not stat.S_ISSOCK(st.st_mode):
        return False
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.settimeout(0.2)
    try:
        sock.connect(sock_path)
        return True
    except OSError:
        return False
    finally:
        try:
            sock.close()
        except OSError:
            pass


def default_pty_socket_path(runtime_dir: str | None = None) -> str:
    """Return the canonical PtyDaemon Unix socket path (eliminating runtime_dir split-brain).

    Always resolves to ``<base>/pty/daemon.sock`` where ``<base>`` is *runtime_dir*
    if given, else ``$KORE_RUNTIME_DIR`` or ``/tmp/kore-<uid>``. Idempotent if
    *runtime_dir* already ends with ``pty``. If a legacy daemon is already listening
    at ``<base>/daemon.sock`` (and not at ``<base>/pty/daemon.sock``), preserves
    compatibility by returning the active legacy socket path.
    """
    base = (
        os.path.abspath(os.path.expanduser(runtime_dir))
        if runtime_dir
        else os.path.abspath(_default_kore_runtime_dir())
    )
    if os.path.basename(os.path.normpath(base)) == "pty":
        return os.path.join(base, "daemon.sock")
    canonical = os.path.join(base, "pty", "daemon.sock")
    legacy = os.path.join(base, "daemon.sock")
    if not os.path.exists(canonical) and os.path.exists(legacy):
        if _unix_socket_listening(legacy):
            return legacy
    return canonical


def pty_runtime_dir(runtime_dir: str | None = None) -> str:
    """Resolve the canonical host-local runtime directory for the PTY daemon."""
    return os.path.dirname(default_pty_socket_path(runtime_dir))


def is_daemon_reloading(
    runtime_dir: str | None = None, *, max_age_s: float = DAEMON_RELOADING_MAX_AGE_S
) -> bool:
    """Return True if ``<runtime_dir>/daemon.reloading`` exists and is fresher than *max_age_s*."""
    try:
        rdir = pty_runtime_dir(runtime_dir)
        marker = os.path.join(rdir, "daemon.reloading")
        st = os.stat(marker)
        age = time.time() - float(st.st_mtime)
        return age < max(0.5, float(max_age_s))
    except OSError:
        return False


def _raw_pty_state_base_dir(
    state_dir: str | None = None,
    *,
    runtime_dir: str | None = None,
) -> str:
    """Resolve unsharded durable state root without performing shared-FS syscalls."""
    if state_dir:
        return os.path.abspath(os.path.expanduser(state_dir))
    env_state = (
        os.environ.get("KORE_PTY_STATE_DIR", "").strip()
        or os.environ.get("KORE_STATE_HOME", "").strip()
    )
    if env_state:
        return os.path.abspath(os.path.expanduser(env_state))

    env_rt = os.environ.get("KORE_RUNTIME_DIR", "").strip()
    default_rt = os.path.abspath(_default_kore_runtime_dir())
    if runtime_dir:
        norm_in = os.path.abspath(os.path.expanduser(runtime_dir))
        default_pty_rt = os.path.join(default_rt, "pty")
        if norm_in not in (default_rt, default_pty_rt):
            return os.path.abspath(pty_runtime_dir(norm_in))
    if env_rt:
        return os.path.join(os.path.abspath(os.path.expanduser(env_rt)), "state")
    return os.path.abspath(os.path.expanduser("~/.kore"))


def _resolve_pty_state_dir_and_shared(
    state_dir: str | None = None,
    *,
    runtime_dir: str | None = None,
    mounts_path: str = "/proc/mounts",
) -> tuple[str, bool]:
    """Resolve ``(durable_state_dir, is_shared_fs)`` without blocking on GPFS/NFS syscalls.

    When the target path sits lexically on a shared mount (from ``/proc/mounts``),
    computes the machine-ID sharded path purely in memory (zero ``stat``/``mkdir``
    on GPFS) so hot paths and daemon startup never stall on a hung shared FS.
    """
    raw_base = _raw_pty_state_base_dir(state_dir, runtime_dir=runtime_dir)
    if _path_is_on_shared_mount(raw_base, mounts_path=mounts_path):
        return os.path.join(raw_base, "machines", get_machine_id()), True
    if is_shared_filesystem(raw_base, mounts_path=mounts_path):
        return os.path.join(raw_base, "machines", get_machine_id()), True
    return resolve_sharded_state_dir(raw_base, mounts_path=mounts_path), False


def default_pty_state_dir(
    state_dir: str | None = None,
    *,
    runtime_dir: str | None = None,
    mounts_path: str = "/proc/mounts",
) -> str:
    """Resolve persistent state directory with automatic machine-ID sharding (REX-10).

    - Explicit *state_dir*, ``$KORE_PTY_STATE_DIR``, or ``$KORE_STATE_HOME`` is always
      passed through ``resolve_sharded_state_dir``.
    - When using the default runtime directory without ``$KORE_RUNTIME_DIR`` isolation,
      defaults to ``resolve_sharded_state_dir("~/.kore")`` so snapshots/entities survive
      host reboots while safely sharding on GPFS/NFS.
    - When an explicit custom *runtime_dir* or ``$KORE_RUNTIME_DIR`` is provided without
      a separate state dir (e.g. isolated tests), keeps state isolated inside that dir.
    """
    raw_base = _raw_pty_state_base_dir(state_dir, runtime_dir=runtime_dir)
    return resolve_sharded_state_dir(raw_base, mounts_path=mounts_path)


def default_entity_registry_path(
    state_dir: str | None = None,
    *,
    runtime_dir: str | None = None,
    mounts_path: str = "/proc/mounts",
) -> str:
    """Canonical path to ``entities.json`` shared between ``PtyDaemon`` and ``BackendRouter``."""
    return os.path.join(
        default_pty_state_dir(state_dir, runtime_dir=runtime_dir, mounts_path=mounts_path),
        "entities.json",
    )


def probe_pty_mode_bits(fd: int | None) -> int:
    """Probe live terminal mode bits from a PTY fd.

    Bit 5 (``0x20``, ``MODE_CANONICAL_ECHO``) is set iff both ``ICANON`` and
    ``ECHO`` are enabled in the PTY's termios ``lflag`` (password prompts clear
    ``ECHO``; raw/full-screen TUIs clear ``ICANON``).
    """
    bits = MODE_CURSOR_VISIBLE
    if fd is None or fd < 0:
        return bits
    try:
        attrs = termios.tcgetattr(fd)
        lflag = int(attrs[3])
        if (lflag & termios.ICANON) and (lflag & termios.ECHO):
            bits |= MODE_CANONICAL_ECHO
    except (termios.error, OSError, ValueError):
        pass
    return bits


def _set_winsize(
    fd: int, cols: int, rows: int, pixel_w: int = 0, pixel_h: int = 0
) -> None:
    """Apply TIOCSWINSZ on a PTY fd with cell and pixel dimensions."""
    c = max(1, min(0xFFFF, int(cols)))
    r = max(1, min(0xFFFF, int(rows)))
    pw = int(pixel_w) if int(pixel_w) > 0 else min(0xFFFF, c * DEFAULT_CELL_WIDTH_PX)
    ph = int(pixel_h) if int(pixel_h) > 0 else min(0xFFFF, r * DEFAULT_CELL_HEIGHT_PX)
    winsz = struct.pack("HHHH", r, c, max(0, min(0xFFFF, pw)), max(0, min(0xFFFF, ph)))
    fcntl.ioctl(fd, termios.TIOCSWINSZ, winsz)


def get_winsize(fd: int) -> tuple[int, int, int, int]:
    """Read (cols, rows, pixel_w, pixel_h) from a PTY fd via TIOCGWINSZ."""
    raw = fcntl.ioctl(fd, termios.TIOCGWINSZ, b"\x00" * 8)
    rows, cols, pixel_w, pixel_h = struct.unpack("HHHH", raw)
    return cols, rows, pixel_w, pixel_h


def is_same_process(pid: int, expected_start_ticks: int) -> bool:
    """Verify *pid* is alive and matches *expected_start_ticks* (guards against PID reuse)."""
    if pid <= 0:
        return False
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        pass
    if expected_start_ticks > 0:
        cur = read_pid_start_ticks(pid)
        if cur > 0 and cur != expected_start_ticks:
            return False
    return True


def read_process_cwd(pid: int, *, proc_root: str = "/proc") -> str:
    """Best-effort live CWD probe for a child PID on Linux (/proc/<pid>/cwd)."""
    if pid <= 0:
        return ""
    try:
        return os.readlink(f"{proc_root}/{pid}/cwd")
    except OSError:
        return ""


_WRAPPER_BINS: frozenset[str] = frozenset(
    {
        "env",
        "nohup",
        "stdbuf",
        "timeout",
        "nice",
        "ionice",
        "sudo",
        "setsid",
        "exec",
        "time",
    }
)
_INTERPRETER_BINS: frozenset[str] = frozenset(
    {
        "node",
        "nodejs",
        "bun",
        "deno",
        "npx",
        "python",
        "python3",
        "sh",
        "bash",
        "zsh",
        "dash",
        "fish",
    }
)
_WRAPPER_FLAG_WITH_ARG: frozenset[str] = frozenset({"-u", "-C", "-S", "-s", "-k", "-n", "-i", "-o", "-e"})


def _read_proc_comm(pid: int, *, proc_root: str = "/proc") -> str:
    if pid <= 0:
        return ""
    try:
        with open(f"{proc_root}/{pid}/comm", "r", encoding="utf-8", errors="replace") as fh:
            return fh.readline().strip()
    except OSError:
        return ""


def _read_proc_cmdline(pid: int, *, proc_root: str = "/proc") -> list[str]:
    if pid <= 0:
        return []
    try:
        with open(f"{proc_root}/{pid}/cmdline", "rb") as fh:
            raw = fh.read(4096)
    except OSError:
        return []
    if not raw:
        return []
    parts = [p.decode("utf-8", errors="replace") for p in raw.split(b"\x00")]
    while parts and not parts[-1]:
        parts.pop()
    return parts


def _read_proc_stat_fields(pid: int, *, proc_root: str = "/proc") -> tuple[int, str, int]:
    """Read ``(pgrp, state, start_ticks)`` from ``/proc/<pid>/stat`` in one syscall."""
    if pid <= 0:
        return 0, "", 0
    try:
        with open(f"{proc_root}/{pid}/stat", "r", encoding="utf-8", errors="replace") as fh:
            data = fh.read()
    except OSError:
        return 0, "", 0
    rparen = data.rfind(")")
    if rparen < 0:
        return 0, "", 0
    rest = data[rparen + 2 :].split()
    if len(rest) < 20:
        return 0, "", 0
    state = rest[0]
    try:
        pgrp = int(rest[2])
    except ValueError:
        pgrp = 0
    try:
        start_ticks = int(rest[19])
    except ValueError:
        start_ticks = 0
    return pgrp, state, start_ticks


def _normalize_fg_process(comm: str, cmdline: list[str]) -> str:
    """Derive canonical foreground process name from cmdline + comm.

    Strips leading ``-`` on login shells, unwraps launcher wrappers
    (``env``/``nohup``/``timeout``/``stdbuf``), and extracts script/module targets
    for runtime wrappers (e.g. ``node /.../claude`` -> ``claude``, ``python3 -m pytest``
    -> ``pytest``, ``sh /.../ducx`` -> ``ducx``) while preserving interpreter names for
    inline code flags (e.g. ``python3 -c ...`` -> ``python3``).
    """
    argv = [a for a in (cmdline or []) if a]
    idx = 0
    n = len(argv)

    # Peel off launcher wrappers (env, nohup, stdbuf, timeout, etc.)
    while idx < n:
        base = os.path.basename(argv[idx]).lstrip("-")
        low = base.lower()
        if low not in _WRAPPER_BINS:
            break
        idx += 1
        # Skip wrapper flags / VAR=VAL assignments / timeout duration
        while idx < n:
            arg = argv[idx]
            if arg == "--":
                idx += 1
                break
            if low == "env" and "=" in arg and not arg.startswith("-"):
                idx += 1
                continue
            if low == "timeout" and not arg.startswith("-") and arg[0].isdigit():
                idx += 1
                continue
            if arg.startswith("-"):
                idx += 1
                if arg in _WRAPPER_FLAG_WITH_ARG and idx < n:
                    idx += 1
                continue
            break

    if idx < n:
        exe = os.path.basename(argv[idx]).lstrip("-")
        low_exe = exe.lower()
        is_interp = low_exe in _INTERPRETER_BINS or low_exe.startswith("python3.")
        if is_interp and idx + 1 < n:
            j = idx + 1
            while j < n:
                arg = argv[j]
                if arg in ("-c", "-e", "--eval", "-p", "--print"):
                    # Inline code execution: keep the interpreter itself
                    return exe
                if low_exe.startswith("python") and arg == "-m" and j + 1 < n:
                    mod = os.path.basename(argv[j + 1]).split(".", 1)[0].strip()
                    return mod or exe
                if arg.startswith("-"):
                    j += 1
                    continue
                # Non-flag script/binary path argument
                cand = os.path.basename(arg).lstrip("-")
                if cand:
                    return cand
                break
        if exe:
            return exe

    clean_comm = str(comm or "").strip().lstrip("-")
    return os.path.basename(clean_comm) if clean_comm else ""


def collect_descendant_processes(
    root_pid: int,
    *,
    proc_root: str = "/proc",
    max_pids: int = 64,
) -> list[dict[str, Any]]:
    """Fast O(descendants) BFS over ``/proc/<pid>/task/*/children`` on Linux."""
    if root_pid <= 0:
        return []
    visited: set[int] = {int(root_pid)}
    queue: deque[tuple[int, int]] = deque([(int(root_pid), 0)])
    descendants: list[dict[str, Any]] = []

    while queue and len(descendants) < max_pids:
        cur_pid, depth = queue.popleft()
        task_dir = f"{proc_root}/{cur_pid}/task"
        try:
            tids = os.listdir(task_dir)
        except OSError:
            continue
        child_pids: list[int] = []
        for tid in tids[:32]:
            try:
                with open(f"{task_dir}/{tid}/children", "r", encoding="ascii", errors="ignore") as fh:
                    raw_children = fh.read().strip()
            except OSError:
                continue
            if not raw_children:
                continue
            for tok in raw_children.split():
                if tok.isdigit():
                    cpid = int(tok)
                    if cpid > 0 and cpid not in visited:
                        visited.add(cpid)
                        child_pids.append(cpid)
        for cpid in child_pids:
            if len(descendants) >= max_pids:
                break
            pgrp, pstate, st_ticks = _read_proc_stat_fields(cpid, proc_root=proc_root)
            comm = _read_proc_comm(cpid, proc_root=proc_root)
            cmdline = _read_proc_cmdline(cpid, proc_root=proc_root)
            cwd = read_process_cwd(cpid, proc_root=proc_root)
            descendants.append(
                {
                    "pid": cpid,
                    "ppid": cur_pid,
                    "pgrp": pgrp,
                    "state": pstate,
                    "comm": comm,
                    "process": _normalize_fg_process(comm, cmdline),
                    "cmdline": cmdline,
                    "cwd": cwd,
                    "start_ticks": st_ticks,
                    "depth": depth + 1,
                }
            )
            queue.append((cpid, depth + 1))

    return descendants


def probe_pty_foreground(
    master_fd: int | None,
    root_pid: int,
    *,
    fg_pgid_override: int | None = None,
    osc7_cwd: str = "",
    osc7_host: str = "",
    osc7_is_local: bool = True,
    osc7_updated_mono: float = 0.0,
    last_proc_cwd: str = "",
    last_proc_cwd_mono: float = 0.0,
    fallback_cwd: str = "",
    now_mono: float | None = None,
    proc_root: str = "/proc",
) -> dict[str, Any]:
    """Probe live foreground process group, descendants, and CWD for a PTY session."""
    cur_mono = time.monotonic() if now_mono is None else float(now_mono)
    fg_pgid = int(fg_pgid_override) if (fg_pgid_override is not None and int(fg_pgid_override) > 0) else 0
    if fg_pgid <= 0 and master_fd is not None and master_fd >= 0:
        try:
            fg_pgid = int(os.tcgetpgrp(master_fd))
        except OSError:
            fg_pgid = 0

    descendants = collect_descendant_processes(root_pid, proc_root=proc_root)

    # Select foreground PID: deepest live non-zombie process in fg_pgid, else fg_pgid, else root_pid
    fg_entry: dict[str, Any] | None = None
    if fg_pgid > 0:
        in_fg_group = [
            d for d in descendants if d.get("pgrp") == fg_pgid and d.get("state") != "Z"
        ]
        if in_fg_group:
            # Prefer deepest descendant in the foreground pgrp (actual active leaf command)
            in_fg_group.sort(key=lambda d: (int(d.get("depth", 0)), int(d.get("pid", 0))))
            fg_entry = in_fg_group[-1]
        elif fg_pgid != root_pid:
            # Foreground pgrp leader not yet observed in /proc children: inspect directly
            pgrp, pstate, st_ticks = _read_proc_stat_fields(fg_pgid, proc_root=proc_root)
            if pstate and pstate != "Z":
                comm = _read_proc_comm(fg_pgid, proc_root=proc_root)
                cmdline = _read_proc_cmdline(fg_pgid, proc_root=proc_root)
                cwd = read_process_cwd(fg_pgid, proc_root=proc_root)
                fg_entry = {
                    "pid": fg_pgid,
                    "ppid": root_pid,
                    "pgrp": pgrp or fg_pgid,
                    "state": pstate,
                    "comm": comm,
                    "process": _normalize_fg_process(comm, cmdline),
                    "cmdline": cmdline,
                    "cwd": cwd,
                    "start_ticks": st_ticks,
                    "depth": 1,
                }
                descendants.append(fg_entry)

    if fg_entry is not None:
        fg_pid = int(fg_entry["pid"])
        fg_comm = str(fg_entry["comm"])
        fg_cmdline = list(fg_entry["cmdline"])
        fg_process = str(fg_entry["process"])
        fg_start_ticks = int(fg_entry["start_ticks"])
        fg_proc_cwd = str(fg_entry.get("cwd") or "")
    else:
        fg_pid = int(root_pid) if root_pid > 0 else 0
        _rpgrp, _rstate, fg_start_ticks = _read_proc_stat_fields(fg_pid, proc_root=proc_root)
        fg_comm = _read_proc_comm(fg_pid, proc_root=proc_root)
        fg_cmdline = _read_proc_cmdline(fg_pid, proc_root=proc_root)
        fg_process = _normalize_fg_process(fg_comm, fg_cmdline)
        fg_proc_cwd = read_process_cwd(fg_pid, proc_root=proc_root)

    root_proc_cwd = read_process_cwd(root_pid, proc_root=proc_root) if root_pid > 0 else ""
    proc_cwd = fg_proc_cwd or root_proc_cwd
    proc_cwd_changed = bool(proc_cwd and proc_cwd != last_proc_cwd)
    eff_proc_mono = cur_mono if proc_cwd_changed else last_proc_cwd_mono

    # Strict live_cwd precedence:
    # 1. Remote SSH with OSC 7 -> osc7_cwd
    # 2. Fresh /proc change -> proc_cwd
    # 3. More recent local OSC 7 -> osc7_cwd
    # 4. /proc cwd -> osc7_cwd -> fallback_cwd
    if fg_process == "ssh" and osc7_cwd:
        live_cwd = osc7_cwd
    elif proc_cwd_changed:
        live_cwd = proc_cwd
    elif osc7_cwd and osc7_is_local and osc7_updated_mono > eff_proc_mono:
        live_cwd = osc7_cwd
    else:
        live_cwd = proc_cwd or (osc7_cwd if osc7_is_local else "") or fallback_cwd

    return {
        "live_cwd": live_cwd,
        "proc_cwd": proc_cwd,
        "proc_cwd_changed": proc_cwd_changed,
        "proc_cwd_mono": eff_proc_mono,
        "fg_pid": fg_pid,
        "fg_pgid": fg_pgid if fg_pgid > 0 else fg_pid,
        "fg_comm": fg_comm,
        "fg_process": fg_process,
        "fg_cmdline": fg_cmdline,
        "fg_start_ticks": fg_start_ticks,
        "root_pid": int(root_pid),
        "descendants": descendants,
        "osc7_host": osc7_host,
    }


def build_systemd_scope_command(
    session_name: str,
    argv: list[str],
    *,
    enabled: bool | None = None,
    which_fn: Callable[[str], str | None] = shutil.which,
    check_bus: bool = True,
) -> list[str]:
    """Wrap *argv* in a per-terminal Linux ``systemd-run --user --scope`` for OOM isolation (REX-06).

    Opt-in via ``enabled=True`` or ``KORE_PTY_SYSTEMD_SCOPE=1``. Falls back silently
    to direct *argv* when disabled, non-Linux, or systemd user bus is unavailable.
    """
    use_scope = enabled if enabled is not None else (os.environ.get("KORE_PTY_SYSTEMD_SCOPE") == "1")
    if not use_scope:
        return list(argv)
    if not sys.platform.startswith("linux"):
        return list(argv)
    systemd_run = which_fn("systemd-run")
    if not systemd_run:
        return list(argv)
    if check_bus:
        bus_env = os.environ.get("DBUS_SESSION_BUS_ADDRESS", "")
        default_bus = f"/run/user/{os.getuid()}/bus"
        if not bus_env and not os.path.exists(default_bus):
            return list(argv)
    safe_name = _SAFE_UNIT_RE.sub("-", str(session_name or "pty")).strip("-")[:48] or "pty"
    unit = f"kore-pty-{safe_name}-{secrets.token_hex(3)}.scope"
    return [systemd_run, "--user", "--scope", "--quiet", "--unit", unit, "--", *argv]


def _trim_front_escape_safe(data: bytes, keep_bytes: int) -> bytes:
    """Trim bytes from the front while avoiding mid-UTF-8 or mid-escape cuts."""
    if len(data) <= keep_bytes:
        return data
    cut = len(data) - keep_bytes
    view = data[cut:]
    idx = 0
    n = len(view)
    # Skip leading UTF-8 continuation bytes (10xxxxxx).
    while idx < n and (view[idx] & 0xC0) == 0x80:
        idx += 1
    if idx >= n or view[idx] == 0x1B:
        return view[idx:]

    # Inspect up to 64 bytes BEFORE the cut to verify an unclosed ESC/CSI/OSC
    # sequence was actually split; never corrupt plain digit-prefixed ASCII (e.g. "12345ms").
    prefix_start = max(0, cut - 64)
    prefix = data[prefix_start:cut]
    esc_pos = prefix.rfind(0x1B)
    if esc_pos != -1:
        after_esc = prefix[esc_pos + 1 :]
        if len(after_esc) == 0:
            # Cut landed right after ESC (0x1B)
            if view[idx] == 0x5B:  # '[' -> CSI
                scan = idx + 1
                while scan < min(n, idx + 64) and not (0x40 <= view[scan] <= 0x7E):
                    if view[scan] == 0x1B:
                        return view[scan:]
                    scan += 1
                if scan < n and 0x40 <= view[scan] <= 0x7E:
                    return view[scan + 1 :]
            elif view[idx] == 0x5D:  # ']' -> OSC
                for scan in range(idx + 1, min(n, idx + 256)):
                    if view[scan] == 0x07:
                        return view[scan + 1 :]
                    if view[scan] == 0x1B and scan + 1 < n and view[scan + 1] == 0x5C:
                        return view[scan + 2 :]
        elif after_esc[0] == 0x5B:  # Inside CSI (\x1b[...)
            if not any(0x40 <= b <= 0x7E for b in after_esc[1:]):
                scan = idx
                while scan < min(n, idx + 64) and not (0x40 <= view[scan] <= 0x7E):
                    if view[scan] == 0x1B:
                        return view[scan:]
                    scan += 1
                if scan < n and 0x40 <= view[scan] <= 0x7E:
                    return view[scan + 1 :]
        elif after_esc[0] == 0x5D:  # Inside OSC (\x1b]...)
            if 0x07 not in after_esc[1:] and b"\x1b\\" not in after_esc[1:]:
                for scan in range(idx, min(n, idx + 256)):
                    if view[scan] == 0x07:
                        return view[scan + 1 :]
                    if view[scan] == 0x1B and scan + 1 < n and view[scan + 1] == 0x5C:
                        return view[scan + 2 :]
    return view[idx:]


def _write_file_atomic_0600(path: str, payload_bytes: bytes) -> None:
    """Atomically write *payload_bytes* to *path* with strict 0600 permissions."""
    parent = os.path.dirname(path)
    if parent:
        os.makedirs(parent, mode=0o700, exist_ok=True)
        try:
            os.chmod(parent, 0o700)
        except OSError:
            pass
    tmp = f"{path}.tmp.{os.getpid()}.{threading.get_ident()}"
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    try:
        with os.fdopen(fd, "wb") as fh:
            fh.write(payload_bytes)
        os.replace(tmp, path)
        try:
            os.chmod(path, 0o600)
        except OSError:
            pass
    except Exception:
        try:
            if os.path.exists(tmp):
                os.unlink(tmp)
        except OSError:
            pass
        raise


def _path_is_on_shared_mount(path: str, *, mounts_path: str = "/proc/mounts") -> bool:
    """Lexical /proc/mounts check without calling stat/realpath on potentially stalled GPFS/NFS."""
    target = os.path.abspath(os.path.expanduser(path))
    if not os.path.isfile(mounts_path):
        return False
    best_mp = ""
    best_fstype = ""
    try:
        with open(mounts_path, "r", encoding="utf-8", errors="replace") as fh:
            for line in fh:
                parts = line.split()
                if len(parts) < 3:
                    continue
                mp = _unescape_mount_field(parts[1])
                fstype = parts[2].strip().lower()
                if mp == "/":
                    matched = target.startswith("/")
                else:
                    mp_norm = mp.rstrip("/")
                    matched = target == mp_norm or target.startswith(mp_norm + "/")
                if matched and len(mp) >= len(best_mp):
                    best_mp = mp
                    best_fstype = fstype
    except OSError:
        return False
    if not best_fstype:
        return False
    if best_fstype in _SHARED_FSTYPES:
        return True
    return any(best_fstype.startswith(pfx) for pfx in _SHARED_PREFIXES)


class _CoalescingFileWriter:
    """Single background daemon thread that coalesces durable mirror writes off the selector loop."""

    def __init__(self) -> None:
        self._cond = threading.Condition()
        self._pending: dict[str, tuple[str, Any]] = {}
        self._stopped = False
        self._thread: threading.Thread | None = None
        self._in_flight = False
        self._gen = 0
        self._done_gen = 0

    def _ensure_started_locked(self) -> None:
        if self._thread is None and not self._stopped:
            self._thread = threading.Thread(
                target=self._run, daemon=True, name="kore-pty-state-writer"
            )
            self._thread.start()

    def submit_bytes(self, path: str, payload: bytes) -> None:
        with self._cond:
            if self._stopped:
                return
            self._pending[path] = ("bytes", payload)
            self._gen += 1
            self._ensure_started_locked()
            self._cond.notify_all()

    def submit_fn(self, key: str, fn: Callable[[], None]) -> None:
        with self._cond:
            if self._stopped:
                return
            self._pending[key] = ("fn", fn)
            self._gen += 1
            self._ensure_started_locked()
            self._cond.notify_all()

    def _run(self) -> None:
        while True:
            with self._cond:
                while not self._pending and not self._stopped:
                    self._cond.wait()
                if not self._pending and self._stopped:
                    return
                batch = list(self._pending.items())
                self._pending.clear()
                batch_gen = self._gen
                self._in_flight = True
            for key, (kind, val) in batch:
                try:
                    if kind == "bytes":
                        _write_file_atomic_0600(key, val)
                    else:
                        val()
                except Exception:  # noqa: BLE001
                    pass
            with self._cond:
                self._in_flight = False
                self._done_gen = max(self._done_gen, batch_gen)
                self._cond.notify_all()

    def flush(self, timeout: float = 2.0) -> bool:
        deadline = time.monotonic() + max(0.0, float(timeout))
        with self._cond:
            target = self._gen
            while self._done_gen < target or self._in_flight or self._pending:
                rem = deadline - time.monotonic()
                if rem <= 0:
                    return False
                self._cond.wait(timeout=rem)
            return True

    def stop(self, *, flush: bool = True, timeout: float = 2.0) -> None:
        if flush:
            self.flush(timeout=timeout)
        with self._cond:
            self._stopped = True
            self._cond.notify_all()
            th = self._thread
        if th is not None and th.is_alive():
            th.join(timeout=max(0.1, min(1.0, timeout)))


# ===================================================================== REX-04 EventRing & BlobStore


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


@dataclass
class _CompressedPage:
    """One zlib-compressed cold EventRing page."""

    first_seq: int
    last_seq: int
    raw_bytes: int
    compressed: bytes
    last_geom: tuple[int, int] | None = None

    @property
    def compressed_bytes(self) -> int:
        return len(self.compressed)


def _pack_page_events(events: list[_RingEvent]) -> bytes:
    buf = bytearray()
    for ev in events:
        if ev.kind == "output":
            kcode = _EV_KIND_OUTPUT
        elif ev.kind == "resize":
            kcode = _EV_KIND_RESIZE
        else:
            kcode = _EV_KIND_EXIT
        owner_b = (ev.owner.encode("utf-8", errors="replace") if ev.owner else b"")[:0xFFFF]
        data_b = ev.data if ev.kind == "output" else b""
        ev_code = 0 if ev.code is None else max(-2147483648, min(2147483647, int(ev.code)))
        buf += _PAGE_EV_HDR.pack(
            ev.seq,
            kcode,
            ev.ts,
            max(0, min(0xFFFF, ev.cols)),
            max(0, min(0xFFFF, ev.rows)),
            ev_code,
            len(owner_b),
            len(data_b),
        )
        if owner_b:
            buf += owner_b
        if data_b:
            buf += data_b
    return zlib.compress(bytes(buf), level=6)


def _unpack_page_events(compressed: bytes) -> list[_RingEvent]:
    raw = zlib.decompress(compressed)
    out: list[_RingEvent] = []
    pos = 0
    total = len(raw)
    hdr_size = _PAGE_EV_HDR.size
    while pos + hdr_size <= total:
        seq, kcode, ts, cols, rows, code, owner_len, data_len = _PAGE_EV_HDR.unpack_from(raw, pos)
        pos += hdr_size
        owner = raw[pos : pos + owner_len].decode("utf-8", errors="replace") if owner_len else ""
        pos += owner_len
        data = raw[pos : pos + data_len] if data_len else b""
        pos += data_len
        if kcode == _EV_KIND_OUTPUT:
            out.append(_RingEvent(seq=seq, kind="output", ts=ts, data=data))
        elif kcode == _EV_KIND_RESIZE:
            out.append(_RingEvent(seq=seq, kind="resize", ts=ts, cols=cols, rows=rows, owner=owner))
        else:
            out.append(_RingEvent(seq=seq, kind="exit", ts=ts, code=code))
    return out


class EventRing:
    """Bounded monotonic-sequence event ring with zlib-compressed cold pages (REX-04).

    Hot tail stays uncompressed for low-latency live reads; once hot bytes reach
    ``page_size`` (when ``max_bytes >= page_size``), older events seal into
    zlib-compressed cold pages. Eviction removes oldest cold pages first so
    in-memory footprint strictly obeys ``max_bytes``.
    """

    def __init__(
        self,
        max_bytes: int = DEFAULT_RING_MAX_BYTES,
        initial_cols: int = 120,
        initial_rows: int = 36,
        *,
        page_size: int = DEFAULT_PAGE_SIZE,
    ) -> None:
        self.max_bytes = max(4096, min(MAX_RING_BYTES, int(max_bytes)))
        self.page_size = max(4096, int(page_size))
        self.max_raw_bytes = max(self.max_bytes * 8, self.max_bytes)
        self.seq: int = 0
        self.base_seq: int = 0
        self.base_geom: tuple[int, int] = (int(initial_cols), int(initial_rows))
        self._pages: deque[_CompressedPage] = deque()
        self._entries: deque[_RingEvent] = deque()
        self._hot_bytes: int = 0
        self._cold_compressed_bytes: int = 0
        self._cold_raw_bytes: int = 0

    @property
    def buffered_bytes(self) -> int:
        """Actual in-memory bytes (hot tail + zlib-compressed cold pages)."""
        return self._hot_bytes + self._cold_compressed_bytes

    @property
    def raw_bytes(self) -> int:
        """Total logical uncompressed bytes retained across hot + cold pages."""
        return self._hot_bytes + self._cold_raw_bytes

    @property
    def compressed_bytes(self) -> int:
        return self._cold_compressed_bytes

    @property
    def page_count(self) -> int:
        return len(self._pages)

    @property
    def compression_ratio(self) -> float:
        raw = self.raw_bytes
        if raw <= 0:
            return 0.0
        return max(0.0, 1.0 - (self.buffered_bytes / float(raw)))

    def _seal_cold_page_if_needed(self) -> None:
        if self.max_bytes <= self.page_size:
            return
        while self._hot_bytes >= self.page_size and len(self._entries) > 1:
            batch: list[_RingEvent] = []
            batch_raw = 0
            last_geom: tuple[int, int] | None = None
            target = max(self.page_size // 2, self._hot_bytes - (self.page_size // 2))
            max_take = len(self._entries) - 1
            for idx in range(max_take):
                if batch_raw >= target:
                    break
                ev = self._entries[idx]
                cost = ev.byte_cost()
                batch_raw += cost
                if ev.kind == "resize":
                    last_geom = (ev.cols, ev.rows)
                batch.append(ev)
            if not batch:
                break
            # Pack BEFORE popping from self._entries so events are never lost on error.
            comp = _pack_page_events(batch)
            for _ in range(len(batch)):
                self._entries.popleft()
            self._hot_bytes -= batch_raw
            page = _CompressedPage(
                first_seq=batch[0].seq,
                last_seq=batch[-1].seq,
                raw_bytes=batch_raw,
                compressed=comp,
                last_geom=last_geom,
            )
            self._pages.append(page)
            self._cold_compressed_bytes += page.compressed_bytes
            self._cold_raw_bytes += page.raw_bytes

    def _append(self, entry: _RingEvent) -> _RingEvent:
        self._entries.append(entry)
        self._hot_bytes += entry.byte_cost()
        self._seal_cold_page_if_needed()
        self._enforce_cap()
        return entry

    def _enforce_cap(self) -> None:
        while self._pages and (
            self.buffered_bytes > self.max_bytes or self.raw_bytes > self.max_raw_bytes
        ):
            old_page = self._pages.popleft()
            self._cold_compressed_bytes -= old_page.compressed_bytes
            self._cold_raw_bytes -= old_page.raw_bytes
            self.base_seq = old_page.last_seq
            if old_page.last_geom is not None:
                self.base_geom = old_page.last_geom

        while len(self._entries) > 1 and self.buffered_bytes > self.max_bytes:
            old = self._entries.popleft()
            self._hot_bytes -= old.byte_cost()
            self.base_seq = old.seq
            if old.kind == "resize":
                self.base_geom = (old.cols, old.rows)

        if len(self._entries) == 1 and not self._pages and self._hot_bytes > self.max_bytes:
            only = self._entries[0]
            if only.kind == "output" and len(only.data) > self.max_bytes:
                trimmed = _trim_front_escape_safe(only.data, self.max_bytes)
                self._hot_bytes -= len(only.data) - len(trimmed)
                only.data = trimmed

    def advance_seq_floor(self, ckpt_ring_seq: int) -> None:
        """Advance monotonic sequence floor after crash/reload recovery so client since_seq never stalls."""
        prev = max(0, int(ckpt_ring_seq))
        if prev > self.base_seq:
            self.base_seq = prev
        if prev + 1 > self.seq:
            self.seq = prev + 1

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

    def events_since(
        self, since_seq: int, *, max_wire_bytes: int | None = None
    ) -> tuple[list[dict[str, Any]], bool]:
        """Return (wire_events, truncated) for buffered events with seq > since_seq.

        When *max_wire_bytes* is set, collects events tail-first so serialized JSON
        wire lines (accounting for base64 expansion) strictly stay within
        *max_wire_bytes*, setting ``truncated = True`` if older events were omitted.
        """
        since = max(0, int(since_seq))
        truncated = (self.base_seq > 0 and since < self.base_seq) or (since > self.seq)
        if max_wire_bytes is None:
            out: list[dict[str, Any]] = []
            for page in self._pages:
                if page.last_seq <= since:
                    continue
                for ev in _unpack_page_events(page.compressed):
                    if ev.seq > since:
                        out.append(ev.to_wire(replay=True))
            for ev in self._entries:
                if ev.seq > since:
                    out.append(ev.to_wire(replay=True))
            return out, truncated

        budget = max(4096, int(max_wire_bytes))
        used = 0
        rev_out: list[dict[str, Any]] = []
        capped = False

        def _try_push_tail(ev: _RingEvent) -> bool:
            nonlocal used, capped
            wire = ev.to_wire(replay=True)
            wire_len = len((json.dumps(wire, ensure_ascii=False) + "\n").encode("utf-8"))
            if used + wire_len <= budget:
                rev_out.append(wire)
                used += wire_len
                return True
            if not rev_out and ev.kind == "output" and ev.data:
                raw_cap = max(512, ((budget - 256) * 3) // 4)
                trimmed_data = _trim_front_escape_safe(ev.data, raw_cap)
                trimmed_ev = _RingEvent(seq=ev.seq, kind="output", ts=ev.ts, data=trimmed_data)
                wire2 = trimmed_ev.to_wire(replay=True)
                wire2_len = len((json.dumps(wire2, ensure_ascii=False) + "\n").encode("utf-8"))
                if wire2_len <= budget:
                    rev_out.append(wire2)
                    used += wire2_len
            capped = True
            return False

        for ev in reversed(self._entries):
            if ev.seq <= since:
                break
            if not _try_push_tail(ev):
                break

        if not capped and self._pages:
            for page in reversed(self._pages):
                if page.last_seq <= since:
                    break
                for ev in reversed(_unpack_page_events(page.compressed)):
                    if ev.seq <= since:
                        break
                    if not _try_push_tail(ev):
                        break
                if capped:
                    break

        rev_out.reverse()
        if capped:
            truncated = True
        return rev_out, truncated

    def _collect_trailing_bytes(self, cap: int) -> bytes:
        chunks: list[bytes] = []
        total = 0
        for ev in reversed(self._entries):
            if ev.kind != "output" or not ev.data:
                continue
            chunks.append(ev.data)
            total += len(ev.data)
            if total >= cap:
                break
        if total < cap and self._pages:
            for page in reversed(self._pages):
                evs = _unpack_page_events(page.compressed)
                for ev in reversed(evs):
                    if ev.kind != "output" or not ev.data:
                        continue
                    chunks.append(ev.data)
                    total += len(ev.data)
                    if total >= cap:
                        break
                if total >= cap:
                    break
        if not chunks:
            return b""
        chunks.reverse()
        raw = b"".join(chunks)
        if len(raw) > cap:
            raw = _trim_front_escape_safe(raw, cap)
        return raw

    def tail_text(
        self,
        *,
        lines: int = 120,
        ansi: bool = False,
        max_bytes: int = 262144,
    ) -> str:
        """Extract the trailing text lines from hot + compressed cold pages."""
        cap = max(4096, int(max_bytes or 262144))
        raw = self._collect_trailing_bytes(cap)
        if not raw:
            return ""
        text = raw.decode("utf-8", errors="replace").replace("\r\n", "\n")
        if not ansi:
            text = _ANSI_STRIP_RE.sub("", text)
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

    def format_slice(
        self,
        mode: str = "viewport",
        *,
        rows: int = 36,
        lines: int = 120,
        ansi: bool = False,
        max_bytes: int = 262144,
    ) -> str:
        """Local format slice avoiding full 64 MiB history scan for live-screen queries."""
        m = str(mode or "viewport").strip().lower()
        if m == "viewport":
            vp_lines = max(1, int(rows or 36))
            vp_cap = min(max_bytes, max(8192, vp_lines * 512))
            return self.tail_text(lines=vp_lines, ansi=ansi, max_bytes=vp_cap)
        if m == "full":
            return self.tail_text(lines=100000, ansi=ansi, max_bytes=max_bytes)
        return self.tail_text(lines=lines, ansi=ansi, max_bytes=max_bytes)

    def split_viewport_scrollback(
        self,
        rows: int,
        *,
        max_scrollback_bytes: int = 4 * 1024 * 1024,
    ) -> tuple[bytes, bytes]:
        """Split buffered output into ``(viewport_bytes, scrollback_bytes)`` on newline boundary."""
        total_raw = self._collect_trailing_bytes(max(8192, int(max_scrollback_bytes)))
        if not total_raw:
            return b"", b""
        want_lines = max(1, int(rows or 36))
        # Split strictly on LF (\n) so bare CR (\r) progress bars never create fake scrollback lines.
        raw_parts = total_raw.split(b"\n")
        parts = [p + b"\n" for p in raw_parts]
        if total_raw.endswith(b"\n"):
            parts.pop()
        else:
            parts[-1] = parts[-1][:-1]
        if len(parts) <= want_lines:
            return total_raw, b""
        return b"".join(parts[-want_lines:]), b"".join(parts[:-want_lines])

    def build_viewport_first_snapshot(
        self,
        cols: int,
        rows: int,
        *,
        cx: int = 0,
        cy: int = 0,
        mode_bits: int = 0,
        compress: bool = False,
        max_scrollback_bytes: int = 4 * 1024 * 1024,
        fmt: str = "wire",
    ) -> bytes:
        """Build a viewport-first binary snapshot (live viewport bytes BEFORE scrollback)."""
        viewport, scrollback = self.split_viewport_scrollback(
            rows, max_scrollback_bytes=max_scrollback_bytes
        )

        if fmt == "ghostsnp":
            return encode_ghostsnp(
                cols, rows, cx, cy, mode_bits, viewport, scrollback, compress=compress
            )
        return encode_snapshot(
            cols, rows, cx, cy, mode_bits, viewport, scrollback, compress=compress
        )


class BlobStore:
    """UTF-8 boundary-safe paginated blob store with automatic TTL eviction (REX-04)."""

    def __init__(self, *, default_ttl_s: float = DEFAULT_BLOB_TTL_S, max_blobs: int = 128) -> None:
        self.default_ttl_s = max(1.0, float(default_ttl_s))
        self.max_blobs = max(4, int(max_blobs))
        self._blobs: dict[str, tuple[bytes, float]] = {}

    def evict_expired(self, now: float | None = None) -> int:
        cur = time.time() if now is None else float(now)
        expired = [bid for bid, (_data, exp) in self._blobs.items() if exp <= cur]
        for bid in expired:
            self._blobs.pop(bid, None)
        return len(expired)

    def put(self, data: bytes, *, ttl_s: float | None = None, now: float | None = None) -> str:
        cur = time.time() if now is None else float(now)
        self.evict_expired(cur)
        while len(self._blobs) >= self.max_blobs:
            oldest = next(iter(self._blobs))
            self._blobs.pop(oldest, None)
        bid = f"blob_{secrets.token_hex(8)}"
        ttl = self.default_ttl_s if ttl_s is None else max(1.0, float(ttl_s))
        self._blobs[bid] = (bytes(data), cur + ttl)
        return bid

    def read(
        self,
        blob_id: str,
        offset: int = 0,
        max_bytes: int = 65536,
        *,
        now: float | None = None,
    ) -> dict[str, Any]:
        cur = time.time() if now is None else float(now)
        self.evict_expired(cur)
        entry = self._blobs.get(str(blob_id or ""))
        if entry is None:
            return {"ok": False, "error": f"blob {blob_id!r} not found or expired"}
        data, _exp = entry
        total = len(data)
        start = max(0, min(total, int(offset)))
        limit = max(4, int(max_bytes))
        end = min(total, start + limit)

        # UTF-8 boundary safety: never split a multi-byte UTF-8 sequence across chunks.
        if end < total:
            # Back up past any continuation bytes at the cut point.
            probe = end
            while probe > start and (data[probe] & 0xC0) == 0x80:
                probe -= 1
            if probe > start:
                end = probe
            else:
                # Start itself was mid-sequence or char > limit; advance to next char boundary (<=3 bytes).
                scan_limit = min(total, end + 3)
                while end < scan_limit and (data[end] & 0xC0) == 0x80:
                    end += 1

        chunk = data[start:end]
        return {
            "ok": True,
            "blob_id": blob_id,
            "offset": start,
            "next_offset": end,
            "total_bytes": total,
            "eof": end >= total,
            "data_b64": base64.b64encode(chunk).decode("ascii"),
            "text": chunk.decode("utf-8", errors="replace"),
        }


# ===================================================================== REX-05 Coalescer & VT Queue


class MetaEventCoalescer:
    """Rate-limits & coalesces per-session meta-events (bell, title, activity) to <=10/s."""

    def __init__(self, *, max_rate_hz: float = DEFAULT_META_EVENT_RATE_HZ) -> None:
        self.max_rate_hz = max(1.0, float(max_rate_hz))
        self.min_interval_s = 1.0 / self.max_rate_hz
        self._last_emit: dict[str, float] = {}
        self._pending: dict[str, dict[str, Any]] = {}
        self.coalesced_count: int = 0

    def push(
        self, kind: str, payload: dict[str, Any], *, now: float | None = None
    ) -> dict[str, Any] | None:
        cur = time.monotonic() if now is None else float(now)
        last = self._last_emit.get(kind)
        if last is None or (cur - last) >= self.min_interval_s:
            self._last_emit[kind] = cur
            self._pending.pop(kind, None)
            return payload
        if kind in self._pending:
            self.coalesced_count += 1
        self._pending[kind] = payload
        return None

    def cancel(self, kind: str) -> None:
        """Drop any pending coalesced event of *kind* (e.g. before immediate broadcast)."""
        self._pending.pop(kind, None)

    def flush_due(self, *, now: float | None = None) -> list[dict[str, Any]]:
        if not self._pending:
            return []
        cur = time.monotonic() if now is None else float(now)
        out: list[dict[str, Any]] = []
        for kind in list(self._pending.keys()):
            last = self._last_emit.get(kind, 0.0)
            if (cur - last) >= self.min_interval_s:
                out.append(self._pending.pop(kind))
                self._last_emit[kind] = cur
        return out


class BoundedVtReplyQueue:
    """Bounded VT query write-back queue (default 64 KiB) preventing query-flood OOM."""

    def __init__(self, *, max_bytes: int = DEFAULT_VT_REPLY_MAX_BYTES) -> None:
        self.max_bytes = max(1024, int(max_bytes))
        self._buf = bytearray()
        self.dropped_count: int = 0
        self.dropped_bytes: int = 0

    @property
    def buffered_bytes(self) -> int:
        return len(self._buf)

    def enqueue(self, data: bytes) -> bool:
        if not data:
            return True
        if len(self._buf) + len(data) > self.max_bytes:
            self.dropped_count += 1
            self.dropped_bytes += len(data)
            return False
        self._buf += data
        return True

    def drain(self, limit: int | None = None) -> bytes:
        if not self._buf:
            return b""
        if limit is None or limit >= len(self._buf):
            out = bytes(self._buf)
            self._buf.clear()
            return out
        out = bytes(self._buf[:limit])
        del self._buf[:limit]
        return out


# ===================================================================== REX-08 BlockOwnershipQueue


@dataclass
class _OwnerEntry:
    client_id: str
    mode: str  # "take" | "request"
    cols: int
    rows: int
    pixel_w: int = 0
    pixel_h: int = 0
    updated_at: float = 0.0


@dataclass
class _ReclaimSlot:
    entry: _OwnerEntry
    expires_at: float


class BlockOwnershipQueue:
    """Per-Block priority geometry ownership queue (REX-08).

    - ``take``: immediately preempts head of queue and clears any pending reclaim slot.
    - ``request``: takes head only when unowned (or reclaiming own grace slot), else
      enqueues behind all ``take`` entries so passive devices never shrink the owner.
    - ``disown``: voluntarily releases ownership and hands off to the next client.
    - ``on_disconnect``: hands off immediately while holding a 60s reclaim slot so
      transient disconnects automatically restore ownership if nobody preempts with ``take``.
    """

    def __init__(self, *, grace_s: float = DEFAULT_OWNERSHIP_GRACE_S) -> None:
        self.grace_s = max(1.0, float(grace_s))
        self._queue: list[_OwnerEntry] = []
        self._reclaim: _ReclaimSlot | None = None

    @property
    def owner(self) -> _OwnerEntry | None:
        return self._queue[0] if self._queue else None

    @property
    def owner_client_id(self) -> str:
        return self._queue[0].client_id if self._queue else ""

    @property
    def queue_ids(self) -> list[str]:
        return [e.client_id for e in self._queue]

    def expire(self, now: float | None = None) -> None:
        cur = time.time() if now is None else float(now)
        if self._reclaim is not None and cur >= self._reclaim.expires_at:
            self._reclaim = None

    def take(
        self,
        client_id: str,
        cols: int,
        rows: int,
        *,
        pixel_w: int = 0,
        pixel_h: int = 0,
        now: float | None = None,
    ) -> dict[str, Any]:
        cur = time.time() if now is None else float(now)
        self.expire(cur)
        self._queue = [e for e in self._queue if e.client_id != client_id]
        # Explicit take preempts any disconnected previous owner's reclaim slot.
        self._reclaim = None
        entry = _OwnerEntry(
            client_id=client_id,
            mode="take",
            cols=int(cols),
            rows=int(rows),
            pixel_w=int(pixel_w),
            pixel_h=int(pixel_h),
            updated_at=cur,
        )
        self._queue.insert(0, entry)
        return self.snapshot(geometry_applied=True)

    def request(
        self,
        client_id: str,
        cols: int,
        rows: int,
        *,
        pixel_w: int = 0,
        pixel_h: int = 0,
        now: float | None = None,
    ) -> dict[str, Any]:
        cur = time.time() if now is None else float(now)
        self.expire(cur)

        # If this client holds an active reclaim slot, restore it to head!
        if self._reclaim is not None and self._reclaim.entry.client_id == client_id:
            self._reclaim = None
            self._queue = [e for e in self._queue if e.client_id != client_id]
            entry = _OwnerEntry(
                client_id=client_id,
                mode="take",
                cols=int(cols),
                rows=int(rows),
                pixel_w=int(pixel_w),
                pixel_h=int(pixel_h),
                updated_at=cur,
            )
            self._queue.insert(0, entry)
            return self.snapshot(geometry_applied=True)

        # Update existing entry in place
        for idx, e in enumerate(self._queue):
            if e.client_id == client_id:
                e.cols = int(cols)
                e.rows = int(rows)
                e.pixel_w = int(pixel_w)
                e.pixel_h = int(pixel_h)
                e.updated_at = cur
                return self.snapshot(geometry_applied=(idx == 0))

        entry = _OwnerEntry(
            client_id=client_id,
            mode="request",
            cols=int(cols),
            rows=int(rows),
            pixel_w=int(pixel_w),
            pixel_h=int(pixel_h),
            updated_at=cur,
        )
        if not self._queue:
            self._queue.append(entry)
            return self.snapshot(geometry_applied=True)

        # Place behind all "take" entries
        insert_at = 0
        while insert_at < len(self._queue) and self._queue[insert_at].mode == "take":
            insert_at += 1
        # Keep existing head (even if it was an earlier "request") at index 0
        if insert_at == 0:
            insert_at = len(self._queue)
        self._queue.insert(insert_at, entry)
        return self.snapshot(geometry_applied=False)

    def disown(self, client_id: str, *, now: float | None = None) -> dict[str, Any]:
        cur = time.time() if now is None else float(now)
        self.expire(cur)
        was_head = bool(self._queue and self._queue[0].client_id == client_id)
        self._queue = [e for e in self._queue if e.client_id != client_id]
        if self._reclaim is not None and self._reclaim.entry.client_id == client_id:
            self._reclaim = None
        return self.snapshot(geometry_applied=was_head and bool(self._queue))

    def on_disconnect(
        self, client_id: str, *, grace_s: float | None = None, now: float | None = None
    ) -> dict[str, Any]:
        cur = time.time() if now is None else float(now)
        self.expire(cur)
        g = self.grace_s if grace_s is None else max(0.0, float(grace_s))
        if not self._queue:
            return self.snapshot(geometry_applied=False)
        if self._queue[0].client_id == client_id:
            departed = self._queue.pop(0)
            if g > 0:
                self._reclaim = _ReclaimSlot(entry=departed, expires_at=cur + g)
            return self.snapshot(geometry_applied=bool(self._queue))
        self._queue = [e for e in self._queue if e.client_id != client_id]
        return self.snapshot(geometry_applied=False)

    def on_reconnect(self, client_id: str, *, now: float | None = None) -> dict[str, Any]:
        cur = time.time() if now is None else float(now)
        self.expire(cur)
        if self._reclaim is not None and self._reclaim.entry.client_id == client_id:
            entry = self._reclaim.entry
            entry.updated_at = cur
            self._reclaim = None
            self._queue = [e for e in self._queue if e.client_id != client_id]
            self._queue.insert(0, entry)
            return self.snapshot(geometry_applied=True, reclaimed=True)
        return self.snapshot(geometry_applied=False, reclaimed=False)

    def snapshot(
        self, *, geometry_applied: bool = False, reclaimed: bool = False
    ) -> dict[str, Any]:
        head = self.owner
        return {
            "owner_client_id": head.client_id if head else "",
            "queue": self.queue_ids,
            "cols": head.cols if head else 0,
            "rows": head.rows if head else 0,
            "pixel_w": head.pixel_w if head else 0,
            "pixel_h": head.pixel_h if head else 0,
            "geometry_applied": bool(geometry_applied),
            "reclaimed": bool(reclaimed),
            "reclaim_pending": self._reclaim.entry.client_id if self._reclaim else "",
        }


# ===================================================================== REX-11 Kitty Graphics Rewriter


def _get_kitty_executor() -> ThreadPoolExecutor:
    global _KITTY_EXECUTOR
    with _KITTY_EXECUTOR_LOCK:
        if _KITTY_EXECUTOR is None:
            _KITTY_EXECUTOR = ThreadPoolExecutor(
                max_workers=2, thread_name_prefix="kore-kitty"
            )
        return _KITTY_EXECUTOR


def _default_kitty_allowed_roots(*, mounts_path: str = "/proc/mounts") -> tuple[str, ...]:
    """Return safe temp/image directories allowed for Kitty ``t=f`` reads."""
    candidates: list[str] = ["/tmp", tempfile.gettempdir()]
    tmpdir = os.environ.get("TMPDIR", "").strip()
    if tmpdir:
        candidates.append(tmpdir)
    home = os.path.expanduser("~")
    xdg_cache = os.environ.get("XDG_CACHE_HOME", "").strip() or os.path.join(home, ".cache")
    xdg_pics = os.environ.get("XDG_PICTURES_DIR", "").strip() or os.path.join(home, "Pictures")
    candidates.extend([xdg_cache, xdg_pics])
    seen: list[str] = []
    for raw in candidates:
        if not raw:
            continue
        abs_raw = os.path.abspath(raw)
        if _path_is_on_shared_mount(abs_raw, mounts_path=mounts_path):
            p = abs_raw
        else:
            p = os.path.realpath(abs_raw) if os.path.exists(abs_raw) else abs_raw
        if p == "/":
            continue
        if p not in seen:
            seen.append(p)
    return tuple(seen)


def _kitty_path_is_forbidden(path: str) -> bool:
    """Return True if *path* hits a secret dir/file, runtime dir, system pseudo-FS, or KORE_FS_DENY."""
    if not path or "\x00" in path:
        return True
    norm = os.path.normpath(path)
    for pfx in _KITTY_FORBIDDEN_PREFIXES:
        if norm == pfx or norm.startswith(pfx + "/"):
            return True
    parts = [p for p in norm.split("/") if p]
    if any(p in _KITTY_FORBIDDEN_COMPONENTS for p in parts):
        return True
    if parts and parts[-1].lower().endswith("token"):
        return True

    def _matches_denied(raw_entry: str, *, fail_closed_relative: bool = False) -> bool:
        expanded = os.path.expanduser(raw_entry)
        if not os.path.isabs(expanded):
            if fail_closed_relative:
                return True
            expanded = os.path.abspath(expanded)
        abs_e = os.path.normpath(expanded)
        if norm == abs_e or norm.startswith(abs_e.rstrip("/") + "/"):
            return True
        if not _path_is_on_shared_mount(abs_e) and os.path.exists(abs_e):
            real_e = os.path.normpath(os.path.realpath(abs_e))
            if norm == real_e or norm.startswith(real_e.rstrip("/") + "/"):
                return True
        return False

    # Always forbid KORE_RUNTIME_DIR (and default runtime dir) even though they live under /tmp.
    for rt_cand in (
        os.environ.get("KORE_RUNTIME_DIR", "").strip(),
        _default_kore_runtime_dir(),
    ):
        if rt_cand and _matches_denied(rt_cand):
            return True

    # Always forbid explicit WB_TOKEN_FILE / KORE_WB_TOKEN_FILE targets.
    for tok_env in ("WB_TOKEN_FILE", "KORE_WB_TOKEN_FILE"):
        tok_file = os.environ.get(tok_env, "").strip()
        if tok_file and _matches_denied(tok_file):
            return True

    deny_env = os.environ.get("KORE_FS_DENY", "").strip()
    if deny_env:
        for entry in deny_env.split(":"):
            e = entry.strip()
            if not e:
                continue
            # Fail closed on non-absolute KORE_FS_DENY entries so misconfiguration never fails open.
            if _matches_denied(e, fail_closed_relative=True):
                return True
    return False


def _has_image_magic(data: bytes) -> bool:
    """Verify known image magic bytes (PNG, JPEG, GIF, WebP, BMP)."""
    if len(data) < 4:
        return False
    if data.startswith(b"\x89PNG\r\n\x1a\n"):
        return True
    if data.startswith(b"\xff\xd8\xff"):
        return True
    if data.startswith((b"GIF87a", b"GIF89a")):
        return True
    if len(data) >= 12 and data[:4] == b"RIFF" and data[8:12] == b"WEBP":
        return True
    if data.startswith(b"BM") and len(data) >= 14:
        return True
    return False


def _is_valid_kitty_image_payload(
    raw_img: bytes,
    params: dict[str, str],
    max_bytes: int,
    *,
    is_shm: bool = False,
) -> bool:
    """Validate read bytes: t=f strictly requires image magic; t=s also allows exact raw pixel buffers."""
    if not raw_img or len(raw_img) > max_bytes:
        return False
    fmt = params.get("f", "").strip()
    if fmt == "100":
        return raw_img.startswith(b"\x89PNG\r\n\x1a\n")
    if not is_shm:
        # Security: disallow raw f=24/f=32 byte slicing on general /tmp files via t=f!
        return _has_image_magic(raw_img)
    if fmt in ("24", "32"):
        if _has_image_magic(raw_img):
            return True
        if params.get("o", "").strip() == "z":
            return False
        s_raw = params.get("s", "").strip()
        v_raw = params.get("v", "").strip()
        if not (s_raw.isdigit() and v_raw.isdigit()):
            return False
        w, h = int(s_raw), int(v_raw)
        if not (1 <= w <= 16384 and 1 <= h <= 16384):
            return False
        bpp = 3 if fmt == "24" else 4
        expected = w * h * bpp
        return 0 < expected <= max_bytes and len(raw_img) == expected
    return _has_image_magic(raw_img)


class KittyGraphicsRewriter:
    """Streaming Kitty graphics ``t=f`` / ``t=s`` -> inline zlib ``t=d`` rewriter (REX-11).

    Security hardened:
    - Restricts ``t=f`` strictly to safe temp/image directories (``/tmp``, ``$TMPDIR``,
      user cache/pictures, or explicit ``allowed_roots``) and rejects secret/system
      directories (``.ssh``, ``.aws``, ``.kore``, ``/proc``, ``/etc``, ``/sys``,
      ``KORE_FS_DENY``).
    - Opens the original path with ``O_RDONLY | O_NOFOLLOW`` BEFORE any stat/realpath
      check, then verifies the opened fd's canonical path via ``/proc/self/fd/<fd>``
      (eliminating symlink & intermediate-directory TOCTOU bypasses).
    - Validates image magic bytes (PNG/JPEG/GIF/WebP/BMP) or exact raw pixel buffer
      dimensions (``f=24``/``f=32`` with matching ``s*v*bpp``), capped at 8 MiB.
    - Runs file read + zlib compression on a bounded worker thread so disk I/O never
      blocks ``PtyDaemon``'s single-threaded selector loop.
    """

    def __init__(
        self,
        *,
        max_raw_bytes: int = DEFAULT_KITTY_MAX_RAW_BYTES,
        shm_root: str = "/dev/shm",
        chunk_b64_size: int = 4096,
        allowed_roots: tuple[str, ...] | list[str] | None = None,
        executor: ThreadPoolExecutor | None = None,
        on_async_result: Callable[[bytes], None] | None = None,
        io_timeout_s: float = 2.0,
        max_pending_jobs: int = MAX_PENDING_KITTY_JOBS,
    ) -> None:
        self.max_raw_bytes = max(1024, min(DEFAULT_KITTY_MAX_RAW_BYTES, int(max_raw_bytes)))
        self.shm_root = os.path.realpath(shm_root) if os.path.exists(shm_root) else os.path.abspath(shm_root)
        self.chunk_b64_size = max(256, int(chunk_b64_size))
        if allowed_roots is not None:
            self.allowed_roots: tuple[str, ...] = tuple(
                os.path.realpath(r) if os.path.exists(r) else os.path.abspath(r)
                for r in allowed_roots
                if r
            )
        else:
            self.allowed_roots = _default_kitty_allowed_roots()
        self._executor = executor
        self._on_async_result = on_async_result
        self.io_timeout_s = max(0.1, float(io_timeout_s))
        self.max_pending_jobs = max(1, int(max_pending_jobs))
        self._jobs_lock = threading.Lock()
        self._pending_jobs: int = 0
        self.rewritten_count: int = 0
        self.rejected_count: int = 0
        self._buf = bytearray()
        self._in_kitty = False

    def feed(self, data: bytes) -> bytes:
        """Process PTY output bytes, rewriting Kitty ``t=f``/``t=s`` sequences inline."""
        if not data:
            return b""
        # Zero-overhead fast path when idle and no ESC _ G marker starts in chunk.
        if not self._in_kitty and not self._buf:
            if b"\x1b_G" not in data and not data.endswith((b"\x1b", b"\x1b_")):
                return data

        self._buf += data
        out = bytearray()
        buf = self._buf
        pos = 0
        n = len(buf)

        while pos < n:
            if not self._in_kitty:
                idx = buf.find(b"\x1b_G", pos)
                if idx < 0:
                    # Preserve trailing 1-2 bytes if they could start \x1b_G across chunks.
                    keep = 0
                    if buf.endswith(b"\x1b_"):
                        keep = 2
                    elif buf.endswith(b"\x1b"):
                        keep = 1
                    emit_end = n - keep
                    if emit_end > pos:
                        out += buf[pos:emit_end]
                    del buf[:emit_end]
                    return bytes(out)
                if idx > pos:
                    out += buf[pos:idx]
                pos = idx
                self._in_kitty = True

            # Inside \x1b_G ... look for ST (\x1b\\)
            st = buf.find(b"\x1b\\", pos + 3)
            if st < 0:
                # Guard against unbounded non-terminated APC
                if n - pos > 65536:
                    out += buf[pos:n]
                    buf.clear()
                    self._in_kitty = False
                    return bytes(out)
                if pos > 0:
                    del buf[:pos]
                return bytes(out)

            seq = bytes(buf[pos : st + 2])
            out += self._rewrite_sequence(seq)
            pos = st + 2
            self._in_kitty = False

        buf.clear()
        return bytes(out)

    def _rewrite_sequence(self, seq: bytes) -> bytes:
        # seq is \x1b_G<body...>\x1b\
        inner = seq[3:-2]
        semi = inner.find(b";")
        if semi < 0:
            return seq
        raw_params = inner[:semi].decode("ascii", errors="ignore")
        raw_payload = inner[semi + 1 :]

        params: dict[str, str] = {}
        order: list[str] = []
        for item in raw_params.split(","):
            if "=" not in item:
                continue
            k, v = item.split("=", 1)
            if k not in params:
                order.append(k)
            params[k] = v

        tx = params.get("t", "d")
        if tx not in ("f", "s"):
            return seq

        # Decode target path / shm name
        try:
            target = base64.b64decode(raw_payload, validate=False).decode("utf-8")
        except Exception:  # noqa: BLE001
            self.rejected_count += 1
            return b""
        if not target or "\x00" in target:
            self.rejected_count += 1
            return b""

        is_shm = tx == "s"
        if is_shm:
            # POSIX shm object name -> strictly single filename inside shm_root (NO realpath before open!)
            name = target.lstrip("/")
            if not name or "/" in name or "\\" in name or name in (".", ".."):
                self.rejected_count += 1
                return b""
            raw_open_path = os.path.join(self.shm_root, name)
        else:
            if not os.path.isabs(target) or "\\" in target:
                self.rejected_count += 1
                return b""
            # Reject explicit traversal segments and forbidden prefixes/components before touching disk
            if ".." in target.split("/") or _kitty_path_is_forbidden(target):
                self.rejected_count += 1
                return b""
            raw_open_path = target

        executor = self._executor or _get_kitty_executor()
        if self._on_async_result is not None:
            with self._jobs_lock:
                if self._pending_jobs >= self.max_pending_jobs:
                    self.rejected_count += 1
                    return b""
                self._pending_jobs += 1

            def _run_async() -> None:
                try:
                    rebuilt = self._read_and_encode_worker(
                        raw_open_path, params, order, is_shm=is_shm
                    )
                    if rebuilt:
                        self.rewritten_count += 1
                        assert self._on_async_result is not None
                        self._on_async_result(rebuilt)
                    else:
                        self.rejected_count += 1
                finally:
                    with self._jobs_lock:
                        self._pending_jobs = max(0, self._pending_jobs - 1)

            try:
                executor.submit(_run_async)
            except RuntimeError:
                with self._jobs_lock:
                    self._pending_jobs = max(0, self._pending_jobs - 1)
                self.rejected_count += 1
            return b""

        # Synchronous caller (e.g. standalone/unit tests): still execute I/O+zlib on bounded worker thread
        try:
            fut = executor.submit(
                self._read_and_encode_worker, raw_open_path, params, order, is_shm=is_shm
            )
            rebuilt = fut.result(timeout=self.io_timeout_s)
        except (FuturesTimeoutError, RuntimeError):
            self.rejected_count += 1
            return b""

        if not rebuilt:
            self.rejected_count += 1
            return b""
        self.rewritten_count += 1
        return rebuilt

    def _read_and_encode_worker(
        self,
        raw_open_path: str,
        params: dict[str, str],
        order: list[str],
        *,
        is_shm: bool,
    ) -> bytes | None:
        raw_img = self._safe_read_bounded(raw_open_path, params, is_shm=is_shm)
        if raw_img is None:
            return None
        if not _is_valid_kitty_image_payload(raw_img, params, self.max_raw_bytes, is_shm=is_shm):
            return None

        compressed = zlib.compress(raw_img, level=6)
        b64_data = base64.b64encode(compressed)

        # Rebuild control params: switch t -> d, set o=z, drop S/O offsets already applied
        new_pairs: list[str] = []
        for k in order:
            if k in ("t", "o", "S", "O", "m"):
                continue
            new_pairs.append(f"{k}={params[k]}")
        new_pairs.append("t=d")
        new_pairs.append("o=z")
        head_ctrl = ",".join(new_pairs).encode("ascii")

        chunks = [
            b64_data[i : i + self.chunk_b64_size]
            for i in range(0, max(1, len(b64_data)), self.chunk_b64_size)
        ]
        rebuilt = bytearray()
        last_idx = len(chunks) - 1
        for idx, ch in enumerate(chunks):
            more = b"1" if idx < last_idx else b"0"
            if idx == 0:
                rebuilt += b"\x1b_G" + head_ctrl + b",m=" + more + b";" + ch + b"\x1b\\"
            else:
                rebuilt += b"\x1b_Gm=" + more + b";" + ch + b"\x1b\\"
        # Cap rewritten inline Kitty payload so double-base64 wire framing never overflows
        # DEFAULT_STREAM_OUTBUF_MAX (8 MiB) and disconnects healthy attached clients.
        if len(rebuilt) > DEFAULT_ATTACH_REPLAY_MAX_BYTES:
            return None
        return bytes(rebuilt)

    def _fd_path_allowed(self, fd: int, raw_open_path: str, st: os.stat_result, *, is_shm: bool) -> bool:
        if st.st_nlink == 0:
            return False
        fd_path = ""
        try:
            fd_path = os.readlink(f"/proc/self/fd/{fd}")
        except OSError:
            # Non-Linux fallback: verify lstat matches opened inode and is not a symlink
            try:
                lst = os.lstat(raw_open_path)
            except OSError:
                return False
            if stat.S_ISLNK(lst.st_mode) or lst.st_ino != st.st_ino or lst.st_dev != st.st_dev:
                return False
            fd_path = os.path.realpath(raw_open_path)

        if not fd_path or "\x00" in fd_path:
            return False
        if fd_path.endswith(" (deleted)"):
            fd_path = fd_path[: -len(" (deleted)")]
        if _kitty_path_is_forbidden(fd_path):
            return False
        if is_shm:
            root = self.shm_root.rstrip("/") + "/"
            return fd_path.startswith(root)
        for root in self.allowed_roots:
            pfx = root.rstrip("/") + "/"
            if fd_path.startswith(pfx):
                return True
        return False

    def _safe_read_bounded(
        self, raw_open_path: str, params: dict[str, str], *, is_shm: bool = False
    ) -> bytes | None:
        # CRITICAL: Open with O_RDONLY | O_NOFOLLOW FIRST before any stat/realpath check!
        flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
        try:
            fd = os.open(raw_open_path, flags)
        except OSError:
            return None
        try:
            st = os.fstat(fd)
            if not stat.S_ISREG(st.st_mode):
                return None
            if not self._fd_path_allowed(fd, raw_open_path, st, is_shm=is_shm):
                return None
            if st.st_size > self.max_raw_bytes:
                return None
            offset = 0
            if "O" in params and params["O"].isdigit():
                offset = int(params["O"])
            want_size: int | None = None
            if "S" in params and params["S"].isdigit():
                want_size = int(params["S"])
            if want_size is not None and want_size > self.max_raw_bytes:
                return None
            if offset > 0:
                os.lseek(fd, offset, os.SEEK_SET)
            buf = bytearray()
            cap = self.max_raw_bytes if want_size is None else min(want_size, self.max_raw_bytes)
            while True:
                to_read = min(65536, (cap - len(buf)) + 1)
                if to_read <= 0:
                    return None
                part = os.read(fd, to_read)
                if not part:
                    break
                buf += part
                if len(buf) > cap:
                    # Oversized file / bomb protection
                    return None
            return bytes(buf)
        except OSError:
            return None
        finally:
            try:
                os.close(fd)
            except OSError:
                pass


# ===================================================================== PtyDaemon internals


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
        self.backpressured_since: float | None = None


class _PtySession:
    """One live, dormant, undoable, or recently exited PTY session managed by PtyDaemon."""

    def __init__(
        self,
        *,
        name: str,
        entity_id: str,
        block_id: str,
        block_type: str,
        provider: AgentProvider,
        cwd: str,
        resolved_cwd: str,
        cols: int,
        rows: int,
        pixel_w: int,
        pixel_h: int,
        role: str,
        default_view: SessionView,
        node_ip: str,
        command: list[str],
        ring_max_bytes: int,
        resize_lease_ttl: float,
        osc7577_token: str,
        transport: PtyTransport | None = None,
        proc: subprocess.Popen | None = None,
        master_fd: int | None = None,
        status: str = "running",
        pid: int = 0,
        pgid: int = 0,
        pid_start_ticks: int = 0,
        shim_sock: str = "",
        shim_pid: int = 0,
        byte_seq: int = 0,
        label: str = "",
        title: str = "",
        live_cwd: str = "",
        fg_process: str = "",
        detected_provider: str = "",
        provider_session_id: str = "",
        transcript_path: str = "",
        binding_confidence: str = "",
        first_prompt: str = "",
        generated_title: str = "",
        title_source: str = "",
        resume_binary: str = "",
        resume_argv: list[str] | None = None,
        ephemeral: bool = False,
        systemd_scoped: bool = False,
        kitty_rewriter: KittyGraphicsRewriter | None = None,
    ) -> None:
        self.id = name
        self.name = name
        self.entity_id = entity_id
        self.block_id = block_id
        self.block_type = block_type or "terminal"
        self.label = label or name
        self.provider: AgentProvider = provider
        self.cwd = cwd
        self.resolved_cwd = resolved_cwd
        self.cols = int(cols)
        self.rows = int(rows)
        self.pixel_w = int(pixel_w) if int(pixel_w) > 0 else int(cols) * DEFAULT_CELL_WIDTH_PX
        self.pixel_h = int(pixel_h) if int(pixel_h) > 0 else int(rows) * DEFAULT_CELL_HEIGHT_PX
        self.role = role
        self.default_view: SessionView = default_view
        self.node_ip = node_ip
        self.command = list(command)

        if transport is None and proc is not None and master_fd is not None:
            transport = DirectPtyTransport(master_fd, proc)
        self.transport: PtyTransport | None = transport
        self.proc: subprocess.Popen | None = (
            proc if proc is not None else getattr(transport, "proc", None)
        )
        if transport is not None:
            self.pid: int = int(transport.pid or pid)
            self.pgid: int = int(transport.pgid or self.pid or pgid)
            self.pid_start_ticks: int = int(
                transport.pid_start_ticks or pid_start_ticks or (read_pid_start_ticks(self.pid) if self.pid > 0 else 0)
            )
            self.master_fd: int | None = transport.io_fd
            self.shim_sock: str = str(transport.shim_sock or shim_sock)
            self.shim_pid: int = int(transport.shim_pid or shim_pid)
            self.byte_seq: int = max(int(byte_seq), int(transport.byte_seq))
        elif proc is not None:
            self.pid = int(proc.pid)
            self.pgid = int(proc.pid)
            self.pid_start_ticks = read_pid_start_ticks(proc.pid)
            self.master_fd = master_fd
            self.shim_sock = str(shim_sock)
            self.shim_pid = int(shim_pid)
            self.byte_seq = int(byte_seq)
        else:
            self.pid = int(pid)
            self.pgid = int(pgid)
            self.pid_start_ticks = int(pid_start_ticks)
            self.master_fd = master_fd
            self.shim_sock = str(shim_sock)
            self.shim_pid = int(shim_pid)
            self.byte_seq = int(byte_seq)

        self.created_at = time.time()
        self.status: str = str(status or "running")  # "running" | "dormant" | "undoable" | "exited"
        self.exit_code: int | None = None
        self._reaped: bool = self.status == "exited"
        self.ring = EventRing(max_bytes=ring_max_bytes, initial_cols=cols, initial_rows=rows)
        self.write_buf = bytearray()
        self.pending_writes: deque[tuple[float, bytes]] = deque()
        self.vt_reply_queue = BoundedVtReplyQueue(max_bytes=DEFAULT_VT_REPLY_MAX_BYTES)
        self.subscribers: list[_ClientConn] = []
        self.resize_owner: str = ""
        self.resize_owner_ts: float = 0.0
        self.resize_lease_ttl: float = float(resize_lease_ttl)
        self.ownership = BlockOwnershipQueue(grace_s=DEFAULT_OWNERSHIP_GRACE_S)

        # SessionBinder / Provider resume persistence
        self.detected_provider: str = str(detected_provider or "")
        self.provider_session_id: str = str(provider_session_id or "")
        self.transcript_path: str = str(transcript_path or "")
        self.binding_confidence: str = str(binding_confidence or "")
        self.first_prompt: str = str(first_prompt or "")
        self.generated_title: str = str(generated_title or "")
        self.title_source: str = str(title_source or "")
        self.resume_binary: str = str(resume_binary or "")
        self.resume_argv: list[str] = list(resume_argv) if resume_argv else []
        self.ephemeral: bool = bool(ephemeral)
        self.systemd_scoped: bool = bool(systemd_scoped)

        # REX-02 & REX-03 protocol trackers + authoritative VtEngine & OSC 7
        self.osc7501 = Osc7501Tracker()
        self.osc7577_token = osc7577_token
        self.osc7577 = Osc7577Tracker(token=osc7577_token)
        self.osc7 = Osc7Tracker()
        self.vt: VtEngine = create_vt_engine(cols=self.cols, rows=self.rows)

        # Live PTY foreground / CWD introspection state
        eff_live_cwd = str(live_cwd or resolved_cwd or cwd)
        self.root_pid: int = self.pid
        self.live_cwd: str = eff_live_cwd
        self.fg_pid: int = self.pid
        self.fg_pgid: int = self.pgid
        self.fg_process: str = str(fg_process) if fg_process else _normalize_fg_process("", list(command))
        self.fg_cmdline: list[str] = list(command)
        self.fg_start_ticks: int = self.pid_start_ticks
        self.descendants: list[dict[str, Any]] = []
        self.osc7_cwd: str = ""
        self.osc7_host: str = ""
        self.osc7_is_local: bool = True
        self._last_proc_cwd: str = eff_live_cwd
        self._last_proc_cwd_mono: float = time.monotonic()
        self._last_fg_probe_mono: float = 0.0

        # REX-05 scheduling, backpressure & meta coalescing
        self.last_io_mono: float = time.monotonic()
        self.quiet: bool = self.status == "dormant"
        self.backpressured: bool = False
        self.meta_coalescer = MetaEventCoalescer(max_rate_hz=DEFAULT_META_EVENT_RATE_HZ)
        self.title: str = str(title or "")

        # VtStore checkpoint tracking
        self._vt_dirty: bool = False
        self._last_vt_checkpoint_mono: float = time.monotonic()

        # REX-09 undo-close hold state
        self.undo_id: str = ""
        self.closed_at: float = 0.0
        self.undo_expires_at: float = 0.0
        self.undoable_for_secs: int = 0

        # REX-11 Kitty inline rewriter
        self.kitty_rewriter = (
            kitty_rewriter if kitty_rewriter is not None else KittyGraphicsRewriter()
        )

    @property
    def bound_session_id(self) -> str:
        return self.provider_session_id

    @bound_session_id.setter
    def bound_session_id(self, value: str) -> None:
        self.provider_session_id = str(value or "")

    @property
    def bound_transcript_path(self) -> str:
        return self.transcript_path

    @bound_transcript_path.setter
    def bound_transcript_path(self, value: str) -> None:
        self.transcript_path = str(value or "")

    def is_process_alive(self) -> bool:
        if self.status == "dormant" or self.pid <= 0:
            return False
        if self.proc is not None:
            return self.proc.poll() is None
        if self.transport is not None and self.transport.poll_exit() is not None:
            return False
        return is_same_process(self.pid, self.pid_start_ticks)

    def active_resize_owner(self, now: float | None = None) -> str:
        cur = time.time() if now is None else now
        self.ownership.expire(cur)
        if self.ownership.owner_client_id:
            return self.ownership.owner_client_id
        if not self.resize_owner:
            return ""
        if cur - self.resize_owner_ts >= self.resize_lease_ttl:
            self.resize_owner = ""
            self.resize_owner_ts = 0.0
            return ""
        return self.resize_owner

    def to_undoable_dict(self) -> dict[str, Any]:
        return {
            "undo_id": self.undo_id,
            "node_ip": self.node_ip,
            "name": self.name,
            "entity_id": self.entity_id,
            "label": self.label,
            "provider": self.provider,
            "cwd": self.resolved_cwd or self.cwd,
            "closed_at": self.closed_at,
            "expires_at": self.undo_expires_at,
            "undoable_for_secs": self.undoable_for_secs,
        }

    def to_meta_dict(self) -> dict[str, Any]:
        highest = self.osc7501.highest_priority()
        cx, cy = self.vt.cursor
        return {
            "id": self.id,
            "name": self.name,
            "entity_id": self.entity_id,
            "block_id": self.block_id,
            "block_type": self.block_type,
            "label": self.label,
            "backend": "native-pty",
            "provider": self.provider,
            "node_ip": self.node_ip,
            "cwd": self.cwd,
            "resolved_cwd": self.resolved_cwd,
            "live_cwd": self.live_cwd or self.resolved_cwd or self.cwd,
            "cols": self.cols,
            "rows": self.rows,
            "pixel_w": self.pixel_w,
            "pixel_h": self.pixel_h,
            "status": self.status,
            "dormant": self.status == "dormant",
            "pid": self.pid,
            "root_pid": self.root_pid,
            "pgid": self.pgid,
            "pid_start_ticks": self.pid_start_ticks,
            "shim_pid": self.shim_pid,
            "shim_sock": self.shim_sock,
            "byte_seq": self.byte_seq,
            "fg_pid": self.fg_pid,
            "fg_pgid": self.fg_pgid,
            "fg_process": self.fg_process,
            "fg_cmdline": list(self.fg_cmdline),
            "fg_start_ticks": self.fg_start_ticks,
            "descendants": list(self.descendants),
            "osc7_cwd": self.osc7_cwd,
            "osc7_host": self.osc7_host,
            "exit_code": self.exit_code,
            "created_at": self.created_at,
            "role": self.role,
            "default_view": self.default_view,
            "detected_provider": self.detected_provider,
            "provider_session_id": self.provider_session_id,
            "bound_session_id": self.provider_session_id,
            "transcript_path": self.transcript_path,
            "bound_transcript_path": self.transcript_path,
            "binding_confidence": self.binding_confidence,
            "first_prompt": self.first_prompt,
            "generated_title": self.generated_title,
            "title_source": self.title_source,
            "resume_binary": self.resume_binary,
            "resume_argv": list(self.resume_argv),
            "resume_capable": bool(
                self.status == "dormant" or self.provider_session_id or self.provider == "shell"
            ),
            "seq": self.ring.seq,
            "base_seq": self.ring.base_seq,
            "resize_owner": self.active_resize_owner(),
            "owner_queue": self.ownership.queue_ids,
            "subscribers": len(self.subscribers),
            "ephemeral": self.ephemeral,
            "quiet": self.quiet,
            "backpressured": self.backpressured,
            "systemd_scoped": self.systemd_scoped,
            "title": self.title,
            "activity_state": highest.state if highest else "",
            "undo_id": self.undo_id,
            "undo_expires_at": self.undo_expires_at,
            "vt_backend": self.vt.backend_name,
            "alt_screen": self.vt.in_alt_screen,
            "cursor_visible": self.vt.cursor_visible,
            "cx": cx,
            "cy": cy,
            "ground_state": self.vt.is_ground_state(),
        }


@dataclass
class _KillReplyWaiter:
    """Deferred RPC reply waiter attached to one or more in-flight _PendingKillJob instances."""

    conn: _ClientConn
    builder: Callable[[dict[str, bool]], dict[str, Any]]
    results: dict[str, bool]
    pending_jobs: int = 1


@dataclass
class _PendingKillJob:
    """Non-blocking parallel session kill state tracked inside PtyDaemon selector loop."""

    sessions: list[_PtySession]
    results: dict[str, bool]
    remove: bool
    flush_snapshot: bool
    deadline_mono: float
    sigkill_sent: bool = False
    kill_deadline_mono: float = 0.0
    reply_conn: _ClientConn | None = None
    reply_builder: Callable[[dict[str, bool]], dict[str, Any]] | None = None
    waiters: list[_KillReplyWaiter] = field(default_factory=list)
    session_pgids: dict[str, dict[int, int]] = field(default_factory=dict)
    session_pids: dict[str, dict[int, int]] = field(default_factory=dict)


def _load_effective_device_policy() -> Any:
    """Lazily load DevicePolicy (returns permissive fallback if multihost module unavailable)."""
    try:
        from kore.multihost.device_policy import load_device_policy

        return load_device_policy()
    except Exception:  # noqa: BLE001
        return None


def _detect_kore_bin_dir(extra_env: dict[str, str] | None = None) -> str:
    """Resolve KORE_BIN_DIR containing kore / kore-open executables."""
    return resolve_kore_bin_dir(extra_env)


def _prepare_shell_integration_wrapper(
    argv: list[str],
    child_env: dict[str, str],
    runtime_base: str,
    *,
    cleanup_out: list[str] | None = None,
) -> list[str]:
    """Opt-in clean temp rcfile/ZDOTDIR wrapper when KORE_SHELL_INTEGRATION=1 on interactive shell."""
    if not argv:
        return argv
    flag = str(child_env.get("KORE_SHELL_INTEGRATION") or "").strip().lower()
    if flag not in ("1", "true", "yes", "on"):
        return argv
    shell_bin = argv[0]
    base = os.path.basename(shell_bin).lower()
    is_login = "-l" in argv[1:] or "--login" in argv[1:]
    try:
        init_root = os.path.join(runtime_base, "shell-init")
        os.makedirs(init_root, mode=0o700, exist_ok=True)
        if base == "bash":
            rc_path = os.path.join(init_root, f"kore-rc-{os.getpid()}-{secrets.token_hex(6)}.bash")
            snippet = render_shell_init("bash")
            login_block = (
                "if [ -r /etc/profile ]; then . /etc/profile; fi\n"
                "if [ -r \"$HOME/.bash_profile\" ]; then . \"$HOME/.bash_profile\"\n"
                "elif [ -r \"$HOME/.bash_login\" ]; then . \"$HOME/.bash_login\"\n"
                "elif [ -r \"$HOME/.profile\" ]; then . \"$HOME/.profile\"\n"
                "  if [ -r \"$HOME/.bashrc\" ]; then . \"$HOME/.bashrc\"; fi\n"
                "elif [ -r \"$HOME/.bashrc\" ]; then . \"$HOME/.bashrc\"; fi\n"
                if is_login
                else "if [ -r \"$HOME/.bashrc\" ]; then . \"$HOME/.bashrc\"; fi\n"
            )
            rc_text = (
                f"rm -f {shlex.quote(rc_path)} 2>/dev/null || true\n"
                + login_block
                + snippet
            )
            fd = os.open(rc_path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
            with os.fdopen(fd, "w", encoding="utf-8") as fh:
                fh.write(rc_text)
            if cleanup_out is not None:
                cleanup_out.append(rc_path)
            return [shell_bin, "--rcfile", rc_path]
        if base == "zsh":
            zdir = os.path.join(init_root, f"kore-zdot-{os.getpid()}-{secrets.token_hex(6)}")
            os.makedirs(zdir, mode=0o700, exist_ok=True)
            if cleanup_out is not None:
                cleanup_out.append(zdir)
            orig_zdot = child_env.get("ZDOTDIR", "")
            if orig_zdot:
                child_env["_KORE_ORIG_ZDOTDIR"] = orig_zdot
            else:
                child_env.pop("_KORE_ORIG_ZDOTDIR", None)
            q_zdir = shlex.quote(zdir)
            zshenv_body = (
                'if [[ -n "${_KORE_ORIG_ZDOTDIR-}" && -r "${_KORE_ORIG_ZDOTDIR}/.zshenv" ]]; then\n'
                '  builtin source "${_KORE_ORIG_ZDOTDIR}/.zshenv"\n'
                'elif [[ -z "${_KORE_ORIG_ZDOTDIR-}" && -r "${HOME}/.zshenv" ]]; then\n'
                '  builtin source "${HOME}/.zshenv"\n'
                'fi\n'
            )
            zprofile_body = (
                'if [[ -n "${_KORE_ORIG_ZDOTDIR-}" && -r "${_KORE_ORIG_ZDOTDIR}/.zprofile" ]]; then\n'
                '  builtin source "${_KORE_ORIG_ZDOTDIR}/.zprofile"\n'
                'elif [[ -z "${_KORE_ORIG_ZDOTDIR-}" && -r "${HOME}/.zprofile" ]]; then\n'
                '  builtin source "${HOME}/.zprofile"\n'
                'fi\n'
            )
            restore_cleanup = (
                'if [[ -n "${_KORE_ORIG_ZDOTDIR-}" ]]; then\n'
                '  export ZDOTDIR="${_KORE_ORIG_ZDOTDIR}"\n'
                '  unset _KORE_ORIG_ZDOTDIR\n'
                'else\n'
                '  unset ZDOTDIR\n'
                'fi\n'
                f'rm -rf {q_zdir} 2>/dev/null || true\n'
            )
            zshrc_body = (
                'if [[ ! -o login ]]; then\n'
                + restore_cleanup
                + 'fi\n'
                '__kore_zhome="${_KORE_ORIG_ZDOTDIR:-${ZDOTDIR:-$HOME}}"\n'
                'if [[ -r "${__kore_zhome}/.zshrc" ]]; then\n'
                '  builtin source "${__kore_zhome}/.zshrc"\n'
                'fi\n'
                'unset __kore_zhome\n'
                + render_shell_init("zsh")
            )
            zlogin_body = (
                restore_cleanup
                + 'if [[ -r "${ZDOTDIR:-$HOME}/.zlogin" ]]; then\n'
                '  builtin source "${ZDOTDIR:-$HOME}/.zlogin"\n'
                'fi\n'
            )
            for fname, body in (
                (".zshenv", zshenv_body),
                (".zprofile", zprofile_body),
                (".zshrc", zshrc_body),
                (".zlogin", zlogin_body),
            ):
                fpath = os.path.join(zdir, fname)
                fd = os.open(fpath, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
                with os.fdopen(fd, "w", encoding="utf-8") as fh:
                    fh.write(body)
            child_env["ZDOTDIR"] = zdir
            return argv
        if base == "fish":
            snippet = render_shell_init("fish")
            return [*argv, "-C", snippet]
    except OSError:
        return argv
    return argv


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


class PtyDaemonAlreadyRunningError(RuntimeError):
    """Raised when another PtyDaemon already owns runtime_dir/daemon.lock."""


class PtyDaemonBusyError(TimeoutError):
    """Raised when an existing live PtyDaemon is busy/unresponsive to ping."""


def _read_pidfile_int(path: str) -> int | None:
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as fh:
            raw = fh.read(64).strip().splitlines()
        if not raw:
            return None
        pid = int(raw[0].strip())
        return pid if pid > 1 else None
    except (OSError, ValueError):
        return None


def _is_live_pty_daemon_pid(pid: int) -> bool:
    """Return True if ``pid`` is a live, non-zombie ``native_pty.py --daemon`` process."""
    if not isinstance(pid, int) or pid <= 1:
        return False
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    except OSError:
        return False
    stat_path = f"/proc/{pid}/stat"
    try:
        with open(stat_path, "r", encoding="utf-8", errors="replace") as fh:
            stat_txt = fh.read()
        rparen = stat_txt.rfind(")")
        if rparen != -1:
            fields = stat_txt[rparen + 1 :].split()
            if fields and fields[0] == "Z":
                return False
    except OSError:
        pass
    cmdline_path = f"/proc/{pid}/cmdline"
    try:
        with open(cmdline_path, "rb") as fh:
            raw_cmd = fh.read(4096)
        if raw_cmd:
            argv = [part.decode("utf-8", errors="replace") for part in raw_cmd.split(b"\x00") if part]
            joined = " ".join(argv)
            if "native_pty" not in joined or "--daemon" not in argv:
                return False
    except OSError:
        pass
    return True


def _probe_existing_daemon(runtime_dir: str) -> tuple[bool, int | None, str]:
    """Authoritatively detect whether a live PtyDaemon already owns ``runtime_dir``.

    Checks:
      1. Kernel-enforced persistent ``flock`` on ``daemon.lock`` (held for the entire
         lifetime of PtyDaemon and released automatically by the kernel on exit/SIGKILL).
      2. Fallback ``daemon.pid`` check for backward compatibility with pre-upgrade daemons
         that did not yet hold a persistent ``daemon.lock``.
    """
    lock_path = os.path.join(runtime_dir, "daemon.lock")
    pid_path = os.path.join(runtime_dir, "daemon.pid")
    if os.path.exists(lock_path):
        fd: int | None = None
        try:
            flags = os.O_RDWR | getattr(os, "O_CLOEXEC", 0)
            fd = os.open(lock_path, flags)
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except OSError as exc:
                if exc.errno in (errno.EAGAIN, errno.EACCES, errno.EWOULDBLOCK):
                    holder = _read_pidfile_int(lock_path) or _read_pidfile_int(pid_path)
                    return True, holder, "flock"
                raise
            else:
                try:
                    fcntl.flock(fd, fcntl.LOCK_UN)
                except OSError:
                    pass
        except OSError:
            pass
        finally:
            if fd is not None:
                try:
                    os.close(fd)
                except OSError:
                    pass
    pid = _read_pidfile_int(pid_path)
    if pid is not None and _is_live_pty_daemon_pid(pid):
        return True, pid, "pidfile"
    return False, None, "none"


class PtyDaemon:
    """Independent per-node PTY daemon multiplexed by selectors.DefaultSelector."""

    def __init__(
        self,
        runtime_dir: str | None = None,
        *,
        node_ip: str = "127.0.0.1",
        ring_max_bytes: int = DEFAULT_RING_MAX_BYTES,
        resize_lease_ttl: float = DEFAULT_RESIZE_LEASE_TTL,
        state_dir: str | None = None,
        mounts_path: str = "/proc/mounts",
        snapshot_debounce_s: float = 1.0,
        restore_trust_rules: list[ResumeTrustRule] | None = None,
        auto_restore_resume: bool | None = None,
        backpressure_evict_s: float = CLIENT_BACKPRESSURE_EVICT_S,
        gpfs_seed_timeout_s: float = 0.25,
        use_shim: bool | None = None,
    ) -> None:
        self._runtime_dir_arg = runtime_dir
        self.socket_path = default_pty_socket_path(runtime_dir)
        self.runtime_dir = os.path.dirname(self.socket_path)
        self.pid_path = os.path.join(self.runtime_dir, "daemon.pid")
        self.lock_path = os.path.join(self.runtime_dir, "daemon.lock")
        self.reloading_marker_path = os.path.join(self.runtime_dir, "daemon.reloading")
        self.sessions_dir = os.path.join(self.runtime_dir, "sessions")
        self.shims_dir = os.path.join(self.runtime_dir, "s")
        self.vt_dir = os.path.join(self.runtime_dir, "vt")
        self.vt_store = VtStore(self.vt_dir)
        self._local_state_dir = os.path.join(self.runtime_dir, "state")
        self._lock_fd: int | None = None
        self._owns_daemon_lock: bool = False
        self._bound_sock_ino: int | None = None
        self._use_shim: bool | None = use_shim
        if len(self.socket_path.encode("utf-8")) > MAX_UNIX_SOCK_PATH:
            raise ValueError(
                f"Unix socket path too long ({len(self.socket_path)} bytes > {MAX_UNIX_SOCK_PATH}): "
                f"{self.socket_path}"
            )
        self.node_ip = node_ip
        self.ring_max_bytes = int(ring_max_bytes)
        self.resize_lease_ttl = float(resize_lease_ttl)
        self.started_at = time.time()
        self.snapshot_debounce_s = max(0.05, float(snapshot_debounce_s))
        self.backpressure_evict_s = max(0.05, float(backpressure_evict_s))
        self._gpfs_seed_timeout_s = max(0.02, float(gpfs_seed_timeout_s))

        # REX-10 / P0-2: Defer ALL persistent state_dir / GPFS disk I/O until AFTER
        # _acquire_daemon_lock() + _bind_socket() run inside serve_forever() so a GPFS stall
        # can never leave a spawn window without daemon.lock or delay socket binding.
        self._state_base_dir = state_dir
        self._mounts_path = mounts_path
        self.state_dir: str = ""
        self.snapshot_path: str = ""
        self._durable_entities_path: str = ""
        self._hot_state_dir: str = ""
        self._hot_snapshot_path: str = ""
        self._hot_entities_path: str = ""
        self._state_on_shared_fs: bool = False
        self._state_loaded: bool = False
        self.entities: EntityRegistry | None = None
        self._bg_writer = _CoalescingFileWriter()
        self._kitty_allowed_roots: tuple[str, ...] | None = None
        self._cached_kore_bin_dir: str | None = None
        self._cached_xterm_kore_ready: bool | None = None
        self._cached_kore_open_exists: bool | None = None
        self._cached_setsid_ctty_bin: str | None = None
        self._last_shell_init_sweep: float = 0.0

        self._restored_sessions: dict[str, dict[str, Any]] = {}
        self._restored_intents: dict[str, tuple[ResumeIntent, bool]] = {}
        self._restore_trust_rules: list[ResumeTrustRule] = list(restore_trust_rules or [])
        self._auto_restore_resume: bool = (
            bool(auto_restore_resume)
            if auto_restore_resume is not None
            else (os.environ.get("KORE_PTY_AUTO_RESTORE_RESUME") == "1")
        )
        self._snapshot_dirty_since: float | None = None
        self._last_cwd_probe: float = 0.0

        self.blobs = BlobStore(default_ttl_s=DEFAULT_BLOB_TTL_S)

        self._selector = selectors.DefaultSelector()
        self._server_sock: socket.socket | None = None
        self._sessions: dict[str, _PtySession] = {}
        self._fd_to_session: dict[int, _PtySession] = {}
        self._clients: dict[int, _ClientConn] = {}
        self._pending_kills: list[_PendingKillJob] = []
        self._pending_kill_names: set[str] = set()
        self._stop = False
        # Immortal PTY default: SIGTERM/SIGINT detaches shims without killing sessions;
        # only explicit op="shutdown" with kill_sessions=True sets this True.
        self._kill_on_shutdown = False
        self._reload_respawn = False

        # Bounded worker thread pool + selector wakeup pipe for non-blocking Kitty t=f/t=s
        self._kitty_executor = ThreadPoolExecutor(
            max_workers=2, thread_name_prefix="kore-daemon-kitty"
        )
        self._kitty_lock = threading.Lock()
        self._kitty_ready: deque[tuple[str, bytes]] = deque()
        self._wakeup_r: int | None = None
        self._wakeup_w: int | None = None
        try:
            r_fd, w_fd = os.pipe()
            os.set_blocking(r_fd, False)
            os.set_blocking(w_fd, False)
            self._wakeup_r = r_fd
            self._wakeup_w = w_fd
            self._selector.register(r_fd, selectors.EVENT_READ, ("wakeup", None))
        except OSError:
            self._wakeup_r = None
            self._wakeup_w = None

    # ------------------------------------------------------------------ lifecycle & snapshots

    def _should_use_shim(self) -> bool:
        """Return True when sessions should run behind detached ``kore-pty-shim`` processes."""
        if self._use_shim is not None:
            return bool(self._use_shim)
        env_val = os.environ.get("KORE_PTY_SHIM")
        if env_val == "0":
            return False
        if env_val is not None:
            return True
        # Default ON for all live daemons (serve_forever() acquires daemon.lock);
        # direct mode kept for bare in-process unit test fixtures that mock openpty/os.read/proc.
        return bool(self._owns_daemon_lock)

    def _prepare_runtime_dir(self) -> None:
        # Strictly host-local dirs ONLY so _acquire_daemon_lock() never touches GPFS/NFS.
        os.makedirs(self.runtime_dir, mode=0o700, exist_ok=True)
        os.makedirs(self.sessions_dir, mode=0o700, exist_ok=True)
        os.makedirs(self.shims_dir, mode=0o700, exist_ok=True)
        os.makedirs(self.vt_dir, mode=0o700, exist_ok=True)
        for d in (self.runtime_dir, self.sessions_dir, self.shims_dir, self.vt_dir):
            try:
                os.chmod(d, 0o700)
            except OSError:
                pass

    def _ensure_state_loaded(self) -> None:
        """Resolve state_dir, initialize EntityRegistry, and load snapshot.json.

        Called strictly AFTER _acquire_daemon_lock() and _bind_socket() in serve_forever()
        (or lazily by in-process unit test callers). When state_dir sits on a shared FS
        (GPFS/NFS), hot persistence stays host-local under runtime_dir/state, cold-start
        GPFS seed reads are strictly time-bounded, and durable writes mirror asynchronously
        via self._bg_writer so the selector loop never stalls.
        """
        if self._state_loaded:
            return
        self._state_loaded = True
        self.state_dir, self._state_on_shared_fs = _resolve_pty_state_dir_and_shared(
            self._state_base_dir,
            runtime_dir=self._runtime_dir_arg,
            mounts_path=self._mounts_path,
        )
        self.snapshot_path = os.path.join(self.state_dir, "snapshot.json")
        self._durable_entities_path = os.path.join(self.state_dir, "entities.json")
        if self._state_on_shared_fs:
            self._hot_state_dir = self._local_state_dir
            os.makedirs(self._hot_state_dir, mode=0o700, exist_ok=True)
            try:
                os.chmod(self._hot_state_dir, 0o700)
            except OSError:
                pass
            self._hot_snapshot_path = os.path.join(self._hot_state_dir, "snapshot.json")
            self._hot_entities_path = default_local_entity_registry_path(self.runtime_dir)
            durable_ent_path = self._durable_entities_path
            self.entities = open_local_entity_registry(
                self._hot_entities_path,
                durable_path=durable_ent_path,
                on_persist=lambda entries, dp=durable_ent_path: self._bg_writer.submit_fn(
                    f"entities:{dp}",
                    lambda e=entries, p=dp: EntityRegistry.merge_entries_to_file(p, e),
                ),
                seed_timeout_s=self._gpfs_seed_timeout_s,
            )
        else:
            self._hot_state_dir = self.state_dir
            os.makedirs(self._hot_state_dir, mode=0o700, exist_ok=True)
            try:
                os.chmod(self._hot_state_dir, 0o700)
            except OSError:
                pass
            self._hot_snapshot_path = self.snapshot_path
            self._hot_entities_path = self._durable_entities_path
            self.entities = EntityRegistry(self._hot_entities_path)

        # Cache Kitty allowed roots, KORE_BIN_DIR, xterm-kore readiness, kore-open presence,
        # and setsid --ctty once at startup so _create_session() never stats GPFS $HOME dirs
        # or runs shutil.which() per session inside the single-threaded selector loop.
        self._kitty_allowed_roots = _default_kitty_allowed_roots(mounts_path=self._mounts_path)
        if self._cached_kore_bin_dir is None:
            self._cached_kore_bin_dir = _detect_kore_bin_dir()
        if self._cached_xterm_kore_ready is None:
            self._cached_xterm_kore_ready = _xterm_kore_ready(os.environ)
        if self._cached_kore_open_exists is None:
            self._cached_kore_open_exists = _kore_open_exists(
                self._cached_kore_bin_dir or "", os.environ.get("PATH", "")
            )
        self._cached_setsid_ctty_bin = _detect_setsid_ctty_bin()
        if self._should_use_shim():
            try:
                ensure_shim_binary()
            except Exception:  # noqa: BLE001
                pass
        _sweep_stale_shell_init(self.runtime_dir)
        self._last_shell_init_sweep = time.monotonic()
        self._load_snapshot()

    def _write_pidfile(self) -> None:
        _write_file_atomic_0600(self.pid_path, f"{os.getpid()}\n".encode("utf-8"))

    def _persist_session(self, sess: _PtySession, *, immediate_snapshot: bool = False) -> None:
        path = os.path.join(self.sessions_dir, f"{sess.name}.json")
        try:
            raw = json.dumps(sess.to_meta_dict(), ensure_ascii=False).encode("utf-8")
            _write_file_atomic_0600(path, raw)
        except OSError:
            pass
        if immediate_snapshot:
            self._flush_snapshot_now()
        else:
            if self._snapshot_dirty_since is None:
                self._snapshot_dirty_since = time.monotonic()

    def _remove_session_file(self, name: str) -> None:
        path = os.path.join(self.sessions_dir, f"{name}.json")
        try:
            os.unlink(path)
        except OSError:
            pass

    def _load_snapshot(self) -> None:
        best_data: dict[str, Any] | None = None
        best_updated = -1.0

        def _consider_json(raw_bytes: bytes | None) -> None:
            nonlocal best_data, best_updated
            if not raw_bytes:
                return
            try:
                data = json.loads(raw_bytes.decode("utf-8"))
            except (UnicodeDecodeError, ValueError):
                return
            if not isinstance(data, dict):
                return
            upd = float(data.get("updated_at") or 0.0)
            if best_data is None or upd > best_updated:
                best_data = data
                best_updated = upd

        # 1. Always read host-local hot snapshot first (fast, zero GPFS I/O).
        if self._hot_snapshot_path and os.path.isfile(self._hot_snapshot_path):
            try:
                with open(self._hot_snapshot_path, "rb") as fh:
                    _consider_json(fh.read())
            except OSError:
                pass

        # 2. Read durable snapshot: on shared FS (GPFS/NFS), only perform a bounded
        #    cold-start seed when no host-local snapshot exists yet so startup never stalls.
        if self.snapshot_path and self.snapshot_path != self._hot_snapshot_path:
            if self._state_on_shared_fs:
                if best_data is None:
                    _consider_json(
                        _read_bytes_bounded(
                            self.snapshot_path, timeout_s=self._gpfs_seed_timeout_s
                        )
                    )
            elif os.path.isfile(self.snapshot_path):
                try:
                    with open(self.snapshot_path, "rb") as fh:
                        _consider_json(fh.read())
                except OSError:
                    pass
        if best_data is None:
            return
        sessions = best_data.get("sessions")
        if isinstance(sessions, dict):
            for name, rec in sessions.items():
                if not isinstance(rec, dict):
                    continue
                sname = str(name)
                public_rec = dict(rec)
                priv = public_rec.pop("_resume_intent_private", None)
                self._restored_sessions[sname] = public_rec
                if isinstance(priv, dict) and priv.get("verified") and isinstance(priv.get("argv"), list):
                    argv = [str(a) for a in priv["argv"] if isinstance(a, str)]
                    if argv:
                        intent = ResumeIntent(
                            pid=int(priv.get("pid") or 0),
                            timestamp=int(priv.get("timestamp") or 0),
                            argv=argv,
                            cwd=str(priv.get("cwd") or public_rec.get("cwd") or ""),
                            need=[str(x) for x in (priv.get("need") or []) if x],
                            pid_start_ticks=int(priv.get("pid_start_ticks") or 0),
                            verified=True,
                            clear=False,
                        )
                        resumed_once = bool(priv.get("resumed_once", False))
                        self._restored_intents[sname] = (intent, resumed_once)

    def _flush_snapshot_now(self) -> None:
        self._ensure_state_loaded()
        self._snapshot_dirty_since = None
        snap_sessions: dict[str, dict[str, Any]] = {}
        # P0-4: Preserve un-restored sessions & verified intents across flushes until
        # restored into self._sessions or explicitly cleared.
        for rname, rrec in self._restored_sessions.items():
            if rname in self._sessions:
                continue
            restored_entry = dict(rrec)
            intent_pair = self._restored_intents.get(rname)
            if intent_pair is not None:
                r_intent, resumed_once = intent_pair
                if r_intent.verified and not r_intent.clear and r_intent.argv:
                    restored_entry["_resume_intent_private"] = {
                        "pid": r_intent.pid,
                        "timestamp": r_intent.timestamp,
                        "argv": list(r_intent.argv),
                        "cwd": r_intent.cwd or str(restored_entry.get("cwd") or ""),
                        "need": list(r_intent.need),
                        "pid_start_ticks": r_intent.pid_start_ticks,
                        "verified": True,
                        "resumed_once": bool(resumed_once),
                    }
            snap_sessions[rname] = restored_entry

        for name, sess in self._sessions.items():
            if sess.status == "undoable":
                continue
            entry: dict[str, Any] = {
                "name": sess.name,
                "entity_id": sess.entity_id,
                "block_id": sess.block_id,
                "block_type": sess.block_type,
                "label": sess.label,
                "provider": sess.provider,
                "cwd": sess.resolved_cwd or sess.cwd,
                "cols": sess.cols,
                "rows": sess.rows,
                "pixel_w": sess.pixel_w,
                "pixel_h": sess.pixel_h,
                "role": sess.role,
                "default_view": sess.default_view,
                "ephemeral": sess.ephemeral,
                "title": sess.title,
                "resume": sess.osc7577.redacted_summary(),
                "updated_at": time.time(),
            }
            # Persist verified argv ONLY inside the 0600 local snapshot file (NEVER broadcast!)
            intent = sess.osc7577.current_intent
            if intent is not None and intent.verified and not intent.clear and intent.argv:
                entry["_resume_intent_private"] = {
                    "pid": intent.pid,
                    "timestamp": intent.timestamp,
                    "argv": list(intent.argv),
                    "cwd": intent.cwd or sess.resolved_cwd or sess.cwd,
                    "need": list(intent.need),
                    "pid_start_ticks": intent.pid_start_ticks,
                    "verified": True,
                    "resumed_once": bool(sess.osc7577.resumed_once),
                }
            snap_sessions[name] = entry
        payload = {
            "version": 1,
            "node_ip": self.node_ip,
            "updated_at": time.time(),
            "sessions": snap_sessions,
        }
        payload_bytes = json.dumps(payload, ensure_ascii=False, sort_keys=True).encode("utf-8")
        # P0-2: Write host-local hot snapshot synchronously; offload GPFS/NFS mirror
        # writes onto the coalescing background writer so the selector loop never stalls.
        try:
            _write_file_atomic_0600(self._hot_snapshot_path, payload_bytes)
        except OSError:
            pass
        if self._state_on_shared_fs and self.snapshot_path != self._hot_snapshot_path:
            self._bg_writer.submit_bytes(self.snapshot_path, payload_bytes)

    def _restore_session_from_snapshot(
        self,
        name: str,
        *,
        trust_rules: list[ResumeTrustRule] | None = None,
        allow_root: bool = False,
        spawn_path: str | None = None,
        euid: int | None = None,
        require_resolved_binary: bool = True,
        device_policy: Any = None,
    ) -> dict[str, Any]:
        """Opt-in trusted OSC 7577 job restore respecting DevicePolicy.allow_resume_trust."""
        self._ensure_state_loaded()
        policy = device_policy if device_policy is not None else _load_effective_device_policy()
        if policy is not None:
            if getattr(policy, "is_fail_closed", False):
                return {
                    "ok": False,
                    "allowed": False,
                    "error": f"resume trust blocked by fail-closed DevicePolicy: {getattr(policy, 'error', '')}",
                }
            if not getattr(policy, "allow_resume_trust", True):
                return {
                    "ok": False,
                    "allowed": False,
                    "error": "resume trust disabled by DevicePolicy.allow_resume_trust",
                }

        target = str(name or "").strip()
        rec = self._restored_sessions.get(target)
        intent_pair = self._restored_intents.get(target)
        if rec is None and intent_pair is None:
            try:
                norm = normalize_session_name(target)
                rec = self._restored_sessions.get(norm)
                intent_pair = self._restored_intents.get(norm)
                if rec is not None or intent_pair is not None:
                    target = norm
            except ValueError:
                pass
        if rec is None and not (intent_pair is not None and intent_pair[1]):
            return {"ok": False, "allowed": False, "error": f"no saved snapshot for session {name!r}"}
        if intent_pair is None:
            return {"ok": False, "allowed": False, "error": f"no verified OSC 7577 intent for {target!r}"}

        intent, already_resumed = intent_pair
        rules = list(trust_rules) if trust_rules is not None else list(self._restore_trust_rules)
        allowed, sanitized_argv, reason = evaluate_resume_trust(
            intent,
            rules,
            euid=euid,
            allow_root=allow_root,
            spawn_path=spawn_path,
            already_resumed=already_resumed,
            require_resolved_binary=require_resolved_binary,
        )
        if not allowed:
            return {"ok": False, "allowed": False, "error": reason}
        assert rec is not None

        create_req: dict[str, Any] = {
            "name": target,
            "cwd": intent.cwd or rec.get("cwd") or "~",
            "provider": rec.get("provider") or "shell",
            "view": rec.get("default_view") or "terminal",
            "role": rec.get("role") or "",
            "block_type": rec.get("block_type") or "terminal",
            "cols": int(rec.get("cols") or 120),
            "rows": int(rec.get("rows") or 36),
            "pixel_w": int(rec.get("pixel_w") or 0),
            "pixel_h": int(rec.get("pixel_h") or 0),
            "entity_id": str(rec.get("entity_id") or ""),
            "ephemeral": bool(rec.get("ephemeral", False)),
            "command": sanitized_argv,
        }
        sess = self._create_session(create_req, _preserve_restored_intent=True)
        sess.osc7577.resumed_once = True
        self._restored_sessions.pop(target, None)
        self._restored_intents[target] = (intent, True)
        self._persist_session(sess, immediate_snapshot=True)
        return {
            "ok": True,
            "allowed": True,
            "reason": reason,
            "session": sess.to_meta_dict(),
        }

    def _enqueue_kitty_result(self, session_name: str, data: bytes) -> None:
        """Called from Kitty worker thread to deliver rewritten inline graphics to selector loop."""
        if not data:
            return
        with self._kitty_lock:
            self._kitty_ready.append((session_name, data))
        if self._wakeup_w is not None:
            try:
                os.write(self._wakeup_w, b"\x01")
            except OSError:
                pass

    def _drain_kitty_results(self) -> None:
        if self._wakeup_r is not None:
            while True:
                try:
                    if not os.read(self._wakeup_r, 4096):
                        break
                except (BlockingIOError, OSError):
                    break
        items: list[tuple[str, bytes]] = []
        with self._kitty_lock:
            while self._kitty_ready:
                items.append(self._kitty_ready.popleft())
        for sname, data in items:
            sess = self._sessions.get(sname)
            if sess is None or sess.status == "exited":
                continue
            # Chunk rewritten Kitty APC payload into <=64 KiB slices (preferring ESC\ boundaries)
            # so no single EventRing entry or JSON broadcast line overflows outbuf caps.
            pos = 0
            total = len(data)
            max_chunk = 65536
            while pos < total:
                end = min(total, pos + max_chunk)
                if end < total:
                    st_idx = data.rfind(b"\x1b\\", pos, end)
                    if st_idx > pos:
                        end = st_idx + 2
                part = data[pos:end]
                pos = end
                ev = sess.ring.append_output(part)
                self._broadcast(sess, ev.to_wire(replay=False))

    def _save_session_checkpoint(self, sess: _PtySession, *, force: bool = False) -> None:
        """Persist host-local VtStore checkpoint (GHOSTSNP + session/binding metadata)."""
        if sess.status == "undoable":
            return
        if sess.status == "exited" and not force:
            return
        try:
            viewport_b, scrollback_b = sess.vt.serialize_viewport_and_scrollback(
                max_scrollback_bytes=4 * 1024 * 1024
            )
            cx, cy = sess.vt.cursor
            mode_bits = self._compute_session_mode_bits(sess)
            ckpt = VtCheckpoint(
                name=sess.name,
                entity_id=sess.entity_id,
                block_id=sess.block_id,
                block_type=sess.block_type,
                label=sess.label or sess.name,
                provider=str(sess.provider or "shell"),
                cwd=sess.cwd,
                live_cwd=sess.live_cwd or sess.resolved_cwd or sess.cwd,
                cols=sess.cols,
                rows=sess.rows,
                pixel_w=sess.pixel_w,
                pixel_h=sess.pixel_h,
                role=sess.role,
                default_view=str(sess.default_view or "terminal"),
                ephemeral=bool(sess.ephemeral),
                title=sess.title,
                detected_provider=sess.detected_provider,
                bound_session_id=sess.provider_session_id,
                bound_transcript_path=sess.transcript_path,
                binding_confidence=sess.binding_confidence,
                first_prompt=sess.first_prompt,
                generated_title=sess.generated_title,
                title_source=sess.title_source,
                fg_process=sess.fg_process,
                resume_binary=sess.resume_binary,
                resume_argv=list(sess.resume_argv),
                checkpoint_byte_seq=int(sess.byte_seq),
                ring_seq=int(sess.ring.seq),
                shim_sock=sess.shim_sock,
                shim_pid=int(sess.shim_pid),
                child_pid=int(sess.pid),
                child_start_ticks=int(sess.pid_start_ticks),
                saved_at=time.time(),
                viewport=viewport_b,
                scrollback=scrollback_b,
                cx=int(cx),
                cy=int(cy),
                mode_bits=int(mode_bits),
            )
            self.vt_store.save(ckpt)
            sess._vt_dirty = False
            sess._last_vt_checkpoint_mono = time.monotonic()
        except Exception as exc:  # noqa: BLE001
            self._log_daemon_error(f"_save_session_checkpoint({sess.name})", exc)

    def _save_all_checkpoints(self, *, force: bool = True) -> None:
        for sess in list(self._sessions.values()):
            if sess.status in ("running", "dormant"):
                self._save_session_checkpoint(sess, force=force)

    def _recover_immortal_sessions(self) -> None:
        """Startup immortal recovery: re-attach live shims + materialize dormant checkpoints."""
        self._ensure_state_loaded()
        live_shims = discover_live_shims(self.shims_dir, cleanup_stale=True)
        checkpoints = self.vt_store.load_all()
        ckpt_by_name: dict[str, VtCheckpoint] = {c.name: c for c in checkpoints}
        ckpt_by_sock: dict[str, VtCheckpoint] = {c.shim_sock: c for c in checkpoints if c.shim_sock}
        discovered_socks: set[str] = {
            str(s.get("sock_path") or "") for s in live_shims if s.get("sock_path")
        }
        for ckpt in checkpoints:
            sp = str(ckpt.shim_sock or "")
            if not sp or sp in discovered_socks:
                continue
            discovered_socks.add(sp)
            info = probe_shim_meta(sp, timeout=0.6)
            if info is not None:
                live_shims.append(info)
        recovered_names: set[str] = set()

        # 1. Re-attach every live shim, hydrate VT from VtStore, and replay missed byte delta
        for shim_info in live_shims:
            sock_path = str(shim_info.get("sock_path") or "")
            if not sock_path:
                continue
            meta = shim_info.get("meta") if isinstance(shim_info.get("meta"), dict) else {}
            ckpt = ckpt_by_sock.get(sock_path)
            if ckpt is None and meta.get("name"):
                ckpt = ckpt_by_name.get(str(meta.get("name")))
            name = (ckpt.name if ckpt is not None else "") or str(meta.get("name") or "")
            if not name or name in self._sessions:
                continue

            shim_child_pid = int(shim_info.get("child_pid") or 0)
            shim_start_ticks = int(shim_info.get("child_start_ticks") or 0)
            ckpt_matches_child = (
                ckpt is not None
                and (ckpt.child_pid == 0 or shim_child_pid == 0 or ckpt.child_pid == shim_child_pid)
                and (
                    ckpt.child_start_ticks == 0
                    or shim_start_ticks == 0
                    or ckpt.child_start_ticks == shim_start_ticks
                )
            )
            has_vt_payload = bool(ckpt is not None and (ckpt.viewport or ckpt.scrollback))
            since_byte_seq = (
                int(ckpt.checkpoint_byte_seq)
                if (ckpt is not None and ckpt_matches_child and has_vt_payload)
                else 0
            )
            try:
                transport, replay_chunks, ack = attach_shim(
                    sock_path, since_byte_seq=since_byte_seq, timeout=3.0
                )
            except Exception as exc:  # noqa: BLE001
                self._log_daemon_error(f"_recover_immortal_sessions.attach({name})", exc)
                continue

            ack_meta = ack.get("meta") if isinstance(ack.get("meta"), dict) else meta
            cols = max(2, int(ack.get("cols") or (ckpt.cols if ckpt else 0) or ack_meta.get("cols") or 120))
            rows = max(1, int(ack.get("rows") or (ckpt.rows if ckpt else 0) or ack_meta.get("rows") or 36))
            pixel_w = int((ckpt.pixel_w if ckpt else 0) or ack_meta.get("pixel_w") or 0)
            pixel_h = int((ckpt.pixel_h if ckpt else 0) or ack_meta.get("pixel_h") or 0)
            block_type = (ckpt.block_type if ckpt else "") or str(ack_meta.get("block_type") or "terminal")
            provider: AgentProvider = (
                (ckpt.provider if ckpt else "") or str(ack_meta.get("provider") or "shell")
            )  # type: ignore[assignment]
            default_view: SessionView = (
                (ckpt.default_view if ckpt else "") or str(ack_meta.get("default_view") or "terminal")
            )  # type: ignore[assignment]
            cwd = (ckpt.cwd if ckpt else "") or str(ack_meta.get("cwd") or "~")
            proc_cwd = read_process_cwd(transport.pid) if transport.pid > 0 else ""
            live_cwd = proc_cwd or (ckpt.live_cwd if ckpt else "") or os.path.expanduser(cwd)
            entity_id = (ckpt.entity_id if ckpt else "") or str(ack_meta.get("entity_id") or "")
            if not entity_id and self.entities is not None:
                entity_id = self.entities.ensure(
                    "session", f"{self.node_ip}/{name}", label=name, block_type=block_type
                )
            block_id = (ckpt.block_id if ckpt else "") or str(ack_meta.get("block_id") or "")
            if not block_id and self.entities is not None:
                block_id = (
                    entity_id
                    if entity_id.startswith("block:")
                    else self.entities.ensure(
                        "block", f"{self.node_ip}/{name}/0", label=name, block_type=block_type
                    )
                )

            kitty_rw = KittyGraphicsRewriter(
                allowed_roots=self._kitty_allowed_roots,
                executor=self._kitty_executor,
                on_async_result=lambda data, sname=name: self._enqueue_kitty_result(sname, data),
            )
            sess = _PtySession(
                name=name,
                entity_id=entity_id,
                block_id=block_id,
                block_type=block_type,
                provider=provider,
                cwd=cwd,
                resolved_cwd=live_cwd,
                cols=cols,
                rows=rows,
                pixel_w=pixel_w,
                pixel_h=pixel_h,
                role=(ckpt.role if ckpt else "") or str(ack_meta.get("role") or ""),
                default_view=default_view,
                node_ip=self.node_ip,
                command=list(ckpt.resume_argv) if (ckpt and ckpt.resume_argv) else [],
                transport=transport,
                status="running",
                byte_seq=since_byte_seq,
                label=(ckpt.label if ckpt else "") or name,
                title=(ckpt.title if ckpt else ""),
                live_cwd=live_cwd,
                fg_process=(ckpt.fg_process if ckpt else ""),
                detected_provider=(ckpt.detected_provider if ckpt else ""),
                provider_session_id=(ckpt.bound_session_id if ckpt else ""),
                transcript_path=(ckpt.bound_transcript_path if ckpt else ""),
                binding_confidence=(ckpt.binding_confidence if ckpt else ""),
                first_prompt=(ckpt.first_prompt if ckpt else ""),
                generated_title=(ckpt.generated_title if ckpt else ""),
                title_source=(ckpt.title_source if ckpt else ""),
                resume_binary=(ckpt.resume_binary if ckpt else ""),
                resume_argv=list(ckpt.resume_argv) if ckpt else [],
                ring_max_bytes=self.ring_max_bytes,
                resize_lease_ttl=self.resize_lease_ttl,
                osc7577_token=generate_osc7577_token(),
                ephemeral=bool(ckpt.ephemeral if ckpt else ack_meta.get("ephemeral", False)),
                kitty_rewriter=kitty_rw,
            )

            # Hydrate pre-crash/pre-reload VT state BEFORE replaying missed shim bytes
            if ckpt is not None and ckpt_matches_child and (ckpt.viewport or ckpt.scrollback):
                try:
                    sess.vt.hydrate_from_snapshot(
                        cols=ckpt.cols or cols,
                        rows=ckpt.rows or rows,
                        viewport=ckpt.viewport,
                        scrollback=ckpt.scrollback,
                        mode_bits=ckpt.mode_bits,
                        cx=ckpt.cx,
                        cy=ckpt.cy,
                    )
                    if (cols, rows) != (sess.vt.cols, sess.vt.rows):
                        sess.vt.resize(cols, rows)
                except Exception as exc:  # noqa: BLE001
                    self._log_daemon_error(f"_recover_immortal_sessions.hydrate({name})", exc)

            # Advance monotonic EventRing seq floor so reconnecting clients never stall
            sess.ring.advance_seq_floor(ckpt.ring_seq if ckpt is not None else 0)

            # Replay every byte produced while PtyDaemon was down/reloading
            for end_seq, chunk in replay_chunks:
                sess.byte_seq = max(sess.byte_seq, int(end_seq))
                if not chunk:
                    continue
                sess._vt_dirty = True
                rewritten = sess.kitty_rewriter.feed(chunk)
                if not rewritten:
                    continue
                self._inspect_pty_output(sess, rewritten)
                sess.ring.append_output(rewritten)

            sess.byte_seq = max(
                sess.byte_seq,
                int(transport.byte_seq),
                int(ack.get("head_byte_seq") or 0),
            )

            self._sessions[name] = sess
            self._restored_sessions.pop(name, None)
            recovered_names.add(name)

            if not ack.get("alive", True):
                ec = int(ack.get("exit_code") or 0)
                self._finalize_session_exit(sess, ec)
            else:
                fd = transport.io_fd
                if fd is not None:
                    sess.master_fd = fd
                    self._fd_to_session[fd] = sess
                    self._selector.register(fd, selectors.EVENT_READ, ("pty", sess))
                try:
                    self._probe_session_foreground(sess, emit_events=False)
                except Exception:  # noqa: BLE001
                    pass
                if replay_chunks or ckpt is None:
                    self._save_session_checkpoint(sess, force=True)
                self._persist_session(sess)

        # 2. Materialize checkpoints with NO live shim as non-destructive "dormant" sessions
        for ckpt in checkpoints:
            if ckpt.name in recovered_names or ckpt.name in self._sessions:
                continue
            if ckpt.ephemeral:
                self.vt_store.remove(ckpt.name)
                continue
            entity_id = ckpt.entity_id
            if not entity_id and self.entities is not None:
                entity_id = self.entities.ensure(
                    "session",
                    f"{self.node_ip}/{ckpt.name}",
                    label=ckpt.label or ckpt.name,
                    block_type=ckpt.block_type or "terminal",
                )
            block_id = ckpt.block_id
            if not block_id and self.entities is not None:
                block_id = (
                    entity_id
                    if entity_id.startswith("block:")
                    else self.entities.ensure(
                        "block",
                        f"{self.node_ip}/{ckpt.name}/0",
                        label=ckpt.label or ckpt.name,
                        block_type=ckpt.block_type or "terminal",
                    )
                )
            res_cwd = ckpt.live_cwd or os.path.expanduser(ckpt.cwd or "~")
            kitty_rw = KittyGraphicsRewriter(
                allowed_roots=self._kitty_allowed_roots,
                executor=self._kitty_executor,
                on_async_result=lambda data, sname=ckpt.name: self._enqueue_kitty_result(sname, data),
            )
            sess = _PtySession(
                name=ckpt.name,
                entity_id=entity_id,
                block_id=block_id,
                block_type=ckpt.block_type or "terminal",
                provider=(ckpt.provider or "shell"),  # type: ignore[arg-type]
                cwd=ckpt.cwd or "~",
                resolved_cwd=res_cwd,
                cols=max(2, int(ckpt.cols or 120)),
                rows=max(1, int(ckpt.rows or 36)),
                pixel_w=int(ckpt.pixel_w or 0),
                pixel_h=int(ckpt.pixel_h or 0),
                role=ckpt.role,
                default_view=(ckpt.default_view or "terminal"),  # type: ignore[arg-type]
                node_ip=self.node_ip,
                command=list(ckpt.resume_argv),
                transport=None,
                proc=None,
                master_fd=None,
                status="dormant",
                pid=0,
                pgid=0,
                pid_start_ticks=0,
                shim_sock="",
                shim_pid=0,
                byte_seq=int(ckpt.checkpoint_byte_seq or 0),
                label=ckpt.label or ckpt.name,
                title=ckpt.title,
                live_cwd=res_cwd,
                fg_process=ckpt.fg_process,
                detected_provider=ckpt.detected_provider,
                provider_session_id=ckpt.bound_session_id,
                transcript_path=ckpt.bound_transcript_path,
                binding_confidence=ckpt.binding_confidence,
                first_prompt=ckpt.first_prompt,
                generated_title=ckpt.generated_title,
                title_source=ckpt.title_source,
                resume_binary=ckpt.resume_binary,
                resume_argv=list(ckpt.resume_argv),
                ring_max_bytes=self.ring_max_bytes,
                resize_lease_ttl=self.resize_lease_ttl,
                osc7577_token=generate_osc7577_token(),
                ephemeral=False,
                kitty_rewriter=kitty_rw,
            )
            if ckpt.viewport or ckpt.scrollback:
                try:
                    sess.vt.hydrate_from_snapshot(
                        cols=sess.cols,
                        rows=sess.rows,
                        viewport=ckpt.viewport,
                        scrollback=ckpt.scrollback,
                        mode_bits=ckpt.mode_bits,
                        cx=ckpt.cx,
                        cy=ckpt.cy,
                    )
                except Exception as exc:  # noqa: BLE001
                    self._log_daemon_error(f"_recover_immortal_sessions.dormant_hydrate({ckpt.name})", exc)
            sess.ring.advance_seq_floor(ckpt.ring_seq)
            self._sessions[ckpt.name] = sess
            self._restored_sessions.pop(ckpt.name, None)
            self._persist_session(sess)

    def _probe_session_foreground(
        self,
        sess: _PtySession,
        *,
        now_mono: float | None = None,
        emit_events: bool = True,
    ) -> None:
        """Probe live tcgetpgrp + /proc descendants + OSC 7 for *sess* and emit coalesced deltas."""
        if sess.status != "running" or sess.pid <= 0 or sess.transport is None:
            return
        cur_mono = time.monotonic() if now_mono is None else float(now_mono)
        fg_override = (
            sess.transport.probe_fg_pgid() if isinstance(sess.transport, ShimTransport) else None
        )
        res = probe_pty_foreground(
            None if isinstance(sess.transport, ShimTransport) else sess.master_fd,
            sess.root_pid,
            fg_pgid_override=fg_override,
            osc7_cwd=sess.osc7_cwd,
            osc7_host=sess.osc7_host,
            osc7_is_local=sess.osc7_is_local,
            osc7_updated_mono=sess.osc7.updated_mono,
            last_proc_cwd=sess._last_proc_cwd,
            last_proc_cwd_mono=sess._last_proc_cwd_mono,
            fallback_cwd=sess.live_cwd or sess.resolved_cwd or sess.cwd,
            now_mono=cur_mono,
        )
        sess._last_fg_probe_mono = cur_mono
        if res["proc_cwd"]:
            sess._last_proc_cwd = res["proc_cwd"]
            sess._last_proc_cwd_mono = res["proc_cwd_mono"]

        prev_cwd = sess.live_cwd
        prev_fg = (sess.fg_pid, sess.fg_process)

        sess.fg_pid = int(res["fg_pid"])
        sess.fg_pgid = int(res["fg_pgid"])
        sess.fg_process = str(res["fg_process"])
        sess.fg_cmdline = list(res["fg_cmdline"])
        sess.fg_start_ticks = int(res["fg_start_ticks"])
        sess.descendants = list(res["descendants"])

        new_cwd = str(res["live_cwd"] or "")
        if new_cwd and new_cwd != prev_cwd:
            sess.live_cwd = new_cwd
            if sess.fg_process != "ssh" or sess.osc7_is_local:
                sess.resolved_cwd = new_cwd
            if self._snapshot_dirty_since is None:
                self._snapshot_dirty_since = cur_mono
            if emit_events:
                cev = sess.meta_coalescer.push(
                    "cwd",
                    {
                        "type": "meta",
                        "kind": "cwd",
                        "session": sess.name,
                        "cwd": new_cwd,
                        "is_local": bool(sess.fg_process != "ssh" or sess.osc7_is_local),
                    },
                    now=cur_mono,
                )
                if cev is not None:
                    self._broadcast(sess, cev)

        new_fg = (sess.fg_pid, sess.fg_process)
        if emit_events and new_fg != prev_fg:
            fev = sess.meta_coalescer.push(
                "fg_process",
                {
                    "type": "meta",
                    "kind": "fg_process",
                    "session": sess.name,
                    "fg_pid": sess.fg_pid,
                    "fg_pgid": sess.fg_pgid,
                    "fg_process": sess.fg_process,
                    "fg_cmdline": list(sess.fg_cmdline),
                    "fg_start_ticks": sess.fg_start_ticks,
                },
                now=cur_mono,
            )
            if fev is not None:
                self._broadcast(sess, fev)

    def _tick_housekeeping(self) -> None:
        now_mono = time.monotonic()
        now_wall = time.time()

        # 1. Flush debounced snapshot (~1s after CWD/geometry change)
        if (
            self._snapshot_dirty_since is not None
            and (now_mono - self._snapshot_dirty_since) >= self.snapshot_debounce_s
        ):
            self._flush_snapshot_now()

        # 2. Quiet-PTY scheduling (>2s idle) + coalesced meta-event flush + live foreground/CWD probe
        probe_cwd = (now_mono - self._last_cwd_probe) >= 1.0
        if probe_cwd:
            self._last_cwd_probe = now_mono

        for sess in list(self._sessions.values()):
            if sess.status == "running" and not sess.quiet:
                if (now_mono - sess.last_io_mono) >= QUIET_PTY_IDLE_S:
                    sess.quiet = True
                    if sess._vt_dirty:
                        self._save_session_checkpoint(sess)

            # Periodic VtStore checkpointing for active dirty sessions
            if (
                sess.status == "running"
                and sess._vt_dirty
                and (now_mono - sess._last_vt_checkpoint_mono) >= VT_CHECKPOINT_INTERVAL_S
            ):
                self._save_session_checkpoint(sess)

            # Live foreground process + CWD tracking -> triggers coalesced meta events & snapshot
            if probe_cwd and sess.status == "running" and sess.pid > 0:
                self._probe_session_foreground(sess, now_mono=now_mono, emit_events=True)

            # Flush any due rate-limited meta-events (<=10/s)
            for meta_ev in sess.meta_coalescer.flush_due(now=now_mono):
                self._broadcast(sess, meta_ev)

            # Expire stale ownership reclaim slots
            sess.ownership.expire(now_wall)

            # P1-3: Evict any congested subscriber stuck above watermark for > backpressure_evict_s
            # so a single hung subscriber can NEVER freeze a PTY forever.
            evicted_any = False
            for conn in list(sess.subscribers):
                if conn.fd not in self._clients:
                    continue
                if len(conn.out_buf) >= CLIENT_BACKPRESSURE_WATERMARK:
                    if conn.backpressured_since is None:
                        conn.backpressured_since = now_mono
                    elif (now_mono - conn.backpressured_since) > self.backpressure_evict_s:
                        self._close_client(conn)
                        evicted_any = True
                else:
                    conn.backpressured_since = None
            if evicted_any:
                self._refresh_session_backpressure(sess)

        # 3. Reap expired undo-close hold buffer entries
        self._reap_undoable(now_wall)

        # 4. Evict expired blobs
        self.blobs.evict_expired(now_wall)

        # 5. Periodically sweep leaked shell-init temp rcfiles/directories
        if (now_mono - self._last_shell_init_sweep) >= _SHELL_INIT_SWEEP_INTERVAL_S:
            self._last_shell_init_sweep = now_mono
            _sweep_stale_shell_init(self.runtime_dir)

    def _acquire_daemon_lock(self) -> None:
        """Acquire a process-lifetime exclusive flock on ``daemon.lock``.

        Guarantees that a second PtyDaemon can NEVER unlink or hijack a live daemon's
        ``daemon.sock``. The FD is marked O_CLOEXEC so forked PTY child shells never
        inherit the lock; the kernel releases it automatically even on SIGKILL.
        """
        if self._owns_daemon_lock and self._lock_fd is not None:
            return
        self._prepare_runtime_dir()
        flags = os.O_CREAT | os.O_RDWR | getattr(os, "O_CLOEXEC", 0)
        fd = os.open(self.lock_path, flags, 0o600)
        try:
            try:
                os.set_inheritable(fd, False)
            except OSError:
                pass
            try:
                os.chmod(self.lock_path, 0o600)
            except OSError:
                pass
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except OSError as exc:
                if exc.errno in (errno.EAGAIN, errno.EACCES, errno.EWOULDBLOCK):
                    holder = _read_pidfile_int(self.lock_path) or _read_pidfile_int(self.pid_path)
                    raise PtyDaemonAlreadyRunningError(
                        f"PtyDaemon already running for {self.runtime_dir} (lock held by pid={holder})"
                    ) from exc
                raise

            # Backward-compat guard: refuse to hijack a live pre-upgrade PtyDaemon that
            # wrote daemon.pid before persistent flock support existed.
            existing_pid = _read_pidfile_int(self.pid_path)
            if (
                existing_pid is not None
                and existing_pid != os.getpid()
                and _is_live_pty_daemon_pid(existing_pid)
            ):
                raise PtyDaemonAlreadyRunningError(
                    f"PtyDaemon already running for {self.runtime_dir} (live pidfile pid={existing_pid})"
                )

            try:
                os.ftruncate(fd, 0)
                os.lseek(fd, 0, os.SEEK_SET)
                os.write(fd, f"{os.getpid()}\n".encode("utf-8"))
            except OSError:
                pass
            self._lock_fd = fd
            self._owns_daemon_lock = True
        except BaseException:
            try:
                fcntl.flock(fd, fcntl.LOCK_UN)
            except OSError:
                pass
            try:
                os.close(fd)
            except OSError:
                pass
            raise

    def _release_daemon_lock(self) -> None:
        fd = self._lock_fd
        self._lock_fd = None
        self._owns_daemon_lock = False
        if fd is not None:
            try:
                fcntl.flock(fd, fcntl.LOCK_UN)
            except OSError:
                pass
            try:
                os.close(fd)
            except OSError:
                pass

    def _bind_socket(self) -> None:
        if not (self._owns_daemon_lock and self._lock_fd is not None):
            self._acquire_daemon_lock()
        if os.path.exists(self.socket_path):
            try:
                os.unlink(self.socket_path)
            except OSError:
                pass
        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        srv.bind(self.socket_path)
        os.chmod(self.socket_path, 0o600)
        try:
            self._bound_sock_ino = os.stat(self.socket_path).st_ino
        except OSError:
            self._bound_sock_ino = None
        srv.listen(256)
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
        try:
            # P0-2 & P2-5: Acquire host-local daemon.lock and bind Unix socket FIRST
            # (before any non-critical GPFS seed reads) and keep inside try: so cleanup()
            # always frees selector/pipe/executor FDs on PtyDaemonAlreadyRunningError.
            self._acquire_daemon_lock()
            self._bind_socket()
            self._ensure_state_loaded()
            self._recover_immortal_sessions()
            try:
                if os.path.exists(self.reloading_marker_path):
                    os.unlink(self.reloading_marker_path)
            except OSError:
                pass
            if self._auto_restore_resume and self._restore_trust_rules and self._restored_intents:
                for sname in list(self._restored_intents.keys()):
                    if sname not in self._sessions:
                        try:
                            self._restore_session_from_snapshot(sname)
                        except Exception:  # noqa: BLE001
                            pass
            while not self._stop:
                select_timeout = self._compute_select_timeout()
                try:
                    events = self._selector.select(timeout=select_timeout)
                except InterruptedError:
                    continue
                except Exception as exc:  # noqa: BLE001
                    self._log_daemon_error("selector.select", exc)
                    time.sleep(0.05)
                    continue
                for key, mask in events:
                    kind, obj = key.data
                    try:
                        if kind == "accept":
                            self._accept_clients()
                        elif kind == "wakeup":
                            self._drain_kitty_results()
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
                    except Exception as exc:  # noqa: BLE001
                        self._log_daemon_error(f"event({kind})", exc)
                for tick_name, tick_fn in (
                    ("pending_writes", self._tick_pending_writes),
                    ("pending_kills", self._tick_pending_kills),
                    ("reap_children", self._reap_children),
                    ("housekeeping", self._tick_housekeeping),
                ):
                    try:
                        tick_fn()
                    except Exception as exc:  # noqa: BLE001
                        self._log_daemon_error(tick_name, exc)
        finally:
            self.cleanup()

    def _compute_select_timeout(self) -> float:
        timeout = 0.01 if self._pending_kills else 0.05
        now_mono = time.monotonic()
        for sess in self._sessions.values():
            if sess.pending_writes:
                rem = max(0.005, sess.pending_writes[0][0] - now_mono)
                if rem < timeout:
                    timeout = rem
        return timeout

    def _tick_pending_writes(self) -> None:
        now_mono = time.monotonic()
        for sess in list(self._sessions.values()):
            if not sess.pending_writes:
                continue
            if sess.master_fd is None or sess.status != "running":
                sess.pending_writes.clear()
                continue
            flushed_any = False
            while sess.pending_writes and sess.pending_writes[0][0] <= now_mono:
                _due, chunk = sess.pending_writes.popleft()
                sess.write_buf += chunk
                flushed_any = True
                # Flush a single due chunk at a time if the next chunk is scheduled later,
                # or after a standalone CR so consecutive submits never coalesce in one write.
                if chunk == b"\r":
                    break
            if flushed_any:
                self._on_pty_writable(sess)
                if sess.master_fd is not None and sess.write_buf:
                    self._update_pty_events(sess)

    @staticmethod
    def _log_daemon_error(where: str, exc: BaseException) -> None:
        try:
            sys.stderr.write(
                f"[native_pty] caught exception in {where}: {type(exc).__name__}: {exc}\n"
            )
            traceback.print_exc(file=sys.stderr)
            sys.stderr.flush()
        except OSError:
            pass

    def _resolve_reload_script(self) -> str:
        """Resolve the daemon script path for hot reload, preferring `current` over pinned `versions/<sha>`."""
        here = os.path.abspath(__file__)
        real_here = os.path.realpath(here)
        marker = f"{os.sep}versions{os.sep}"
        if marker in real_here:
            idx = real_here.rfind(marker)
            base_dir = real_here[:idx]
            rest = real_here[idx + len(marker) :]
            parts = rest.split(os.sep, 1)
            if len(parts) == 2 and parts[1]:
                cur_link = os.path.join(base_dir, "current")
                cand = os.path.join(cur_link, parts[1])
                try:
                    allowed_uids = (0, os.geteuid())
                    st_base = os.stat(base_dir)
                    st_link = os.lstat(cur_link)
                    if (
                        st_base.st_uid not in allowed_uids
                        or (st_base.st_mode & 0o022) != 0
                        or st_link.st_uid not in allowed_uids
                        or (not stat.S_ISLNK(st_link.st_mode) and (st_link.st_mode & 0o022) != 0)
                    ):
                        return here
                    real_versions = os.path.realpath(os.path.join(base_dir, "versions"))
                    real_cand = os.path.realpath(cand)
                    if (
                        os.path.commonpath([real_versions, real_cand]) == real_versions
                        and real_cand != real_versions
                    ):
                        st_cand = os.lstat(real_cand)
                        if (
                            stat.S_ISREG(st_cand.st_mode)
                            and st_cand.st_uid in allowed_uids
                            and (st_cand.st_mode & 0o022) == 0
                        ):
                            return cand
                except (OSError, ValueError):
                    pass
        return here

    def _spawn_replacement_daemon(self) -> bool:
        """Spawn the replacement PtyDaemon after releasing daemon.lock and unlinking our socket."""
        cmd = [
            sys.executable or "python3",
            "-I",
            self._resolve_reload_script(),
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
        if self._state_base_dir:
            cmd.extend(["--state-dir", self._state_base_dir])
        daemon_env = strip_internal_daemon_env(os.environ, keep_runtime_paths=True)
        log_path = os.path.join(self.runtime_dir, "daemon.log")
        try:
            with open(log_path, "ab") as log_f:
                subprocess.Popen(
                    cmd,
                    stdin=subprocess.DEVNULL,
                    stdout=log_f,
                    stderr=log_f,
                    env=daemon_env,
                    start_new_session=True,
                    close_fds=True,
                )
            return True
        except Exception as exc:  # noqa: BLE001
            self._log_daemon_error("_spawn_replacement_daemon", exc)
            try:
                if os.path.exists(self.reloading_marker_path):
                    os.unlink(self.reloading_marker_path)
            except OSError:
                pass
            return False

    def cleanup(self) -> None:
        # Always flush VtStore checkpoints & snapshot before exit (never clobbering if we didn't win lock).
        if self._state_loaded and (self._owns_daemon_lock or self._sessions):
            if not self._kill_on_shutdown:
                self._save_all_checkpoints(force=True)
            self._flush_snapshot_now()
        if self._kill_on_shutdown and self._sessions:
            try:
                self._kill_sessions_parallel(
                    list(self._sessions.keys()), remove=True, flush_snapshot=False
                )
            except Exception:  # noqa: BLE001
                pass
        elif self._sessions:
            # Detach shims without harming live children; clean up direct in-process test fixtures cleanly.
            direct_fixture_names: list[str] = []
            for sess in list(self._sessions.values()):
                if not self._owns_daemon_lock and sess.proc is not None and not isinstance(sess.transport, ShimTransport):
                    direct_fixture_names.append(sess.name)
                    continue
                try:
                    self._close_master_fd(sess)
                except Exception:  # noqa: BLE001
                    pass
                try:
                    sess.vt.close()
                except Exception:  # noqa: BLE001
                    pass
            if direct_fixture_names:
                try:
                    self._kill_sessions_parallel(
                        direct_fixture_names, remove=True, flush_snapshot=False
                    )
                except Exception:  # noqa: BLE001
                    pass
            self._sessions.clear()
            self._fd_to_session.clear()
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
        if self._wakeup_r is not None:
            try:
                self._selector.unregister(self._wakeup_r)
            except Exception:  # noqa: BLE001
                pass
            try:
                os.close(self._wakeup_r)
            except OSError:
                pass
            self._wakeup_r = None
        if self._wakeup_w is not None:
            try:
                os.close(self._wakeup_w)
            except OSError:
                pass
            self._wakeup_w = None
        try:
            self._kitty_executor.shutdown(wait=False, cancel_futures=True)
        except Exception:  # noqa: BLE001
            pass
        try:
            self._bg_writer.stop(
                flush=bool(self._owns_daemon_lock and self._state_loaded), timeout=2.0
            )
        except Exception:  # noqa: BLE001
            pass
        try:
            self._selector.close()
        except Exception:  # noqa: BLE001
            pass
        should_respawn = self._reload_respawn
        self._reload_respawn = False
        if self._owns_daemon_lock:
            # Inode-checked socket unlink: an exiting old daemon can NEVER unlink a newly bound replacement's socket!
            try:
                if os.path.exists(self.socket_path):
                    cur_ino = os.stat(self.socket_path).st_ino
                    if self._bound_sock_ino is None or cur_ino == self._bound_sock_ino:
                        os.unlink(self.socket_path)
            except OSError:
                pass
            try:
                recorded = _read_pidfile_int(self.pid_path)
                if (recorded is None or recorded == os.getpid()) and os.path.exists(self.pid_path):
                    os.unlink(self.pid_path)
            except OSError:
                pass
            if not should_respawn:
                try:
                    if os.path.exists(self.reloading_marker_path):
                        os.unlink(self.reloading_marker_path)
                except OSError:
                    pass
        self._release_daemon_lock()
        if should_respawn:
            self._spawn_replacement_daemon()

    # ------------------------------------------------------------------ selector helpers & backpressure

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
        mask = 0
        if not sess.backpressured:
            mask |= selectors.EVENT_READ
        has_shim_pending = (
            isinstance(sess.transport, ShimTransport) and sess.transport.has_pending_write()
        )
        if sess.write_buf or sess.vt_reply_queue.buffered_bytes > 0 or has_shim_pending:
            mask |= selectors.EVENT_WRITE
        if mask == 0:
            # Keep registered with EVENT_WRITE off; re-enabled once any client drains
            try:
                self._selector.unregister(sess.master_fd)
            except (KeyError, ValueError, OSError):
                pass
            return
        try:
            self._selector.modify(sess.master_fd, mask, ("pty", sess))
        except KeyError:
            try:
                self._selector.register(sess.master_fd, mask, ("pty", sess))
            except (ValueError, OSError):
                pass
        except (ValueError, OSError):
            pass

    def _refresh_session_backpressure(self, sess: _PtySession) -> None:
        """Apply authoritative backpressure ONLY when ALL connected subscribers are congested.

        If at least one healthy subscriber exists (or a new client attaches), immediately
        resume reading from the PTY so a slow/sleeping client NEVER stalls active clients.
        """
        subs = [c for c in sess.subscribers if c.fd in self._clients]
        if not subs:
            if sess.backpressured:
                sess.backpressured = False
                self._update_pty_events(sess)
            return

        if not sess.backpressured:
            if all(len(c.out_buf) >= CLIENT_BACKPRESSURE_WATERMARK for c in subs):
                sess.backpressured = True
                self._update_pty_events(sess)
        else:
            if any(len(c.out_buf) < CLIENT_BACKPRESSURE_LOW_WATER for c in subs):
                sess.backpressured = False
                self._update_pty_events(sess)

    def _queue_json(self, conn: _ClientConn, obj: dict[str, Any]) -> None:
        if conn.fd not in self._clients:
            return
        line = (json.dumps(obj, ensure_ascii=False) + "\n").encode("utf-8")
        if len(conn.out_buf) + len(line) > DEFAULT_STREAM_OUTBUF_MAX:
            # Drop slow/stuck stream consumer rather than growing daemon memory unboundedly.
            self._close_client(conn)
            return
        conn.out_buf += line
        if (
            conn.mode == "stream"
            and len(conn.out_buf) >= CLIENT_BACKPRESSURE_WATERMARK
            and conn.backpressured_since is None
        ):
            conn.backpressured_since = time.monotonic()
        self._update_client_events(conn)

    def _broadcast(self, sess: _PtySession, obj: dict[str, Any]) -> None:
        if not sess.subscribers:
            return
        line = (json.dumps(obj, ensure_ascii=False) + "\n").encode("utf-8")
        now_mono = time.monotonic()
        for conn in list(sess.subscribers):
            if conn.fd not in self._clients:
                try:
                    sess.subscribers.remove(conn)
                except ValueError:
                    pass
                continue
            if len(conn.out_buf) + len(line) > DEFAULT_STREAM_OUTBUF_MAX:
                # Slow client exceeded 8 MiB hard cap: disconnect it without affecting healthy peers.
                self._close_client(conn)
                continue
            conn.out_buf += line
            if (
                len(conn.out_buf) >= CLIENT_BACKPRESSURE_WATERMARK
                and conn.backpressured_since is None
            ):
                conn.backpressured_since = now_mono
            self._update_client_events(conn)
        self._refresh_session_backpressure(sess)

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
                if conn.client_id:
                    # Do NOT revoke ownership if the same client_id already reconnected on a new stream!
                    still_connected = any(
                        c.client_id == conn.client_id and c.fd in self._clients
                        for c in sess.subscribers
                    )
                    if not still_connected:
                        if sess.resize_owner == conn.client_id:
                            sess.resize_owner = ""
                            sess.resize_owner_ts = 0.0
                        own_res = sess.ownership.on_disconnect(conn.client_id)
                        if own_res.get("geometry_applied") and own_res.get("cols") and own_res.get("rows"):
                            self._apply_session_geometry(
                                sess,
                                own_res["cols"],
                                own_res["rows"],
                                pixel_w=own_res.get("pixel_w", 0),
                                pixel_h=own_res.get("pixel_h", 0),
                                owner=own_res.get("owner_client_id", ""),
                            )
                self._refresh_session_backpressure(sess)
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
        if len(conn.in_buf) + len(chunk) > MAX_CLIENT_INBUF_BYTES:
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
            if len(conn.out_buf) < CLIENT_BACKPRESSURE_WATERMARK:
                conn.backpressured_since = None
            if conn.session_name:
                sess = self._sessions.get(conn.session_name)
                if sess is not None and sess.backpressured:
                    self._refresh_session_backpressure(sess)
        if not conn.out_buf:
            if conn.close_after_flush:
                self._close_client(conn)
            else:
                self._update_client_events(conn)

    # ------------------------------------------------------------------ PTY I/O

    def _activity_event_payload(self, sess: _PtySession) -> dict[str, Any]:
        skey = f"{self.node_ip}/{sess.name}"
        return {
            "type": "activity",
            "session": sess.name,
            "node_ip": self.node_ip,
            "session_key": skey,
            "records": [
                r.to_dict(session_key=skey, node_ip=self.node_ip, name=sess.name)
                for r in sess.osc7501.records()
            ],
        }

    def _broadcast_activity(
        self, sess: _PtySession, *, immediate: bool = False, now_mono: float | None = None
    ) -> None:
        payload = self._activity_event_payload(sess)
        if immediate:
            sess.meta_coalescer.cancel("activity")
            self._broadcast(sess, payload)
            return
        ev = sess.meta_coalescer.push(
            "activity", payload, now=time.monotonic() if now_mono is None else now_mono
        )
        if ev is not None:
            self._broadcast(sess, ev)

    def _inspect_pty_output(self, sess: _PtySession, chunk: bytes) -> None:
        """Feed PTY output into authoritative VtEngine, OSC 7, OSC 7501, OSC 7577 & meta coalescer."""
        now_mono = time.monotonic()

        # 0. Authoritative server-side VtEngine state update + detached query auto-replies
        try:
            sess.vt.feed(chunk)
            vt_replies = sess.vt.pending_device_replies()
            if vt_replies and len(sess.subscribers) == 0:
                enqueued = False
                for reply in vt_replies:
                    if sess.vt_reply_queue.enqueue(reply):
                        enqueued = True
                if enqueued:
                    self._update_pty_events(sess)
        except Exception as exc:  # noqa: BLE001
            self._log_daemon_error(f"_inspect_pty_output.vt({sess.name})", exc)

        # 1. OSC 7501 Program Status + probe replies (including OSC 133;A clear signals!)
        try:
            recs = sess.osc7501.feed_bytes(chunk)
            for reply in sess.osc7501.consume_probe_replies():
                if sess.vt_reply_queue.enqueue(reply):
                    self._update_pty_events(sess)
            if recs:
                has_clear = any(r.state == "clear" for r in recs)
                self._broadcast_activity(sess, immediate=has_clear, now_mono=now_mono)
        except Exception as exc:  # noqa: BLE001
            self._log_daemon_error(f"_inspect_pty_output.osc7501({sess.name})", exc)

        # 2. OSC 7577 Program Resume (token-verified)
        try:
            intent = sess.osc7577.feed_bytes(chunk)
            if intent is not None:
                if self._snapshot_dirty_since is None:
                    self._snapshot_dirty_since = now_mono
        except Exception as exc:  # noqa: BLE001
            self._log_daemon_error(f"_inspect_pty_output.osc7577({sess.name})", exc)

        # 3. OSC 7 working directory updates (local & remote SSH)
        try:
            osc7_recs = sess.osc7.feed_bytes(chunk, now_mono=now_mono)
            if osc7_recs:
                latest = osc7_recs[-1]
                sess.osc7_cwd = latest.path
                sess.osc7_host = latest.host
                sess.osc7_is_local = latest.is_local
                if (latest.is_local or sess.fg_process == "ssh") and latest.path != sess.live_cwd:
                    sess.live_cwd = latest.path
                    if latest.is_local:
                        sess.resolved_cwd = latest.path
                    if self._snapshot_dirty_since is None:
                        self._snapshot_dirty_since = now_mono
                    cev = sess.meta_coalescer.push(
                        "cwd",
                        {
                            "type": "meta",
                            "kind": "cwd",
                            "session": sess.name,
                            "cwd": latest.path,
                            "host": latest.host,
                            "is_local": latest.is_local,
                        },
                        now=now_mono,
                    )
                    if cev is not None:
                        self._broadcast(sess, cev)
        except Exception as exc:  # noqa: BLE001
            self._log_daemon_error(f"_inspect_pty_output.osc7({sess.name})", exc)

        # 4. Title changes (OSC 0 / OSC 2 via streaming VtEngine + inline regex) coalesced <=10/s
        try:
            last_title: str | None = None
            if sess.vt.title and sess.vt.title != sess.title:
                last_title = sess.vt.title
            elif b"\x1b]" in chunk:
                for m in _OSC_TITLE_RE.finditer(chunk):
                    last_title = m.group(2).decode("utf-8", errors="replace").strip()
            if last_title is not None and last_title != sess.title:
                sess.title = last_title
                tev = sess.meta_coalescer.push(
                    "title",
                    {"type": "meta", "kind": "title", "session": sess.name, "title": last_title},
                    now=now_mono,
                )
                if tev is not None:
                    self._broadcast(sess, tev)
        except Exception as exc:  # noqa: BLE001
            self._log_daemon_error(f"_inspect_pty_output.title({sess.name})", exc)

        # 5. Standalone BEL (\x07 not ending an OSC sequence) coalesced <=10/s
        try:
            if b"\x07" in chunk and b"\x1b]" not in chunk:
                bev = sess.meta_coalescer.push(
                    "bell",
                    {"type": "meta", "kind": "bell", "session": sess.name, "ts": time.time()},
                    now=now_mono,
                )
                if bev is not None:
                    self._broadcast(sess, bev)
        except Exception as exc:  # noqa: BLE001
            self._log_daemon_error(f"_inspect_pty_output.bell({sess.name})", exc)

    def _on_pty_readable(self, sess: _PtySession) -> None:
        fd = sess.master_fd
        transport = sess.transport
        if fd is None or transport is None or sess.backpressured:
            return
        chunks, eof, exit_code = transport.read_chunks(max_bytes=262144)
        for end_seq, chunk in chunks:
            sess.byte_seq = max(sess.byte_seq, int(end_seq))
            if not chunk:
                continue
            sess.last_io_mono = time.monotonic()
            sess.quiet = False
            sess._vt_dirty = True

            # REX-11: Kitty graphics t=f/t=s safe inline zlib rewrite
            chunk = sess.kitty_rewriter.feed(chunk)
            if not chunk:
                continue

            self._inspect_pty_output(sess, chunk)
            ev = sess.ring.append_output(chunk)
            self._broadcast(sess, ev.to_wire(replay=False))
        if eof:
            self._handle_pty_eof(sess, exit_code=exit_code)

    def _on_pty_writable(self, sess: _PtySession) -> None:
        fd = sess.master_fd
        transport = sess.transport
        if fd is None or transport is None:
            return
        if isinstance(transport, ShimTransport) and transport.has_pending_write():
            try:
                transport.flush_writes()
            except OSError:
                self._handle_pty_eof(sess)
                return
        if not sess.write_buf and sess.vt_reply_queue.buffered_bytes > 0:
            sess.write_buf += sess.vt_reply_queue.drain(65536)
        if sess.write_buf:
            try:
                written = transport.write_bytes(bytes(sess.write_buf))
            except BlockingIOError:
                return
            except OSError:
                self._handle_pty_eof(sess)
                return
            if written > 0:
                sess.last_io_mono = time.monotonic()
                sess.quiet = False
                del sess.write_buf[:written]
        has_shim_pending = isinstance(transport, ShimTransport) and transport.has_pending_write()
        if not sess.write_buf and sess.vt_reply_queue.buffered_bytes == 0 and not has_shim_pending:
            self._update_pty_events(sess)
        elif has_shim_pending:
            self._update_pty_events(sess)

    def _unregister_pty_fd(self, sess: _PtySession) -> int | None:
        fd = sess.master_fd
        if fd is None:
            return None
        sess.master_fd = None
        self._fd_to_session.pop(fd, None)
        try:
            self._selector.unregister(fd)
        except Exception:  # noqa: BLE001
            pass
        return fd

    def _close_master_fd(self, sess: _PtySession) -> None:
        fd = self._unregister_pty_fd(sess)
        if sess.transport is not None:
            try:
                sess.transport.detach()
            except Exception:  # noqa: BLE001
                pass
        elif fd is not None:
            try:
                os.close(fd)
            except OSError:
                pass

    def _finalize_session_exit(self, sess: _PtySession, code: int) -> None:
        sess.pending_writes.clear()
        if sess.transport is not None:
            try:
                sess.transport.ack_exit()
            except Exception:  # noqa: BLE001
                pass
        self._close_master_fd(sess)
        if sess._reaped or sess.status == "exited":
            return
        sess._reaped = True
        sess.exit_code = int(code)
        cleared_act = sess.osc7501.on_process_exit(sess.exit_code)
        if cleared_act:
            self._broadcast_activity(sess, immediate=True)
        ev = sess.ring.append_exit(sess.exit_code)
        if sess.status != "undoable":
            sess.status = "exited"
            self._broadcast(sess, ev.to_wire(replay=False))
            self._persist_session(sess)
            self.vt_store.remove(sess.name)

    def _reattach_live_shim(self, sess: _PtySession) -> bool:
        """Attempt immediate re-attach to a live shim socket after unexpected EOF/disconnect."""
        if not sess.shim_sock:
            return False
        try:
            transport, replay_chunks, ack = attach_shim(
                sess.shim_sock, since_byte_seq=sess.byte_seq, timeout=1.5
            )
        except Exception as exc:  # noqa: BLE001
            self._log_daemon_error(f"_reattach_live_shim({sess.name})", exc)
            return False

        if sess.master_fd is not None:
            self._close_master_fd(sess)
        sess.transport = transport
        sess.master_fd = transport.io_fd
        if transport.pid > 0:
            sess.pid = int(transport.pid)
        if transport.pgid > 0:
            sess.pgid = int(transport.pgid)
        if transport.pid_start_ticks > 0:
            sess.pid_start_ticks = int(transport.pid_start_ticks)
        if transport.shim_pid > 0:
            sess.shim_pid = int(transport.shim_pid)

        for end_seq, chunk in replay_chunks:
            sess.byte_seq = max(sess.byte_seq, int(end_seq))
            if not chunk:
                continue
            sess.last_io_mono = time.monotonic()
            sess.quiet = False
            sess._vt_dirty = True
            rewritten = sess.kitty_rewriter.feed(chunk)
            if not rewritten:
                continue
            self._inspect_pty_output(sess, rewritten)
            ev = sess.ring.append_output(rewritten)
            self._broadcast(sess, ev.to_wire(replay=False))

        sess.byte_seq = max(
            sess.byte_seq,
            int(transport.byte_seq),
            int(ack.get("head_byte_seq") or 0),
        )

        if not ack.get("alive", True):
            ec = ack.get("exit_code")
            self._finalize_session_exit(sess, 0 if ec is None else int(ec))
            return True

        if sess.master_fd is not None:
            self._fd_to_session[sess.master_fd] = sess
            self._update_pty_events(sess)
        return True

    def _handle_pty_eof(self, sess: _PtySession, *, exit_code: int | None = None) -> None:
        if sess._reaped or sess.status in ("exited", "dormant") or sess.name in self._pending_kill_names:
            self._close_master_fd(sess)
            return
        code = exit_code
        if code is None and sess.transport is not None:
            code = sess.transport.poll_exit()
        if code is None and sess.proc is not None:
            code = sess.proc.poll()
        if code is None:
            was_shim = isinstance(sess.transport, ShimTransport)
            self._close_master_fd(sess)
            if was_shim:
                meta = probe_shim_meta(sess.shim_sock, timeout=0.5) if sess.shim_sock else None
                child_alive = is_same_process(sess.pid, sess.pid_start_ticks)
                if sess.shim_sock and (meta is not None or child_alive):
                    if self._reattach_live_shim(sess):
                        return
                    meta = probe_shim_meta(sess.shim_sock, timeout=0.5)
                    child_alive = is_same_process(sess.pid, sess.pid_start_ticks)
                if meta is not None and not meta.get("alive", True):
                    ec = meta.get("exit_code")
                    self._finalize_session_exit(sess, 0 if ec is None else int(ec))
                    return
                if not child_alive:
                    self._finalize_session_exit(sess, -signal.SIGKILL)
                    return
            # Non-blocking: let _reap_children() observe the child's actual exit code on next tick.
            return
        self._finalize_session_exit(sess, int(code))

    def _reap_children(self) -> None:
        now_mono = time.monotonic()
        for sess in list(self._sessions.values()):
            if (
                sess._reaped
                or sess.status in ("exited", "dormant")
                or sess.name in self._pending_kill_names
            ):
                continue
            code = (
                sess.proc.poll()
                if sess.proc is not None
                else (sess.transport.poll_exit() if sess.transport is not None else None)
            )
            if code is not None:
                if sess.master_fd is not None and sess.transport is not None:
                    # P1-3: Cap drain loop to 256 KiB per tick before closing master_fd.
                    chunks, _eof, _ec = sess.transport.read_chunks(max_bytes=MAX_REAP_DRAIN_BYTES)
                    for end_seq, chunk in chunks:
                        sess.byte_seq = max(sess.byte_seq, int(end_seq))
                        if not chunk:
                            continue
                        sess._vt_dirty = True
                        chunk = sess.kitty_rewriter.feed(chunk)
                        if chunk:
                            self._inspect_pty_output(sess, chunk)
                            ev = sess.ring.append_output(chunk)
                            self._broadcast(sess, ev.to_wire(replay=False))
                self._finalize_session_exit(sess, int(code))
            elif (
                sess.status == "running"
                and (sess.shim_sock or isinstance(sess.transport, ShimTransport))
                and (sess.transport is None or sess.master_fd is None)
            ):
                last_probe = float(getattr(sess, "_last_reattach_probe_mono", 0.0))
                if (now_mono - last_probe) < 0.25:
                    continue
                sess._last_reattach_probe_mono = now_mono  # type: ignore[attr-defined]
                meta = probe_shim_meta(sess.shim_sock, timeout=0.3) if sess.shim_sock else None
                if meta is not None:
                    if not self._reattach_live_shim(sess) and not meta.get("alive", True):
                        ec = meta.get("exit_code")
                        self._finalize_session_exit(sess, 0 if ec is None else int(ec))
                elif not is_same_process(sess.pid, sess.pid_start_ticks):
                    self._finalize_session_exit(sess, -signal.SIGKILL)

    def _reap_undoable(self, now: float | None = None) -> None:
        cur = time.time() if now is None else float(now)
        expired = [
            s.name
            for s in self._sessions.values()
            if (
                s.status == "undoable"
                and s.undo_expires_at > 0
                and cur >= s.undo_expires_at
                and s.name not in self._pending_kill_names
            )
        ]
        if expired:
            self._start_kill_sessions_parallel(expired, remove=True)

    def _compute_session_mode_bits(self, sess: _PtySession) -> int:
        """Combine authoritative VtEngine mode bits with live termios canonical/echo bit."""
        vt_bits = sess.vt.mode_bits()
        if sess.status == "dormant":
            return vt_bits
        if sess.transport is not None:
            if isinstance(sess.transport, ShimTransport):
                # Force live termios probe so password prompts (stty -echo) never read stale cached bits.
                sess.transport._last_meta_probe = 0.0
            tty_bits = sess.transport.probe_mode_bits()
        else:
            tty_bits = probe_pty_mode_bits(sess.master_fd)
        return (vt_bits & ~MODE_CANONICAL_ECHO) | (tty_bits & MODE_CANONICAL_ECHO)

    def _build_session_snapshot_response(
        self,
        sess: _PtySession,
        *,
        include_scrollback: bool,
        compress: bool,
        fmt: str,
        max_sb: int,
        recovery: bool = False,
    ) -> dict[str, Any]:
        cx, cy = sess.vt.cursor
        mode_bits = self._compute_session_mode_bits(sess)
        # Keep total JSON response strictly below DEFAULT_STREAM_OUTBUF_MAX (8 MiB)
        # even when scrollback has heavy ANSI escape expansion (\x1b -> \u001b) and
        # appears in scrollback + scrollback_b64 + snapshot_b64.
        safe_wire_budget = DEFAULT_STREAM_OUTBUF_MAX - 65536
        eff_max_sb = max(0, min(int(max_sb), DEFAULT_STREAM_OUTBUF_MAX // 4)) if include_scrollback else 0
        scrollback_truncated = False

        if include_scrollback and eff_max_sb > 0:
            viewport_b, scrollback_b = sess.vt.serialize_viewport_and_scrollback(
                max_scrollback_bytes=eff_max_sb
            )
            if eff_max_sb < int(max_sb):
                scrollback_truncated = len(scrollback_b) >= eff_max_sb
        else:
            viewport_b = sess.vt.serialize_vt_snapshot(include_scrollback=False)
            scrollback_b = b""

        def _assemble(vp: bytes, sb: bytes, truncated_flag: bool) -> dict[str, Any]:
            if fmt == "ghostsnp":
                snap_bytes = encode_ghostsnp(
                    sess.cols,
                    sess.rows,
                    cx,
                    cy,
                    mode_bits,
                    vp,
                    sb,
                    compress=compress,
                )
            else:
                snap_bytes = encode_snapshot(
                    sess.cols,
                    sess.rows,
                    cx,
                    cy,
                    mode_bits,
                    vp,
                    sb,
                    compress=compress,
                )
            out: dict[str, Any] = {
                "ok": True,
                "name": sess.name,
                "status": sess.status,
                "dormant": sess.status == "dormant",
                "provider": sess.provider,
                "detected_provider": sess.detected_provider,
                "bound_session_id": sess.provider_session_id,
                "cwd": sess.live_cwd or sess.cwd,
                "seq": sess.ring.seq,
                "cols": sess.cols,
                "rows": sess.rows,
                "cx": cx,
                "cy": cy,
                "mode_bits": mode_bits,
                "alt_screen": sess.vt.in_alt_screen,
                "cursor_visible": sess.vt.cursor_visible,
                "mouse_any": bool(sess.vt.mouse_mode),
                "mouse_sgr": sess.vt.mouse_sgr,
                "bracketed_paste": sess.vt.bracketed_paste,
                "canonical_echo": bool(mode_bits & MODE_CANONICAL_ECHO),
                "kitty_kb_flags": sess.vt.kitty_kb_flags,
                "mode_2026": sess.vt.mode_2026,
                "mode_2027": sess.vt.mode_2027,
                "ground_state": sess.vt.is_ground_state(),
                "vt_backend": sess.vt.backend_name,
                "format": fmt,
                "compressed": compress,
                "viewport": vp.decode("utf-8", errors="replace"),
                "scrollback": sb.decode("utf-8", errors="replace"),
                "viewport_b64": base64.b64encode(vp).decode("ascii"),
                "scrollback_b64": base64.b64encode(sb).decode("ascii"),
                "snapshot_b64": base64.b64encode(snap_bytes).decode("ascii"),
            }
            if truncated_flag:
                out["scrollback_truncated"] = True
            if recovery:
                out["recovery"] = True
            return out

        resp = _assemble(viewport_b, scrollback_b, scrollback_truncated)
        # Verify final JSON wire size fits safely under DEFAULT_STREAM_OUTBUF_MAX.
        # If ANSI escapes caused expansion above budget, iteratively shrink scrollback from the front.
        for _ in range(4):
            wire_len = len((json.dumps(resp, ensure_ascii=False) + "\n").encode("utf-8"))
            if wire_len <= safe_wire_budget or not scrollback_b:
                break
            scrollback_truncated = True
            keep_ratio = max(0.0, (safe_wire_budget - 131072) / float(max(1, wire_len)))
            new_sb_len = int(len(scrollback_b) * keep_ratio * 0.85)
            if new_sb_len <= 1024:
                scrollback_b = b""
            else:
                trimmed = _trim_front_escape_safe(scrollback_b, new_sb_len)
                nl = trimmed.find(b"\n")
                scrollback_b = trimmed[nl + 1 :] if (nl != -1 and nl + 1 < len(trimmed)) else trimmed
            resp = _assemble(viewport_b, scrollback_b, scrollback_truncated)
        return resp

    def _refresh_stale_foreground(self, sess: _PtySession, *, min_age_s: float = 0.1) -> None:
        if sess.status != "running" or sess.pid <= 0:
            return
        now_mono = time.monotonic()
        if (now_mono - sess._last_fg_probe_mono) >= min_age_s:
            self._probe_session_foreground(sess, now_mono=now_mono, emit_events=True)

    # ------------------------------------------------------------------ RPC operations

    def _handle_request(self, conn: _ClientConn, req: dict[str, Any]) -> None:
        op = str(req.get("op") or "")
        try:
            if op == "ping":
                quiet_n = sum(1 for s in self._sessions.values() if s.quiet)
                undo_n = sum(1 for s in self._sessions.values() if s.status == "undoable")
                dormant_n = sum(1 for s in self._sessions.values() if s.status == "dormant")
                self._queue_json(
                    conn,
                    {
                        "ok": True,
                        "pid": os.getpid(),
                        "started_at": self.started_at,
                        "sessions": len(self._sessions) - undo_n,
                        "dormant_sessions": dormant_n,
                        "undoable_sessions": undo_n,
                        "quiet_sessions": quiet_n,
                        "restored_sessions": len(self._restored_sessions),
                        "shim_mode": self._should_use_shim(),
                        "supports_reload": True,
                        "runtime_dir": self.runtime_dir,
                        "state_dir": self.state_dir,
                    },
                )
            elif op == "list":
                include_undoable = bool(req.get("include_undoable", False))
                sessions_out: list[dict[str, Any]] = []
                for s in self._sessions.values():
                    if not include_undoable and s.status == "undoable":
                        continue
                    self._refresh_stale_foreground(s)
                    sessions_out.append(s.to_meta_dict())
                self._queue_json(
                    conn,
                    {
                        "ok": True,
                        "sessions": sessions_out,
                    },
                )
            elif op == "restored_sessions":
                self._queue_json(
                    conn,
                    {"ok": True, "sessions": dict(self._restored_sessions)},
                )
            elif op == "info":
                name = str(req.get("name") or req.get("session") or "")
                sess = self._find_session(name)
                if sess is None or sess.status == "undoable":
                    self._queue_json(conn, {"ok": False, "error": f"session {name!r} not found"})
                else:
                    self._refresh_stale_foreground(sess)
                    self._queue_json(conn, {"ok": True, "session": sess.to_meta_dict()})
            elif op == "create":
                sess = self._create_session(req)
                self._queue_json(conn, {"ok": True, "session": sess.to_meta_dict()})
            elif op in ("write", "write_atomic"):
                name = str(req.get("name") or req.get("session") or conn.session_name or "")
                data_b64 = str(req.get("data_b64") or "")
                data = base64.b64decode(data_b64.encode("ascii")) if data_b64 else b""
                submit = bool(req.get("submit", False))
                bracketed = bool(req.get("bracketed_paste", False))
                raw_delay = req.get("submit_delay_ms")
                submit_delay_ms = int(raw_delay) if raw_delay is not None else None
                sess_w = self._find_session(name)
                if sess_w is not None and sess_w.status == "dormant":
                    if bool(req.get("auto_wake", False)):
                        wake_res = self._wake_session(sess_w.name, req)
                        if not wake_res.get("ok"):
                            if conn.mode != "stream":
                                self._queue_json(conn, wake_res)
                            return
                    else:
                        if conn.mode != "stream":
                            self._queue_json(
                                conn,
                                {"ok": False, "error": "session_dormant", "dormant": True},
                            )
                        return
                n = self._write_session(
                    name,
                    data,
                    submit=submit,
                    bracketed_paste=bracketed,
                    submit_delay_ms=submit_delay_ms,
                )
                if conn.mode != "stream":
                    self._queue_json(conn, {"ok": True, "written": n})
            elif op == "resize":
                name = str(req.get("name") or req.get("session") or conn.session_name or "")
                cols = int(req.get("cols") or 0)
                rows = int(req.get("rows") or 0)
                pixel_w = int(req.get("pixel_w") or 0)
                pixel_h = int(req.get("pixel_h") or 0)
                owner = _clamp_utf8(str(req.get("owner") or conn.client_id or ""), MAX_CLIENT_ID_BYTES)
                force = bool(req.get("force", False))
                res = self._resize_session(
                    name, cols, rows, pixel_w=pixel_w, pixel_h=pixel_h, owner=owner, force=force
                )
                if conn.mode != "stream":
                    self._queue_json(conn, res)
            elif op == "release_resize":
                name = str(req.get("name") or req.get("session") or conn.session_name or "")
                owner = _clamp_utf8(str(req.get("owner") or conn.client_id or ""), MAX_CLIENT_ID_BYTES)
                res = self._release_resize(name, owner)
                if conn.mode != "stream":
                    self._queue_json(conn, res)
            elif op in ("own_block", "pty_own_block", "disown_block", "pty_disown_block"):
                name = str(req.get("session") or req.get("name") or conn.session_name or "")
                client_id = _clamp_utf8(str(req.get("client_id") or conn.client_id or ""), MAX_CLIENT_ID_BYTES)
                action = "disown" if "disown" in op else str(req.get("action") or "take")
                cols = int(req.get("cols") or 0)
                rows = int(req.get("rows") or 0)
                pixel_w = int(req.get("pixel_w") or 0)
                pixel_h = int(req.get("pixel_h") or 0)
                res = self._own_block(
                    name,
                    client_id=client_id,
                    action=action,
                    cols=cols,
                    rows=rows,
                    pixel_w=pixel_w,
                    pixel_h=pixel_h,
                )
                if conn.mode != "stream":
                    self._queue_json(conn, res)
            elif op in ("client_disconnect", "pty_client_disconnect"):
                client_id = _clamp_utf8(str(req.get("client_id") or ""), MAX_CLIENT_ID_BYTES)
                grace_s = float(req.get("grace_s", DEFAULT_OWNERSHIP_GRACE_S))
                res = self._client_disconnect(client_id, grace_s=grace_s)
                self._queue_json(conn, res)
            elif op in ("client_reconnect", "pty_client_reconnect"):
                client_id = _clamp_utf8(str(req.get("client_id") or ""), MAX_CLIENT_ID_BYTES)
                res = self._client_reconnect(client_id)
                self._queue_json(conn, res)
            elif op == "kill":
                name = str(req.get("name") or req.get("session") or "")
                remove = bool(req.get("remove", True))
                undoable = int(req.get("undoable_for_secs") or 0)
                if undoable > 0:
                    res = self._soft_close_session(name, undoable_for_secs=undoable)
                    self._queue_json(conn, res)
                else:
                    self._start_kill_sessions_parallel(
                        [name],
                        remove=remove,
                        reply_conn=conn,
                        reply_builder=lambda r, n=name: {
                            "ok": bool(r.get(n, False)),
                            "name": n,
                            "killed": bool(r.get(n, False)),
                        },
                    )
            elif op == "kill_many":
                names = [str(n) for n in (req.get("names") or [])]
                remove = bool(req.get("remove", True))
                self._start_kill_sessions_parallel(
                    names,
                    remove=remove,
                    reply_conn=conn,
                    reply_builder=lambda r: {"ok": True, "results": r},
                )
            elif op in ("close", "pty_close"):
                name = str(req.get("session") or req.get("name") or "")
                raw_secs = req.get("undoable_for_secs")
                secs = DEFAULT_UNDOABLE_SECS if raw_secs is None else int(raw_secs)
                clamped = max(0, min(MAX_UNDOABLE_SECS, secs))
                if clamped == 0:
                    sess = self._find_session(name)
                    if sess is None:
                        self._queue_json(conn, {"ok": False, "error": f"session {name!r} not found"})
                    else:
                        sname = sess.name
                        self._start_kill_sessions_parallel(
                            [sname],
                            remove=True,
                            reply_conn=conn,
                            reply_builder=lambda r, n=sname: {
                                "ok": bool(r.get(n, False)),
                                "name": n,
                                "killed": bool(r.get(n, False)),
                                "undoable": False,
                                "undoable_for_secs": 0,
                            },
                        )
                else:
                    res = self._soft_close_session(name, undoable_for_secs=clamped)
                    self._queue_json(conn, res)
            elif op in ("undo_close", "pty_undo_close"):
                target = str(req.get("undo_id") or req.get("session") or req.get("name") or "")
                res = self._undo_close_session(target)
                self._queue_json(conn, res)
            elif op in ("list_undoable", "pty_list_undoable"):
                self._reap_undoable()
                self._queue_json(conn, {"ok": True, "entries": self._list_undoable_entries()})
            elif op in ("events_since", "pty_events_since"):
                name = str(req.get("name") or req.get("session") or conn.session_name or "")
                sess = self._find_session(name)
                if sess is None:
                    self._queue_json(conn, {"ok": False, "error": f"session {name!r} not found"})
                else:
                    since_seq = max(0, int(req.get("since_seq") or 0))
                    max_wire = max(
                        4096,
                        min(
                            DEFAULT_ATTACH_REPLAY_MAX_BYTES,
                            int(req.get("max_wire_bytes") or DEFAULT_ATTACH_REPLAY_MAX_BYTES),
                        ),
                    )
                    events, truncated = sess.ring.events_since(since_seq, max_wire_bytes=max_wire)
                    self._queue_json(
                        conn,
                        {
                            "ok": True,
                            "name": sess.name,
                            "events": events,
                            "truncated": truncated,
                            "base_seq": sess.ring.base_seq,
                            "seq": sess.ring.seq,
                        },
                    )
            elif op == "read":
                name = str(req.get("name") or req.get("session") or conn.session_name or "")
                sess = self._find_session(name)
                if sess is None:
                    self._queue_json(conn, {"ok": False, "error": f"session {name!r} not found"})
                else:
                    lines = max(1, min(5000, int(req.get("lines") or 120)))
                    ansi = bool(req.get("ansi", False))
                    screen = bool(req.get("screen", False))
                    max_bytes = max(4096, min(2 * 1024 * 1024, int(req.get("max_bytes") or 262144)))
                    text = _render_vt_read_text(
                        sess.vt,
                        lines=lines,
                        ansi=ansi,
                        max_bytes=max_bytes,
                        screen=screen,
                    )
                    if not text and sess.ring.raw_bytes > 0:
                        text = sess.ring.tail_text(lines=lines, ansi=ansi, max_bytes=max_bytes)
                    vt_cur = getattr(sess.vt, "cursor", (0, 0))
                    raw_cx = vt_cur[0] if isinstance(vt_cur, (tuple, list)) and len(vt_cur) >= 2 else 0
                    raw_cy = vt_cur[1] if isinstance(vt_cur, (tuple, list)) and len(vt_cur) >= 2 else 0
                    vt_cx = max(0, min(max(0, sess.cols - 1), int(raw_cx or 0)))
                    vt_cy = max(0, min(max(0, sess.rows - 1), int(raw_cy or 0)))
                    vt_cvis = bool(getattr(sess.vt, "cursor_visible", True))
                    vt_alt = bool(getattr(sess.vt, "in_alt_screen", False))
                    self._queue_json(
                        conn,
                        {
                            "ok": True,
                            "name": sess.name,
                            "text": text,
                            "cols": sess.cols,
                            "rows": sess.rows,
                            "cursor_x": vt_cx,
                            "cursor_y": vt_cy,
                            "cursor_vis": vt_cvis,
                            "alt": vt_alt,
                            "status": sess.status,
                            "dormant": sess.status == "dormant",
                            "seq": sess.ring.seq,
                        },
                    )
            elif op in ("format", "format_slice", "pty_format_slice"):
                name = str(req.get("name") or req.get("session") or conn.session_name or "")
                sess = self._find_session(name)
                if sess is None:
                    self._queue_json(conn, {"ok": False, "error": f"session {name!r} not found"})
                else:
                    mode = str(req.get("mode") or "viewport")
                    lines = max(1, min(50000, int(req.get("lines") or 120)))
                    ansi = bool(req.get("ansi", False))
                    max_bytes = max(4096, min(8 * 1024 * 1024, int(req.get("max_bytes") or 262144)))
                    inline_limit = max(4096, min(2 * 1024 * 1024, int(req.get("inline_limit") or 524288)))
                    text = sess.ring.format_slice(
                        mode=mode, rows=sess.rows, lines=lines, ansi=ansi, max_bytes=max_bytes
                    )
                    encoded = text.encode("utf-8")
                    if len(encoded) > inline_limit:
                        blob_id = self.blobs.put(encoded)
                        self._queue_json(
                            conn,
                            {
                                "ok": True,
                                "name": sess.name,
                                "blob_id": blob_id,
                                "total_bytes": len(encoded),
                                "seq": sess.ring.seq,
                            },
                        )
                    else:
                        self._queue_json(
                            conn,
                            {
                                "ok": True,
                                "name": sess.name,
                                "text": text,
                                "total_bytes": len(encoded),
                                "seq": sess.ring.seq,
                            },
                        )
            elif op in ("blob_read", "pty_blob_read"):
                blob_id = str(req.get("blob_id") or "")
                offset = int(req.get("offset") or 0)
                max_bytes = max(4, min(2 * 1024 * 1024, int(req.get("max_bytes") or 65536)))
                self._queue_json(conn, self.blobs.read(blob_id, offset=offset, max_bytes=max_bytes))
            elif op in ("snapshot", "pty_snapshot"):
                name = str(req.get("name") or req.get("session") or conn.session_name or "")
                sess = self._find_session(name)
                if sess is None:
                    self._queue_json(conn, {"ok": False, "error": f"session {name!r} not found"})
                else:
                    compress = bool(req.get("compress", True))
                    fmt = str(req.get("format") or "wire")
                    max_sb = int(req.get("max_scrollback_bytes") or (4 * 1024 * 1024))
                    include_sb = bool(req.get("include_scrollback", True))
                    self._queue_json(
                        conn,
                        self._build_session_snapshot_response(
                            sess,
                            include_scrollback=include_sb,
                            compress=compress,
                            fmt=fmt,
                            max_sb=max_sb,
                            recovery=False,
                        ),
                    )
            elif op in ("recovery_snapshot", "pty_recovery_snapshot"):
                name = str(req.get("name") or req.get("session") or conn.session_name or "")
                sess = self._find_session(name)
                if sess is None:
                    self._queue_json(conn, {"ok": False, "error": f"session {name!r} not found"})
                else:
                    compress = bool(req.get("compress", True))
                    fmt = str(req.get("format") or "wire")
                    self._queue_json(
                        conn,
                        self._build_session_snapshot_response(
                            sess,
                            include_scrollback=False,
                            compress=compress,
                            fmt=fmt,
                            max_sb=0,
                            recovery=True,
                        ),
                    )
            elif op in ("activity", "pty_activity"):
                name = str(req.get("session") or req.get("name") or "")
                self._queue_json(conn, self._get_activity(name))
            elif op in ("activity_ack", "pty_activity_ack"):
                name = str(req.get("session") or req.get("name") or "")
                record_id = req.get("record_id")
                sess = self._find_session(name)
                if sess is None:
                    self._queue_json(conn, {"ok": False, "error": f"session {name!r} not found"})
                else:
                    before_n = len(sess.osc7501.records())
                    sess.osc7501.clear_ack(None if record_id is None else str(record_id))
                    if len(sess.osc7501.records()) != before_n:
                        self._broadcast_activity(sess, immediate=True)
                    self._queue_json(conn, {"ok": True})
            elif op in ("resume_intent", "pty_resume_intent"):
                name = str(req.get("session") or req.get("name") or "")
                sess = self._find_session(name)
                if sess is None:
                    self._queue_json(conn, {"ok": False, "error": f"session {name!r} not found"})
                else:
                    self._queue_json(
                        conn,
                        {
                            "ok": True,
                            "name": sess.name,
                            "resume": sess.osc7577.redacted_summary(),
                        },
                    )
            elif op in ("restore_session", "pty_restore_session"):
                name = str(req.get("session") or req.get("name") or "")
                rule_names = req.get("trust_rules")
                rules: list[ResumeTrustRule] | None = None
                if isinstance(rule_names, list):
                    rules = []
                    for rname in rule_names:
                        if isinstance(rname, str) and rname in BUILTIN_TRUST_RULES:
                            rules.append(BUILTIN_TRUST_RULES[rname])
                res = self._restore_session_from_snapshot(
                    name,
                    trust_rules=rules,
                    allow_root=bool(req.get("allow_root", False)),
                    spawn_path=req.get("spawn_path"),
                    require_resolved_binary=bool(req.get("require_resolved_binary", True)),
                )
                self._queue_json(conn, res)
            elif op == "flush_snapshot":
                self._save_all_checkpoints(force=True)
                self._flush_snapshot_now()
                resp_snap: dict[str, Any] = {
                    "ok": True,
                    "snapshot_path": self._hot_snapshot_path or self.snapshot_path,
                }
                if self._state_on_shared_fs and self.snapshot_path:
                    resp_snap["durable_snapshot_path"] = self.snapshot_path
                self._queue_json(conn, resp_snap)
            elif op in ("update_binding", "pty_update_binding"):
                name = str(req.get("name") or req.get("session") or "")
                res = self._update_session_binding(name, req)
                self._queue_json(conn, res)
            elif op in ("wake", "pty_wake"):
                name = str(req.get("name") or req.get("session") or "")
                res = self._wake_session(name, req)
                self._queue_json(conn, res)
            elif op in ("reload", "pty_reload"):
                self._handle_reload(conn)
            elif op == "promote":
                name = str(req.get("name") or req.get("session") or "")
                sess = self._find_session(name)
                if sess is None:
                    self._queue_json(conn, {"ok": False, "error": f"session {name!r} not found"})
                else:
                    sess.ephemeral = False
                    self._save_session_checkpoint(sess, force=True)
                    self._persist_session(sess, immediate_snapshot=True)
                    self._queue_json(conn, {"ok": True, "session": sess.to_meta_dict()})
            elif op in ("attach", "stream"):
                self._attach_client(conn, req)
            elif op == "detach":
                conn.close_after_flush = True
                self._queue_json(conn, {"ok": True})
            elif op == "shutdown":
                self._kill_on_shutdown = bool(req.get("kill_sessions", True))
                if not self._kill_on_shutdown:
                    self._save_all_checkpoints(force=True)
                self._flush_snapshot_now()
                self._queue_json(conn, {"ok": True, "shutting_down": True})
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

    def _update_session_binding(self, name: str, req: dict[str, Any]) -> dict[str, Any]:
        """Update SessionBinder persistence metadata on *name* and flush VtStore checkpoint."""
        sess = self._find_session(name)
        if sess is None or sess.status == "undoable":
            return {"ok": False, "error": f"session {name!r} not found"}

        if req.get("detected_provider") is not None:
            val = str(req.get("detected_provider") or "").strip().lower()
            if val:
                sess.detected_provider = val
        if req.get("provider") is not None:
            prov_in = str(req.get("provider") or "").strip().lower()
            if prov_in:
                sess.provider = prov_in  # type: ignore[assignment]
        bsid = req.get("bound_session_id")
        if bsid is None:
            bsid = req.get("provider_session_id")
        if bsid is not None:
            val = str(bsid or "").strip()
            if val:
                sess.provider_session_id = val
        btr = req.get("bound_transcript_path")
        if btr is None:
            btr = req.get("transcript_path")
        if btr is not None:
            val = str(btr or "").strip()
            if val:
                sess.transcript_path = val
        if req.get("binding_confidence") is not None:
            val = str(req.get("binding_confidence") or "").strip()
            if val:
                sess.binding_confidence = val
        if req.get("first_prompt") is not None:
            val = str(req.get("first_prompt") or "")
            if val:
                sess.first_prompt = val
        if req.get("generated_title") is not None:
            val = str(req.get("generated_title") or "")
            if val:
                sess.generated_title = val
        if req.get("title_source") is not None:
            val = str(req.get("title_source") or "")
            if val:
                sess.title_source = val
        if req.get("fg_process"):
            val = str(req.get("fg_process") or "").strip()
            if val:
                sess.fg_process = val
        if req.get("resume_binary") is not None:
            val = str(req.get("resume_binary") or "").strip()
            if val:
                sess.resume_binary = val
        if isinstance(req.get("resume_argv"), list):
            new_argv = [str(a) for a in req["resume_argv"] if isinstance(a, str) and a]
            if new_argv:
                sess.resume_argv = new_argv
        if req.get("title"):
            val = str(req.get("title") or "")
            if val:
                sess.title = val
        if req.get("live_cwd"):
            lc = str(req.get("live_cwd") or "").strip()
            if lc:
                sess.live_cwd = lc
                sess.resolved_cwd = lc
        elif req.get("cwd") and not sess.live_cwd:
            c = str(req.get("cwd") or "").strip()
            if c:
                sess.live_cwd = c

        self._save_session_checkpoint(sess, force=True)
        self._persist_session(sess)
        return {"ok": True, "session": sess.to_meta_dict()}

    def _resolve_wake_argv(
        self,
        sess: _PtySession,
        req: dict[str, Any],
        child_env: dict[str, str],
    ) -> tuple[list[str], str, bool]:
        """Resolve resume argv for waking a dormant session.

        Precedence:
        1. Explicit ``req["command"]``
        2. Verified OSC 7577 intent if trusted by policy + rules
        3. ``ProviderDriver.build_resume_argv()`` when ``session_id`` is bound
        4. Login shell fallback (``[$SHELL or /bin/bash, "-l"]``)
        Returns ``(argv, provider_label, resumed_provider_flag)``.
        """
        path_env = child_env.get("PATH", os.environ.get("PATH", ""))
        prov = str(req.get("provider") or sess.detected_provider or sess.provider or "shell").strip().lower() or "shell"

        # 1. Explicit command override
        raw_cmd = req.get("command")
        if isinstance(raw_cmd, str) and raw_cmd.strip():
            parsed_cmd = shlex.split(raw_cmd)
            if parsed_cmd:
                return parsed_cmd, prov, True
        if isinstance(raw_cmd, (list, tuple)) and raw_cmd:
            return [str(a) for a in raw_cmd], prov, True

        # 2. Verified OSC 7577 intent (if trusted)
        intent_pair = self._restored_intents.get(sess.name)
        if intent_pair is not None:
            intent, already_resumed = intent_pair
            policy = _load_effective_device_policy()
            policy_ok = (
                policy is None
                or (
                    not getattr(policy, "is_fail_closed", False)
                    and getattr(policy, "allow_resume_trust", True)
                )
            )
            if policy_ok and self._restore_trust_rules:
                allowed, sanitized_argv, _reason = evaluate_resume_trust(
                    intent,
                    list(self._restore_trust_rules),
                    allow_root=(os.geteuid() == 0),
                    spawn_path=path_env,
                    already_resumed=already_resumed,
                    require_resolved_binary=True,
                )
                if allowed and sanitized_argv:
                    self._restored_intents[sess.name] = (intent, True)
                    return sanitized_argv, prov, True

        # 3. ProviderDriver.build_resume_argv() when bound session_id is present
        eff_sid = str(req.get("resume_id") or sess.provider_session_id or "").strip()
        if eff_sid and prov != "shell":
            try:
                from kore.providers.base import (  # noqa: PLC0415
                    resolve_provider_alias_binary,
                    resolve_resume_binary,
                )
                from kore.providers.drivers import get_default_registry  # noqa: PLC0415

                reg = get_default_registry()
                driver = reg.get(prov)
                if driver is not None:
                    eff_binary = sess.resume_binary
                    if not eff_binary:
                        alias_bin = resolve_provider_alias_binary(
                            prov, fg_process=sess.fg_process
                        )
                        if alias_bin:
                            eff_binary = resolve_resume_binary(
                                "",
                                sess.resume_argv or None,
                                default_binary=alias_bin,
                            )
                    cand = driver.build_resume_argv(
                        session_id=eff_sid,
                        binary=eff_binary,
                        original_argv=sess.resume_argv or None,
                    )
                    if cand and _resolve_executable(cand[0], path_env) is not None:
                        return cand, prov, True
            except Exception:  # noqa: BLE001
                pass

        # 4. Login shell fallback
        shell_bin = os.environ.get("SHELL", "").strip() or "/bin/bash"
        if _resolve_executable(shell_bin, path_env) is None:
            shell_bin = "/bin/bash" if os.path.isfile("/bin/bash") else "/bin/sh"
        return [shell_bin, "-l"], prov, False

    def _wake_session(self, name: str, req: dict[str, Any] | None = None) -> dict[str, Any]:
        """Wake a dormant session IN PLACE on the same _PtySession & monotonic EventRing."""
        self._ensure_state_loaded()
        req = req or {}
        sess = self._find_session(name)
        if sess is None or sess.status == "undoable":
            return {"ok": False, "error": f"session {name!r} not found"}
        if sess.status == "running" and sess.is_process_alive():
            return {
                "ok": True,
                "session": sess.to_meta_dict(),
                "woken": False,
                "already_running": True,
                "pid": sess.pid,
                "resumed": False,
            }
        if sess.status != "dormant":
            return {"ok": False, "error": f"session {sess.name!r} is {sess.status!r}, not dormant"}

        # Optional geometry update before spawn
        if req.get("cols") and req.get("rows"):
            new_c = max(2, min(500, int(req["cols"])))
            new_r = max(1, min(300, int(req["rows"])))
            if (new_c, new_r) != (sess.cols, sess.rows):
                sess.cols = new_c
                sess.rows = new_r
                req_pw = int(req.get("pixel_w") or 0)
                req_ph = int(req.get("pixel_h") or 0)
                sess.pixel_w = req_pw if req_pw > 0 else new_c * DEFAULT_CELL_WIDTH_PX
                sess.pixel_h = req_ph if req_ph > 0 else new_r * DEFAULT_CELL_HEIGHT_PX
                sess.vt.resize(new_c, new_r)
        if int(sess.pixel_w or 0) <= 0:
            req_pw = int(req.get("pixel_w") or 0)
            sess.pixel_w = req_pw if req_pw > 0 else sess.cols * DEFAULT_CELL_WIDTH_PX
        if int(sess.pixel_h or 0) <= 0:
            req_ph = int(req.get("pixel_h") or 0)
            sess.pixel_h = req_ph if req_ph > 0 else sess.rows * DEFAULT_CELL_HEIGHT_PX

        wake_cwd = str(req.get("cwd") or sess.live_cwd or sess.resolved_cwd or sess.cwd or "~")
        resolved_cwd = os.path.expanduser(wake_cwd)
        if not os.path.isabs(resolved_cwd):
            resolved_cwd = os.path.join(os.path.expanduser("~"), resolved_cwd)
        if not _path_is_on_shared_mount(resolved_cwd, mounts_path=self._mounts_path):
            if not os.path.isdir(resolved_cwd):
                resolved_cwd = os.path.expanduser("~")

        osc7577_token = generate_osc7577_token()
        sess.osc7577_token = osc7577_token
        sess.osc7577 = Osc7577Tracker(token=osc7577_token)

        extra_env = req.get("env")
        extra_env_dict = extra_env if isinstance(extra_env, dict) else {}
        kore_bin_dir = (
            str(req.get("bin_dir") or "").strip()
            or str(extra_env_dict.get("KORE_BIN_DIR") or "").strip()
            or os.environ.get("KORE_BIN_DIR", "").strip()
            or self._cached_kore_bin_dir
            or ""
        )
        eff_prov = str(req.get("provider") or sess.detected_provider or sess.provider or "shell")
        child_env = build_kore_terminal_env(
            session_name=sess.name,
            block_id=sess.block_id,
            entity_id=sess.entity_id,
            backend="native-pty",
            node_ip=sess.node_ip or self.node_ip,
            node_label=str(req.get("node_label") or ""),
            server_url=str(req.get("server_url") or ""),
            wb_token=str(req.get("wb_token") or ""),
            osc7577_token=osc7577_token,
            bin_dir=kore_bin_dir,
            ssh_auth_sock=str(req.get("ssh_auth_sock") or ""),
            hosts_hint=str(req.get("hosts_hint") or ""),
            provider=eff_prov,  # type: ignore[arg-type]
            base_env=os.environ,
            extra_env=extra_env_dict,
            include_base=True,
            strip_tmux=True,
            xterm_kore_ready=self._cached_xterm_kore_ready,
            kore_open_exists=self._cached_kore_open_exists,
        )

        argv, prov_label, resumed_provider = self._resolve_wake_argv(sess, req, child_env)

        shim_meta = {
            "name": sess.name,
            "entity_id": sess.entity_id,
            "block_id": sess.block_id,
            "block_type": sess.block_type,
            "provider": str(sess.provider),
            "cwd": resolved_cwd,
            "role": sess.role,
            "default_view": str(sess.default_view),
            "cols": sess.cols,
            "rows": sess.rows,
            "pixel_w": sess.pixel_w,
            "pixel_h": sess.pixel_h,
            "ephemeral": sess.ephemeral,
        }
        transport, initial_replay, ack, systemd_scoped = self._spawn_pty_transport(
            name=sess.name,
            argv=argv,
            resolved_cwd=resolved_cwd,
            child_env=child_env,
            cols=sess.cols,
            rows=sess.rows,
            pixel_w=sess.pixel_w,
            pixel_h=sess.pixel_h,
            systemd_scope_opt=req.get("systemd_scope"),
            meta=shim_meta,
        )

        io_fd = transport.io_fd
        prev_state = (
            sess.transport,
            sess.proc,
            sess.master_fd,
            sess.pid,
            sess.root_pid,
            sess.pgid,
            sess.pid_start_ticks,
            sess.fg_pid,
            sess.fg_pgid,
            sess.fg_start_ticks,
            sess.shim_sock,
            sess.shim_pid,
            sess.byte_seq,
            list(sess.command),
            sess.resolved_cwd,
            sess.live_cwd,
            sess.status,
            sess._reaped,
            sess.exit_code,
            sess.systemd_scoped,
            sess.quiet,
        )
        try:
            # P2-2: Exit alt-screen (and reset mouse/kitty keyboard modes) before divider
            # so a dormant TUI session wakes cleanly onto the primary screen.
            if sess.vt.in_alt_screen:
                alt_exit = b"\x1b[?1049l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[<16u"
                sess.vt.feed(alt_exit)
                alt_ev = sess.ring.append_output(alt_exit)
                self._broadcast(sess, alt_ev.to_wire(replay=False))

            # Write subtle dim divider directly onto the SAME VtEngine & monotonic EventRing
            # (NEVER clearing or resetting prior scrollback!)
            divider = f"\r\n\x1b[2m─── session resumed ({prov_label}) ───\x1b[0m\r\n".encode("utf-8")
            sess.vt.feed(divider)
            div_ev = sess.ring.append_output(divider)
            self._broadcast(sess, div_ev.to_wire(replay=False))

            # Attach new live transport onto the SAME _PtySession
            sess.transport = transport
            sess.proc = getattr(transport, "proc", None)
            sess.master_fd = io_fd
            sess.pid = int(transport.pid)
            sess.root_pid = sess.pid
            sess.pgid = int(transport.pgid or sess.pid)
            sess.pid_start_ticks = int(transport.pid_start_ticks or read_pid_start_ticks(sess.pid))
            sess.fg_pid = sess.pid
            sess.fg_pgid = sess.pgid
            sess.fg_start_ticks = sess.pid_start_ticks
            sess.shim_sock = str(transport.shim_sock or "")
            sess.shim_pid = int(transport.shim_pid or 0)
            sess.byte_seq = int(transport.byte_seq or 0)
            sess.command = list(argv)
            sess.resolved_cwd = resolved_cwd
            sess.live_cwd = resolved_cwd
            sess.status = "running"
            sess._reaped = False
            sess.exit_code = None
            sess.systemd_scoped = systemd_scoped
            sess.last_io_mono = time.monotonic()
            sess.quiet = False
            sess._vt_dirty = True

            # Process any initial bytes produced during shim startup
            for end_seq, chunk in initial_replay:
                sess.byte_seq = max(sess.byte_seq, int(end_seq))
                if not chunk:
                    continue
                rewritten = sess.kitty_rewriter.feed(chunk)
                if rewritten:
                    self._inspect_pty_output(sess, rewritten)
                    ev = sess.ring.append_output(rewritten)
                    self._broadcast(sess, ev.to_wire(replay=False))

            if not ack.get("alive", True):
                self._finalize_session_exit(sess, int(ack.get("exit_code") or 0))
            elif sess.master_fd is not None:
                self._fd_to_session[sess.master_fd] = sess
                self._selector.register(sess.master_fd, selectors.EVENT_READ, ("pty", sess))

            self._save_session_checkpoint(sess, force=True)
            self._persist_session(sess, immediate_snapshot=True)
            self._broadcast(
                sess,
                {
                    "type": "session_woken",
                    "session": sess.name,
                    "pid": sess.pid,
                    "resumed": True,
                    "resumed_provider": resumed_provider,
                    "seq": sess.ring.seq,
                },
            )
            return {
                "ok": True,
                "session": sess.to_meta_dict(),
                "woken": True,
                "pid": sess.pid,
                "resumed": True,
                "resumed_provider": resumed_provider,
                "command": list(argv),
            }
        except BaseException:
            if io_fd is not None:
                self._fd_to_session.pop(io_fd, None)
                try:
                    self._selector.unregister(io_fd)
                except Exception:  # noqa: BLE001
                    pass
            try:
                transport.kill_and_close(grace_ms=200)
            except Exception:  # noqa: BLE001
                pass
            proc = getattr(transport, "proc", None)
            if proc is not None:
                try:
                    if proc.poll() is None:
                        proc.terminate()
                        try:
                            proc.wait(timeout=0.5)
                        except subprocess.TimeoutExpired:
                            proc.kill()
                            proc.wait(timeout=0.5)
                except Exception:  # noqa: BLE001
                    pass
            (
                sess.transport,
                sess.proc,
                sess.master_fd,
                sess.pid,
                sess.root_pid,
                sess.pgid,
                sess.pid_start_ticks,
                sess.fg_pid,
                sess.fg_pgid,
                sess.fg_start_ticks,
                sess.shim_sock,
                sess.shim_pid,
                sess.byte_seq,
                sess.command,
                sess.resolved_cwd,
                sess.live_cwd,
                sess.status,
                sess._reaped,
                sess.exit_code,
                sess.systemd_scoped,
                sess.quiet,
            ) = prev_state
            sess.status = "dormant"
            raise

    def _handle_reload(self, conn: _ClientConn) -> None:
        """Hot-reload PtyDaemon with zero dropped shims, zero byte loss, and stream notification."""
        old_pid = os.getpid()
        # 1. Write 0600 daemon.reloading marker so clients/node_runtime know reload is in flight
        try:
            _write_file_atomic_0600(
                self.reloading_marker_path,
                f"{old_pid}\n{time.time():.6f}\n".encode("utf-8"),
            )
        except OSError:
            pass
        # 2. Flush all VtStore checkpoints & snapshot.json
        self._save_all_checkpoints(force=True)
        self._flush_snapshot_now()
        # 3. Broadcast daemon_reloading to all attached stream clients and flush best-effort
        reload_ev = {"type": "daemon_reloading", "reason": "hot_reload", "old_pid": old_pid}
        for c in list(self._clients.values()):
            if c is conn:
                continue
            if c.mode == "stream":
                self._queue_json(c, reload_ev)
                self._flush_conn_now(c)
        # 4. Reply to caller and flush synchronously BEFORE exiting
        self._queue_json(conn, {"ok": True, "reloading": True, "old_pid": old_pid})
        self._flush_conn_now(conn)
        # 5. Detach-only shutdown + spawn replacement daemon after releasing lock/socket in cleanup()
        self._kill_on_shutdown = False
        self._reload_respawn = True
        self._stop = True

    def _spawn_pty_transport(
        self,
        *,
        name: str,
        argv: list[str],
        resolved_cwd: str,
        child_env: dict[str, str],
        cols: int,
        rows: int,
        pixel_w: int,
        pixel_h: int,
        systemd_scope_opt: Any = None,
        meta: dict[str, Any] | None = None,
    ) -> tuple[PtyTransport, list[tuple[int, bytes]], dict[str, Any], bool]:
        """Spawn either a detached ``ShimTransport`` (default) or a ``DirectPtyTransport``."""
        if self._should_use_shim():
            use_scope = (
                bool(systemd_scope_opt)
                if systemd_scope_opt is not None
                else (os.environ.get("KORE_PTY_SYSTEMD_SCOPE") == "1")
            )
            eff_pw = int(pixel_w) if int(pixel_w) > 0 else cols * DEFAULT_CELL_WIDTH_PX
            eff_ph = int(pixel_h) if int(pixel_h) > 0 else rows * DEFAULT_CELL_HEIGHT_PX
            transport, replay, ack = spawn_shim(
                shims_dir=self.shims_dir,
                session_name=name,
                argv=argv,
                cwd=resolved_cwd,
                env=child_env,
                cols=cols,
                rows=rows,
                pixel_w=eff_pw,
                pixel_h=eff_ph,
                ring_bytes=self.ring_max_bytes,
                meta=meta or {"name": name},
                use_systemd_scope=use_scope,
            )
            return transport, replay, ack, bool(use_scope)

        # Direct kernel PTY fallback (KORE_PTY_SHIM=0 or bare in-process unit test fixture)
        launch_argv = build_systemd_scope_command(
            name, argv, enabled=None if systemd_scope_opt is None else bool(systemd_scope_opt)
        )
        systemd_scoped = launch_argv != argv

        def _spawn_pty_child(cmd_argv: list[str], slave: int) -> subprocess.Popen:
            # Prefer Linux `setsid -c -- <resolved_exe>` (zero Python preexec_fn -> posix_spawn safe
            # in multi-threaded PtyDaemon!) when available and target executable resolves cleanly.
            setsid_bin = self._cached_setsid_ctty_bin
            if setsid_bin and cmd_argv:
                resolved_exe = _resolve_executable(cmd_argv[0], child_env.get("PATH", ""))
                if resolved_exe is None:
                    raise FileNotFoundError(
                        errno.ENOENT, os.strerror(errno.ENOENT), cmd_argv[0]
                    )
                return subprocess.Popen(
                    [setsid_bin, "-c", "--", resolved_exe, *cmd_argv[1:]],
                    stdin=slave,
                    stdout=slave,
                    stderr=slave,
                    cwd=resolved_cwd,
                    env=child_env,
                    start_new_session=False,
                    close_fds=True,
                )
            return subprocess.Popen(
                cmd_argv,
                stdin=slave,
                stdout=slave,
                stderr=slave,
                cwd=resolved_cwd,
                env=child_env,
                start_new_session=True,
                close_fds=True,
                preexec_fn=_child_preexec,
            )

        master_fd: int | None
        slave_fd: int | None
        master_fd, slave_fd = pty.openpty()
        try:
            _set_winsize(slave_fd, cols, rows, pixel_w=pixel_w, pixel_h=pixel_h)
            os.set_blocking(master_fd, False)
            try:
                proc = _spawn_pty_child(launch_argv, slave_fd)
            except OSError:
                if not systemd_scoped:
                    raise
                # Transparent fallback if systemd-run fails at exec time
                systemd_scoped = False
                proc = _spawn_pty_child(argv, slave_fd)
        except BaseException:
            if master_fd is not None:
                try:
                    os.close(master_fd)
                except OSError:
                    pass
                master_fd = None
            raise
        finally:
            if slave_fd is not None:
                try:
                    os.close(slave_fd)
                except OSError:
                    pass
                slave_fd = None

        assert master_fd is not None
        try:
            _set_winsize(master_fd, cols, rows, pixel_w=pixel_w, pixel_h=pixel_h)
        except OSError:
            pass
        transport = DirectPtyTransport(master_fd, proc)
        return transport, [], {"alive": True}, systemd_scoped

    def _create_session(
        self, req: dict[str, Any], *, _preserve_restored_intent: bool = False
    ) -> _PtySession:
        self._ensure_state_loaded()
        assert self.entities is not None
        raw_name = str(req.get("name") or "")
        name = normalize_session_name(raw_name)
        if name in self._sessions:
            raise FileExistsError(f"session {name!r} already exists")

        cwd = str(req.get("cwd") or "~")
        resolved_cwd = os.path.expanduser(cwd)
        if not os.path.isabs(resolved_cwd):
            resolved_cwd = os.path.join(os.path.expanduser("~"), resolved_cwd)
        # P0-2: Avoid synchronous os.path.isdir() stat on GPFS/NFS in the selector loop;
        # for local mounts validate upfront, for shared mounts let Popen validate cwd.
        if not _path_is_on_shared_mount(resolved_cwd, mounts_path=self._mounts_path):
            if not os.path.isdir(resolved_cwd):
                raise FileNotFoundError(f"cwd does not exist: {resolved_cwd}")

        provider: AgentProvider = req.get("provider") or "shell"  # type: ignore[assignment]
        view: SessionView = req.get("view") or "terminal"  # type: ignore[assignment]
        role = str(req.get("role") or "")
        raw_block_type = str(req.get("block_type") or "terminal")
        bt_spec = DEFAULT_BLOCK_REGISTRY.get(raw_block_type)
        block_type = bt_spec.type_id if bt_spec is not None else raw_block_type
        cols = max(1, min(500, int(req.get("cols") or 120)))
        rows = max(1, min(300, int(req.get("rows") or 36)))
        raw_pw = int(req.get("pixel_w") or 0)
        raw_ph = int(req.get("pixel_h") or 0)
        pixel_w = raw_pw if raw_pw > 0 else cols * DEFAULT_CELL_WIDTH_PX
        pixel_h = raw_ph if raw_ph > 0 else rows * DEFAULT_CELL_HEIGHT_PX
        resume_id = str(req.get("resume_id") or "")

        eff_node_ip = str(req.get("node_ip") or "").strip() or self.node_ip

        # Immutable entity & block IDs (persisted across renames/restarts)
        entity_id = str(req.get("entity_id") or "") or self.entities.ensure(
            "session", f"{eff_node_ip}/{name}", label=name, block_type=block_type
        )
        block_id = (
            entity_id
            if entity_id.startswith("block:")
            else self.entities.ensure(
                "block", f"{eff_node_ip}/{name}/0", label=name, block_type=block_type
            )
        )

        raw_cmd = req.get("command")
        if raw_cmd:
            argv = [str(a) for a in raw_cmd]
        else:
            argv = build_provider_command(provider, resume_id=resume_id)

        osc7577_token = generate_osc7577_token()

        extra_env = req.get("env")
        extra_env_dict = extra_env if isinstance(extra_env, dict) else {}

        kore_bin_dir = (
            str(req.get("bin_dir") or "").strip()
            or str(extra_env_dict.get("KORE_BIN_DIR") or "").strip()
            or os.environ.get("KORE_BIN_DIR", "").strip()
            or self._cached_kore_bin_dir
            or ""
        )
        child_env = build_kore_terminal_env(
            session_name=name,
            block_id=block_id,
            entity_id=entity_id,
            backend="native-pty",
            node_ip=eff_node_ip,
            node_label=str(req.get("node_label") or ""),
            server_url=str(req.get("server_url") or ""),
            wb_token=str(req.get("wb_token") or ""),
            osc7577_token=osc7577_token,
            bin_dir=kore_bin_dir,
            ssh_auth_sock=str(req.get("ssh_auth_sock") or ""),
            hosts_hint=str(req.get("hosts_hint") or ""),
            provider=provider,
            base_env=os.environ,
            extra_env=extra_env_dict,
            include_base=True,
            strip_tmux=True,
            xterm_kore_ready=self._cached_xterm_kore_ready,
            kore_open_exists=self._cached_kore_open_exists,
        )

        # Opt-in lightweight OSC 7 + OSC 133 shell integration without touching user rc files
        shell_init_temps: list[str] = []
        if not raw_cmd and provider == "shell":
            argv = _prepare_shell_integration_wrapper(
                argv, child_env, self.runtime_dir, cleanup_out=shell_init_temps
            )

        def _cleanup_shell_init_temps() -> None:
            for p in shell_init_temps:
                try:
                    if os.path.isdir(p) and not os.path.islink(p):
                        shutil.rmtree(p, ignore_errors=True)
                    elif os.path.lexists(p):
                        os.unlink(p)
                except OSError:
                    pass

        systemd_scope_opt = req.get("systemd_scope")
        shim_meta = {
            "name": name,
            "entity_id": entity_id,
            "block_id": block_id,
            "block_type": block_type,
            "provider": str(provider),
            "cwd": resolved_cwd,
            "role": role,
            "default_view": str(view),
            "cols": cols,
            "rows": rows,
            "pixel_w": pixel_w,
            "pixel_h": pixel_h,
            "ephemeral": bool(req.get("ephemeral", False)),
        }
        try:
            transport, initial_replay, ack, systemd_scoped = self._spawn_pty_transport(
                name=name,
                argv=argv,
                resolved_cwd=resolved_cwd,
                child_env=child_env,
                cols=cols,
                rows=rows,
                pixel_w=pixel_w,
                pixel_h=pixel_h,
                systemd_scope_opt=systemd_scope_opt,
                meta=shim_meta,
            )
        except BaseException:
            _cleanup_shell_init_temps()
            raise

        sess: _PtySession | None = None
        io_fd = transport.io_fd
        try:
            kitty_rw = KittyGraphicsRewriter(
                allowed_roots=self._kitty_allowed_roots,
                executor=self._kitty_executor,
                on_async_result=lambda data, sname=name: self._enqueue_kitty_result(sname, data),
            )
            sess = _PtySession(
                name=name,
                entity_id=entity_id,
                block_id=block_id,
                block_type=block_type,
                provider=provider,
                cwd=cwd,
                resolved_cwd=resolved_cwd,
                cols=cols,
                rows=rows,
                pixel_w=pixel_w,
                pixel_h=pixel_h,
                role=role,
                default_view=view,
                node_ip=eff_node_ip,
                command=argv,
                transport=transport,
                ring_max_bytes=self.ring_max_bytes,
                resize_lease_ttl=self.resize_lease_ttl,
                osc7577_token=osc7577_token,
                ephemeral=bool(req.get("ephemeral", False)),
                systemd_scoped=systemd_scoped,
                kitty_rewriter=kitty_rw,
            )
            self._sessions[name] = sess
            # P0-4: Drop restored snapshot entry only once replaced/restored into self._sessions
            self._restored_sessions.pop(name, None)
            if not _preserve_restored_intent:
                self._restored_intents.pop(name, None)

            # Process any bytes produced by the child during shim startup handshake
            for end_seq, chunk in initial_replay:
                sess.byte_seq = max(sess.byte_seq, int(end_seq))
                if not chunk:
                    continue
                sess._vt_dirty = True
                rewritten = sess.kitty_rewriter.feed(chunk)
                if rewritten:
                    self._inspect_pty_output(sess, rewritten)
                    sess.ring.append_output(rewritten)

            if not ack.get("alive", True):
                self._finalize_session_exit(sess, int(ack.get("exit_code") or 0))
            elif io_fd is not None:
                self._fd_to_session[io_fd] = sess
                self._selector.register(io_fd, selectors.EVENT_READ, ("pty", sess))

            # New pane flushes VtStore checkpoint & snapshot immediately (REX-10 + Immortal PTY)
            if sess.status == "running":
                self._save_session_checkpoint(sess, force=True)
            self._persist_session(sess, immediate_snapshot=True)
            return sess
        except BaseException:
            # Post-spawn failure cleanup: never leak io_fd, VtEngine, or orphan child/shim process.
            self._sessions.pop(name, None)
            if io_fd is not None:
                self._fd_to_session.pop(io_fd, None)
                try:
                    self._selector.unregister(io_fd)
                except Exception:  # noqa: BLE001
                    pass
            if sess is not None:
                sess.master_fd = None
                try:
                    sess.vt.close()
                except Exception:  # noqa: BLE001
                    pass
            try:
                transport.kill_and_close(grace_ms=200)
            except Exception:  # noqa: BLE001
                pass
            proc = getattr(transport, "proc", None)
            if proc is not None:
                try:
                    if proc.poll() is None:
                        proc.terminate()
                        try:
                            proc.wait(timeout=0.5)
                        except subprocess.TimeoutExpired:
                            proc.kill()
                            proc.wait(timeout=0.5)
                except Exception:  # noqa: BLE001
                    pass
            _cleanup_shell_init_temps()
            raise

    def _write_session(
        self,
        name: str,
        data: bytes,
        *,
        submit: bool = False,
        bracketed_paste: bool = False,
        submit_delay_ms: int | None = None,
    ) -> int:
        sess = self._find_session(name)
        if sess is None:
            raise KeyError(f"session {name!r} not found")
        if sess.master_fd is None or sess.status == "exited":
            raise RuntimeError(f"session {sess.name!r} is not running")
        payload = data
        if bracketed_paste and payload:
            # Always sanitize embedded DECSET 2004 markers to prevent paste breakout or raw leakage.
            payload = payload.replace(b"\x1b[200~", b"").replace(b"\x1b[201~", b"")
            # Gate bracketed paste strictly on the foreground app's active DECSET 2004 mode.
            if payload and bool(getattr(sess.vt, "bracketed_paste", False)):
                payload = b"\x1b[200~" + payload + b"\x1b[201~"

        if submit and payload:
            if submit_delay_ms is not None:
                eff_delay_ms = max(0, min(MAX_SUBMIT_DELAY_MS, int(submit_delay_ms)))
            elif bracketed_paste:
                eff_delay_ms = DEFAULT_SUBMIT_DELAY_MS
            else:
                eff_delay_ms = 0
        else:
            eff_delay_ms = 0

        pending_bytes = sum(len(chunk) for _due, chunk in sess.pending_writes)
        total_add = len(payload) + (1 if submit else 0)
        if total_add == 0:
            return 0
        # P1-9: Cap write buffer (including scheduled writes) at 4 MiB.
        if len(sess.write_buf) + pending_bytes + total_add > MAX_PTY_WRITE_BUF_BYTES:
            raise RuntimeError("pty write buffer full")

        now_mono = time.monotonic()
        if submit and payload and eff_delay_ms > 0:
            delay_s = eff_delay_ms / 1000.0
            if sess.pending_writes:
                # Serialize behind any pending delayed submit so concurrent writes never tear.
                base_due = max(now_mono, sess.pending_writes[-1][0] + 0.01)
                sess.pending_writes.append((base_due, payload))
                sess.pending_writes.append((base_due + delay_s, b"\r"))
                return total_add
            sess.write_buf += payload
            self._on_pty_writable(sess)
            if sess.master_fd is None:
                raise RuntimeError("pty closed")
            if sess.write_buf:
                self._update_pty_events(sess)
            sess.pending_writes.append((now_mono + delay_s, b"\r"))
            return total_add

        chunk = payload + (b"\r" if submit else b"")
        if sess.pending_writes:
            base_due = max(now_mono, sess.pending_writes[-1][0] + 0.01)
            sess.pending_writes.append((base_due, chunk))
            return len(chunk)
        # Atomic single append when delay is 0 or no text payload precedes CR.
        sess.write_buf += chunk
        self._on_pty_writable(sess)
        # P1-9: Propagate EIO/close cleanly instead of silently returning ok=True.
        if sess.master_fd is None:
            raise RuntimeError("pty closed")
        if sess.write_buf:
            self._update_pty_events(sess)
        return len(chunk)

    def _apply_session_geometry(
        self,
        sess: _PtySession,
        cols: int,
        rows: int,
        *,
        pixel_w: int = 0,
        pixel_h: int = 0,
        owner: str = "",
    ) -> dict[str, Any]:
        now = time.time()
        pw = int(pixel_w) if int(pixel_w) > 0 else cols * DEFAULT_CELL_WIDTH_PX
        ph = int(pixel_h) if int(pixel_h) > 0 else rows * DEFAULT_CELL_HEIGHT_PX
        if sess.transport is not None and sess.master_fd is not None:
            try:
                sess.transport.set_winsize(cols, rows, pixel_w=pw, pixel_h=ph)
                if isinstance(sess.transport, ShimTransport) and sess.transport.has_pending_write():
                    self._update_pty_events(sess)
            except OSError as exc:
                return {"ok": False, "error": f"TIOCSWINSZ failed: {exc}"}
        elif sess.master_fd is not None:
            try:
                _set_winsize(sess.master_fd, cols, rows, pixel_w=pw, pixel_h=ph)
            except OSError as exc:
                return {"ok": False, "error": f"TIOCSWINSZ failed: {exc}"}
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
        sess.pixel_w = pw
        sess.pixel_h = ph
        sess.vt.resize(cols, rows)
        sess._vt_dirty = True
        ev = sess.ring.append_resize(cols, rows, owner=owner, ts=now)
        self._broadcast(sess, ev.to_wire(replay=False))
        self._persist_session(sess)
        return {
            "ok": True,
            "cols": cols,
            "rows": rows,
            "pixel_w": pw,
            "pixel_h": ph,
            "owner": owner,
            "seq": ev.seq,
        }

    def _resize_session(
        self,
        name: str,
        cols: int,
        rows: int,
        *,
        pixel_w: int = 0,
        pixel_h: int = 0,
        owner: str = "",
        force: bool = False,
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
            sess.ownership.take(owner, cols, rows, pixel_w=pixel_w, pixel_h=pixel_h, now=now)
        elif force:
            sess.resize_owner = ""
            sess.resize_owner_ts = 0.0

        return self._apply_session_geometry(
            sess, cols, rows, pixel_w=pixel_w, pixel_h=pixel_h, owner=sess.resize_owner
        )

    def _release_resize(self, name: str, owner: str) -> dict[str, Any]:
        sess = self._find_session(name)
        if sess is None:
            return {"ok": False, "error": f"session {name!r} not found"}
        if not owner or sess.resize_owner == owner or sess.ownership.owner_client_id == owner:
            sess.resize_owner = ""
            sess.resize_owner_ts = 0.0
            if owner:
                sess.ownership.disown(owner)
            self._persist_session(sess)
            return {"ok": True}
        return {"ok": False, "reason": "not_owner", "owner": sess.active_resize_owner()}

    def _own_block(
        self,
        name: str,
        *,
        client_id: str,
        action: str,
        cols: int = 0,
        rows: int = 0,
        pixel_w: int = 0,
        pixel_h: int = 0,
    ) -> dict[str, Any]:
        sess = self._find_session(name)
        if sess is None:
            return {"ok": False, "error": f"session {name!r} not found"}
        if not client_id:
            return {"ok": False, "error": "client_id required"}
        act = str(action or "take").strip().lower()
        eff_cols = cols if 1 <= cols <= 500 else sess.cols
        eff_rows = rows if 1 <= rows <= 300 else sess.rows
        now = time.time()

        if act == "take":
            state = sess.ownership.take(
                client_id, eff_cols, eff_rows, pixel_w=pixel_w, pixel_h=pixel_h, now=now
            )
            sess.resize_owner = client_id
            sess.resize_owner_ts = now
        elif act == "request":
            state = sess.ownership.request(
                client_id, eff_cols, eff_rows, pixel_w=pixel_w, pixel_h=pixel_h, now=now
            )
            if state["owner_client_id"] == client_id:
                sess.resize_owner = client_id
                sess.resize_owner_ts = now
        elif act == "disown":
            state = sess.ownership.disown(client_id, now=now)
            sess.resize_owner = state["owner_client_id"]
            sess.resize_owner_ts = now if sess.resize_owner else 0.0
        else:
            return {"ok": False, "error": f"invalid own_block action {action!r}"}

        if state["geometry_applied"] and state["cols"] > 0 and state["rows"] > 0:
            self._apply_session_geometry(
                sess,
                state["cols"],
                state["rows"],
                pixel_w=state["pixel_w"],
                pixel_h=state["pixel_h"],
                owner=state["owner_client_id"],
            )

        return {
            "ok": True,
            "session": sess.name,
            "owner_client_id": state["owner_client_id"],
            "queue": state["queue"],
            "cols": sess.cols,
            "rows": sess.rows,
            "pixel_w": sess.pixel_w,
            "pixel_h": sess.pixel_h,
            "geometry_applied": state["geometry_applied"],
        }

    def _client_disconnect(self, client_id: str, *, grace_s: float = DEFAULT_OWNERSHIP_GRACE_S) -> dict[str, Any]:
        if not client_id:
            return {"ok": False, "error": "client_id required"}
        updated: list[str] = []
        now = time.time()
        for sess in self._sessions.values():
            if sess.resize_owner == client_id:
                sess.resize_owner = ""
                sess.resize_owner_ts = 0.0
            state = sess.ownership.on_disconnect(client_id, grace_s=grace_s, now=now)
            if state["geometry_applied"] and state["cols"] > 0 and state["rows"] > 0:
                sess.resize_owner = state["owner_client_id"]
                sess.resize_owner_ts = now
                self._apply_session_geometry(
                    sess,
                    state["cols"],
                    state["rows"],
                    pixel_w=state["pixel_w"],
                    pixel_h=state["pixel_h"],
                    owner=state["owner_client_id"],
                )
                updated.append(sess.name)
        return {"ok": True, "updated": updated}

    def _client_reconnect(self, client_id: str) -> dict[str, Any]:
        if not client_id:
            return {"ok": False, "error": "client_id required"}
        reclaimed: list[str] = []
        now = time.time()
        for sess in self._sessions.values():
            state = sess.ownership.on_reconnect(client_id, now=now)
            if state["reclaimed"] and state["cols"] > 0 and state["rows"] > 0:
                sess.resize_owner = client_id
                sess.resize_owner_ts = now
                self._apply_session_geometry(
                    sess,
                    state["cols"],
                    state["rows"],
                    pixel_w=state["pixel_w"],
                    pixel_h=state["pixel_h"],
                    owner=client_id,
                )
                reclaimed.append(sess.name)
        return {"ok": True, "reclaimed": reclaimed}

    def _soft_close_session(self, name: str, *, undoable_for_secs: int = DEFAULT_UNDOABLE_SECS) -> dict[str, Any]:
        sess = self._find_session(name)
        if sess is None:
            return {"ok": False, "error": f"session {name!r} not found"}
        clamped = max(0, min(MAX_UNDOABLE_SECS, int(undoable_for_secs)))
        if clamped == 0:
            killed = self._kill_session(sess.name, remove=True)
            return {
                "ok": killed,
                "name": sess.name,
                "killed": killed,
                "undoable": False,
                "undoable_for_secs": 0,
            }
        now = time.time()
        sess.status = "undoable"
        sess.undo_id = f"undo_{secrets.token_hex(6)}"
        sess.closed_at = now
        sess.undo_expires_at = now + clamped
        sess.undoable_for_secs = clamped
        self._flush_snapshot_now()
        return {
            "ok": True,
            "name": sess.name,
            "undoable": True,
            "undo_id": sess.undo_id,
            "undoable_for_secs": clamped,
            "entry": sess.to_undoable_dict(),
        }

    def _undo_close_session(self, undo_id_or_name: str) -> dict[str, Any]:
        self._reap_undoable()
        target = str(undo_id_or_name or "").strip()
        if not target:
            return {"ok": False, "error": "undo_id or session name required"}
        found: _PtySession | None = None
        for sess in self._sessions.values():
            if sess.status == "undoable" and (sess.undo_id == target or sess.name == target):
                found = sess
                break
        if found is None:
            try:
                norm = normalize_session_name(target)
                cand = self._sessions.get(norm)
                if cand is not None and cand.status == "undoable":
                    found = cand
            except ValueError:
                pass
        if found is None:
            return {"ok": False, "error": f"undoable session {target!r} not found or expired"}

        if found.is_process_alive():
            found.status = "running"
        elif found.transport is None and found.pid <= 0:
            found.status = "dormant"
        else:
            found.status = "exited"
        found.undo_id = ""
        found.closed_at = 0.0
        found.undo_expires_at = 0.0
        found.undoable_for_secs = 0
        self._persist_session(found, immediate_snapshot=True)
        return {"ok": True, "session": found.to_meta_dict()}

    def _list_undoable_entries(self) -> list[dict[str, Any]]:
        return [
            s.to_undoable_dict()
            for s in self._sessions.values()
            if s.status == "undoable"
        ]

    def _get_activity(self, name: str = "") -> dict[str, Any]:
        records: list[dict[str, Any]] = []
        if name:
            sess = self._find_session(name)
            if sess is None:
                return {"ok": False, "error": f"session {name!r} not found"}
            targets = [sess]
        else:
            targets = [s for s in self._sessions.values() if s.status != "undoable"]
        for sess in targets:
            skey = f"{self.node_ip}/{sess.name}"
            for rec in sess.osc7501.records():
                records.append(rec.to_dict(session_key=skey, node_ip=self.node_ip, name=sess.name))
        records.sort(key=lambda r: (int(r.get("priority", 0)), float(r.get("updated_at", 0.0))), reverse=True)
        return {"ok": True, "records": records}

    def _finalize_killed_session(self, sess: _PtySession, *, remove: bool) -> None:
        was_dormant = sess.status == "dormant"
        code = (
            sess.proc.poll()
            if sess.proc is not None
            else (sess.transport.poll_exit() if sess.transport is not None else None)
        )
        if isinstance(sess.transport, ShimTransport):
            self._unregister_pty_fd(sess)
            try:
                sess.transport.kill_and_close(grace_ms=350)
            except Exception:  # noqa: BLE001
                pass
        else:
            self._close_master_fd(sess)
        if not was_dormant and not sess._reaped and sess.status != "exited":
            sess._reaped = True
            sess.exit_code = -signal.SIGTERM if code is None else int(code)
            sess.status = "exited"
            cleared_act = sess.osc7501.on_process_exit(sess.exit_code)
            if cleared_act:
                self._broadcast_activity(sess, immediate=True)
            ev = sess.ring.append_exit(sess.exit_code)
            self._broadcast(sess, ev.to_wire(replay=False))
        else:
            sess.status = "exited"

        for conn in list(sess.subscribers):
            if not conn.out_buf:
                self._close_client(conn)
            else:
                conn.close_after_flush = True
                self._update_client_events(conn)
        sess.subscribers.clear()

        if remove:
            sess.vt.close()
            if self._sessions.get(sess.name) is sess:
                self._sessions.pop(sess.name, None)
                self._remove_session_file(sess.name)
                self.vt_store.remove(sess.name)
        else:
            if self._sessions.get(sess.name) is sess:
                self._persist_session(sess)

    def _complete_kill_job(self, job: _PendingKillJob) -> None:
        for sess in job.sessions:
            self._pending_kill_names.discard(sess.name)
            self._finalize_killed_session(sess, remove=job.remove)
        if job.sessions and job.flush_snapshot:
            self._flush_snapshot_now()
        if job.reply_conn is not None and job.reply_builder is not None:
            if job.reply_conn.fd in self._clients:
                self._queue_json(job.reply_conn, job.reply_builder(job.results))
        for waiter in job.waiters:
            waiter.pending_jobs -= 1
            if waiter.pending_jobs <= 0 and waiter.conn.fd in self._clients:
                self._queue_json(waiter.conn, waiter.builder(waiter.results))

    def _collect_session_kill_targets(
        self,
        sess: _PtySession,
        *,
        known_pgids: dict[int, int] | None = None,
        known_pids: dict[int, int] | None = None,
    ) -> tuple[dict[int, int], dict[int, int]]:
        """Collect all session pgids & verified descendant (pid -> start_ticks) BEFORE closing master_fd.

        Catches interactive job-control foreground and background process groups (P0-6)
        while guarding against PID reuse and never signaling the daemon's own pgrp.
        """
        my_pid = os.getpid()
        my_pgrp = os.getpgrp()
        pgids: dict[int, int] = dict(known_pgids or {})
        pids: dict[int, int] = dict(known_pids or {})

        if sess.status == "dormant" or sess.pid <= 0:
            return pgids, pids

        root_alive = is_same_process(sess.pid, sess.pid_start_ticks)
        if root_alive and sess.pgid > 0 and sess.pgid != my_pgrp:
            pgids[sess.pgid] = sess.pid_start_ticks

        # 1. Live foreground pgrp directly from controlling PTY (before closing!)
        if isinstance(sess.transport, ShimTransport) and sess.master_fd is not None:
            try:
                fg_pgid = int(sess.transport.probe_fg_pgid())
                if fg_pgid > 0 and fg_pgid != my_pgrp and fg_pgid not in pgids:
                    pgids[fg_pgid] = read_pid_start_ticks(fg_pgid)
            except OSError:
                pass
        elif sess.master_fd is not None and sess.master_fd >= 0:
            try:
                fg_pgid = int(os.tcgetpgrp(sess.master_fd))
                if fg_pgid > 0 and fg_pgid != my_pgrp and fg_pgid not in pgids:
                    pgids[fg_pgid] = read_pid_start_ticks(fg_pgid)
            except OSError:
                pass

        # 2. All current descendants from /proc (catches both foreground & background job pgids!)
        if root_alive:
            for d in collect_descendant_processes(sess.pid, max_pids=256):
                dpid = int(d.get("pid") or 0)
                dpgrp = int(d.get("pgrp") or 0)
                dticks = int(d.get("start_ticks") or 0)
                if dpid > 0 and dpid != my_pid:
                    pids[dpid] = dticks
                if dpgrp > 0 and dpgrp != my_pgrp:
                    if dpgrp == dpid:
                        pgids[dpgrp] = dticks
                    elif dpgrp not in pgids:
                        pgids[dpgrp] = read_pid_start_ticks(dpgrp)

        # 3. Previously probed foreground/descendants still matching their original start_ticks
        if sess.fg_pgid > 0 and sess.fg_pgid != my_pgrp:
            if sess.fg_pid > 0 and is_same_process(sess.fg_pid, sess.fg_start_ticks):
                pids[sess.fg_pid] = sess.fg_start_ticks
                if sess.fg_pgid not in pgids:
                    pgids[sess.fg_pgid] = (
                        sess.fg_start_ticks
                        if sess.fg_pgid == sess.fg_pid
                        else read_pid_start_ticks(sess.fg_pgid)
                    )
        for d in sess.descendants:
            dpid = int(d.get("pid") or 0)
            dpgrp = int(d.get("pgrp") or 0)
            dticks = int(d.get("start_ticks") or 0)
            if dpid > 0 and dpid != my_pid and dticks > 0 and is_same_process(dpid, dticks):
                pids[dpid] = dticks
                if dpgrp > 0 and dpgrp != my_pgrp and dpgrp not in pgids:
                    pgids[dpgrp] = dticks if dpgrp == dpid else read_pid_start_ticks(dpgrp)

        pgids.pop(my_pgrp, None)
        pids.pop(my_pid, None)
        return pgids, pids

    @staticmethod
    def _signal_session_targets(
        sess: _PtySession,
        pgids: dict[int, int],
        pids: dict[int, int],
        sigs: tuple[int, ...],
    ) -> bool:
        """Send *sigs* to all verified session pgids (and any escaped verified descendants).

        Returns True if any verified root or descendant process was alive when signaled.
        """
        my_pid = os.getpid()
        my_pgrp = os.getpgrp()
        root_alive = sess.is_process_alive() and is_same_process(sess.pid, sess.pid_start_ticks)
        live_pids: dict[int, int] = {}
        live_member_pgrps: set[int] = set()
        for dpid, dticks in pids.items():
            if dpid <= 0 or dpid == my_pid:
                continue
            if is_same_process(dpid, dticks):
                dpgrp, pstate, _ = _read_proc_stat_fields(dpid)
                if pstate == "Z":
                    continue
                live_pids[dpid] = dticks
                if dpgrp > 0 and dpgrp != my_pgrp:
                    live_member_pgrps.add(dpgrp)

        any_alive = root_alive or bool(live_pids)
        signaled_pgids: set[int] = set()
        for pgid, pticks in list(pgids.items()):
            if pgid <= 0 or pgid == my_pgrp:
                continue
            verified = False
            if pgid == sess.pgid:
                verified = root_alive or (pgid in live_member_pgrps)
            elif pgid in live_member_pgrps:
                verified = True
            elif pticks > 0 and is_same_process(pgid, pticks):
                verified = True
            elif pticks == 0 and root_alive:
                # Active tcgetpgrp on this session's open master_fd while root is verified alive
                verified = True
            if not verified:
                continue
            signaled_pgids.add(pgid)
            any_alive = True
            for sig in sigs:
                try:
                    os.killpg(pgid, sig)
                except (ProcessLookupError, PermissionError, OSError):
                    pass

        # Belt-and-suspenders: signal any verified live descendant that changed pgrp (e.g. setsid)
        for dpid in live_pids:
            dpgrp, _, _ = _read_proc_stat_fields(dpid)
            if dpgrp in signaled_pgids:
                continue
            for sig in sigs:
                try:
                    os.kill(dpid, sig)
                except (ProcessLookupError, PermissionError, OSError):
                    pass
        return any_alive

    @staticmethod
    def _session_has_live_targets(sess: _PtySession, pids: dict[int, int]) -> bool:
        if sess.status == "dormant":
            return False
        if sess.is_process_alive():
            return True
        my_pid = os.getpid()
        for dpid, dticks in pids.items():
            if dpid > 0 and dpid != my_pid and is_same_process(dpid, dticks):
                _, pstate, _ = _read_proc_stat_fields(dpid)
                if pstate != "Z":
                    return True
        return False

    def _find_pending_kill_job(self, session_name: str) -> _PendingKillJob | None:
        for job in self._pending_kills:
            for s in job.sessions:
                if s.name == session_name:
                    return job
        return None

    def _start_kill_sessions_parallel(
        self,
        names: list[str],
        *,
        remove: bool = True,
        grace_s: float = 0.35,
        flush_snapshot: bool = True,
        reply_conn: _ClientConn | None = None,
        reply_builder: Callable[[dict[str, bool]], dict[str, Any]] | None = None,
    ) -> dict[str, bool]:
        """Non-blocking parallel SIGHUP+SIGTERM -> deadline-tracked SIGKILL across all session pgids."""
        results: dict[str, bool] = {}
        targets: list[_PtySession] = []
        seen_names: set[str] = set()
        attached_jobs: list[_PendingKillJob] = []
        attached_job_ids: set[int] = set()

        for raw_name in names:
            sess = self._find_session(raw_name)
            if sess is None:
                results[raw_name] = False
                continue
            results[raw_name] = True
            if sess.name in seen_names:
                continue
            seen_names.add(sess.name)
            # Deduplicate sessions already being killed: attach reply waiter to existing job!
            if sess.name in self._pending_kill_names:
                existing_job = self._find_pending_kill_job(sess.name)
                if existing_job is not None:
                    if remove:
                        existing_job.remove = True
                    if flush_snapshot:
                        existing_job.flush_snapshot = True
                    jid = id(existing_job)
                    if jid not in attached_job_ids:
                        attached_job_ids.add(jid)
                        attached_jobs.append(existing_job)
                    continue
                self._pending_kill_names.discard(sess.name)
            targets.append(sess)

        # Phase 1: collect ALL session pgids (root + tcgetpgrp + /proc descendants) BEFORE
        # closing master_fd, verify is_same_process, and signal in parallel.
        session_pgids: dict[str, dict[int, int]] = {}
        session_pids: dict[str, dict[int, int]] = {}
        any_signaled = False
        grace_ms = int(max(0.05, float(grace_s)) * 1000)
        for sess in targets:
            if sess.status == "dormant":
                session_pgids[sess.name] = {}
                session_pids[sess.name] = {}
                continue
            pgids, pids = self._collect_session_kill_targets(sess)
            session_pgids[sess.name] = pgids
            session_pids[sess.name] = pids
            if self._signal_session_targets(sess, pgids, pids, (signal.SIGHUP, signal.SIGTERM)):
                any_signaled = True
            if isinstance(sess.transport, ShimTransport):
                self._unregister_pty_fd(sess)
                try:
                    sess.transport.kill_and_close(grace_ms=grace_ms)
                except Exception:  # noqa: BLE001
                    pass

        new_pending_job: _PendingKillJob | None = None
        if targets:
            job = _PendingKillJob(
                sessions=targets,
                results=results,
                remove=remove,
                flush_snapshot=flush_snapshot,
                deadline_mono=time.monotonic() + max(0.05, float(grace_s)),
                session_pgids=session_pgids,
                session_pids=session_pids,
            )
            still_alive = [
                s
                for s in targets
                if self._session_has_live_targets(s, session_pids.get(s.name, {}))
            ]
            if not any_signaled or not still_alive:
                self._complete_kill_job(job)
            else:
                for sess in targets:
                    self._pending_kill_names.add(sess.name)
                self._pending_kills.append(job)
                new_pending_job = job

        pending_for_reply: list[_PendingKillJob] = list(attached_jobs)
        if new_pending_job is not None:
            pending_for_reply.append(new_pending_job)

        if reply_conn is not None and reply_builder is not None:
            if pending_for_reply:
                waiter = _KillReplyWaiter(
                    conn=reply_conn,
                    builder=reply_builder,
                    results=results,
                    pending_jobs=len(pending_for_reply),
                )
                for pjob in pending_for_reply:
                    pjob.waiters.append(waiter)
            elif reply_conn.fd in self._clients:
                self._queue_json(reply_conn, reply_builder(results))

        return results

    def _tick_pending_kills(self) -> None:
        """Advance non-blocking parallel kill deadlines without sleeping in the selector loop."""
        if not self._pending_kills:
            return
        now_mono = time.monotonic()
        remaining: list[_PendingKillJob] = []
        for job in self._pending_kills:
            alive_sessions: list[_PtySession] = []
            for sess in job.sessions:
                pgids, pids = self._collect_session_kill_targets(
                    sess,
                    known_pgids=job.session_pgids.get(sess.name),
                    known_pids=job.session_pids.get(sess.name),
                )
                job.session_pgids[sess.name] = pgids
                job.session_pids[sess.name] = pids
                if self._session_has_live_targets(sess, pids):
                    alive_sessions.append(sess)
            if not alive_sessions:
                self._complete_kill_job(job)
                continue
            if not job.sigkill_sent:
                if now_mono >= job.deadline_mono:
                    for sess in alive_sessions:
                        self._signal_session_targets(
                            sess,
                            job.session_pgids.get(sess.name, {}),
                            job.session_pids.get(sess.name, {}),
                            (signal.SIGKILL,),
                        )
                    job.sigkill_sent = True
                    job.kill_deadline_mono = now_mono + 0.5
                remaining.append(job)
            else:
                if now_mono >= job.kill_deadline_mono:
                    self._complete_kill_job(job)
                else:
                    remaining.append(job)
        self._pending_kills = remaining

    def _kill_sessions_parallel(
        self,
        names: list[str],
        *,
        remove: bool = True,
        grace_s: float = 0.35,
        flush_snapshot: bool = True,
    ) -> dict[str, bool]:
        """Synchronous parallel kill used ONLY during daemon shutdown cleanup()."""
        results = self._start_kill_sessions_parallel(
            names, remove=remove, grace_s=grace_s, flush_snapshot=flush_snapshot
        )
        # Drain pending kills synchronously when called outside serve_forever() (e.g. cleanup()).
        while self._pending_kills:
            self._tick_pending_kills()
            if self._pending_kills:
                time.sleep(0.01)
        return results

    def _kill_session(self, name: str, *, remove: bool = True) -> bool:
        res = self._kill_sessions_parallel([name], remove=remove)
        return bool(res.get(name, False))

    def _attach_client(self, conn: _ClientConn, req: dict[str, Any]) -> None:
        name = str(req.get("name") or req.get("session") or "")
        sess = self._find_session(name)
        if sess is None or sess.status == "undoable":
            self._queue_json(conn, {"type": "error", "ok": False, "error": f"session {name!r} not found"})
            conn.close_after_flush = True
            return

        since_seq = max(0, int(req.get("since_seq") or 0))
        client_id = _clamp_utf8(
            str(req.get("client_id") or f"c-{secrets.token_hex(6)}"), MAX_CLIENT_ID_BYTES
        )
        conn.mode = "stream"
        conn.session_name = sess.name
        conn.client_id = client_id

        # REX-08: Automatic reclaim if previous owner reconnects within 60s grace window.
        # Run BEFORE appending conn to sess.subscribers so broadcast `resize` is NEVER
        # queued ahead of `ready`!
        reclaim_state = sess.ownership.on_reconnect(client_id)
        if reclaim_state.get("reclaimed") and reclaim_state.get("cols") and reclaim_state.get("rows"):
            sess.resize_owner = client_id
            sess.resize_owner_ts = time.time()
            self._apply_session_geometry(
                sess,
                reclaim_state["cols"],
                reclaim_state["rows"],
                pixel_w=reclaim_state.get("pixel_w", 0),
                pixel_h=reclaim_state.get("pixel_h", 0),
                owner=client_id,
            )

        # P0-3: Cap replay wire bytes strictly to DEFAULT_ATTACH_REPLAY_MAX_BYTES (4 MiB)
        # so base64+JSON expansion NEVER overflows DEFAULT_STREAM_OUTBUF_MAX (8 MiB) mid-replay!
        replay_events, truncated = sess.ring.events_since(
            since_seq, max_wire_bytes=DEFAULT_ATTACH_REPLAY_MAX_BYTES
        )
        effective_base_seq = sess.ring.base_seq
        if truncated:
            if replay_events:
                first_seq = int(replay_events[0].get("seq") or 0)
                if first_seq > 0:
                    effective_base_seq = max(effective_base_seq, first_seq - 1)
            else:
                effective_base_seq = max(effective_base_seq, sess.ring.seq)
        self._queue_json(
            conn,
            {
                "type": "ready",
                "ok": True,
                "name": sess.name,
                "entity_id": sess.entity_id,
                "cols": sess.cols,
                "rows": sess.rows,
                "pixel_w": sess.pixel_w,
                "pixel_h": sess.pixel_h,
                "initial_cols": sess.ring.base_geom[0],
                "initial_rows": sess.ring.base_geom[1],
                "status": sess.status,
                "dormant": sess.status == "dormant",
                "exit_code": sess.exit_code,
                "pid": sess.pid,
                "seq": sess.ring.seq,
                "base_seq": effective_base_seq,
                "truncated": truncated,
                "client_id": client_id,
            },
        )
        # REX-07: Explicit seq_gap signal before replaying available ring bytes
        if truncated:
            self._queue_json(
                conn,
                {
                    "type": "seq_gap",
                    "requested_seq": since_seq,
                    "base_seq": effective_base_seq,
                    "seq": effective_base_seq,
                },
            )
        for ev in replay_events:
            if conn.fd not in self._clients:
                return
            self._queue_json(conn, ev)
        if conn.fd in self._clients:
            self._queue_json(conn, {"type": "replay_done", "seq": sess.ring.seq})
        if conn.fd in self._clients and sess.status == "dormant":
            self._queue_json(
                conn,
                {
                    "type": "session_dormant",
                    "session": sess.name,
                    "provider": sess.detected_provider or sess.provider,
                    "bound_session_id": sess.provider_session_id,
                    "cwd": sess.live_cwd or sess.resolved_cwd or sess.cwd,
                    "reason": "host_or_daemon_restart",
                },
            )
        if conn.fd in self._clients:
            if conn not in sess.subscribers:
                sess.subscribers.append(conn)
            # REX-05: New healthy client immediately resumes a backpressured PTY!
            self._refresh_session_backpressure(sess)


def run_daemon(
    runtime_dir: str | None = None,
    *,
    node_ip: str = "127.0.0.1",
    ring_max_bytes: int = DEFAULT_RING_MAX_BYTES,
    resize_lease_ttl: float = DEFAULT_RESIZE_LEASE_TTL,
    state_dir: str | None = None,
) -> int:
    """Run the PTY daemon in the current process until stopped."""
    daemon = PtyDaemon(
        runtime_dir=runtime_dir,
        node_ip=node_ip,
        ring_max_bytes=ring_max_bytes,
        resize_lease_ttl=resize_lease_ttl,
        state_dir=state_dir,
    )
    try:
        daemon.serve_forever()
    except PtyDaemonAlreadyRunningError as exc:
        try:
            sys.stderr.write(f"[native_pty] {exc}; refusing to split-brain\n")
            sys.stderr.flush()
        except OSError:
            pass
        return 0
    return 0


# ===================================================================== Stream & Client


class PtyStream:
    """Attached streaming Unix-socket client for one Native PTY session."""

    def __init__(self, sock: socket.socket, ready: dict[str, Any]) -> None:
        self._sock = sock
        # Keep the shared socket in blocking mode without timeout; read_event() uses
        # select.select() for deadlines so concurrent sendall() calls never inherit short timeouts.
        try:
            self._sock.settimeout(None)
        except OSError:
            pass
        self.ready = ready
        self.name = str(ready.get("name") or "")
        self.client_id = str(ready.get("client_id") or "")
        self.cols = int(ready.get("cols") or 120)
        self.rows = int(ready.get("rows") or 36)
        self.truncated = bool(ready.get("truncated", False))
        self.base_seq = int(ready.get("base_seq") or 0)
        self.last_seq = 0
        self.eof = False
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
                self.eof = True
                return {"type": "eof"}
            if deadline is not None:
                rem = deadline - time.monotonic()
                if rem <= 0:
                    return None
                try:
                    readable, _, _ = select.select([self._sock], [], [], rem)
                except (OSError, ValueError):
                    self.eof = True
                    return {"type": "eof"}
                if not readable:
                    return None
            try:
                chunk = self._sock.recv(65536)
            except BlockingIOError:
                continue
            except socket.timeout:
                return None
            except OSError:
                self.eof = True
                return {"type": "eof"}
            if not chunk:
                self.eof = True
                return {"type": "eof"}
            self._buf += chunk

    def read_replay(self, timeout: float = 5.0) -> list[dict[str, Any]]:
        """Consume all replayed events until `replay_done` (propagating `eof` cleanly)."""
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
            if etype == "replay_done":
                break
            if etype == "eof":
                self.eof = True
                events.append(ev)
                break
            events.append(ev)
        return events

    def write(
        self,
        data: bytes,
        *,
        submit: bool = False,
        bracketed_paste: bool = False,
        submit_delay_ms: int | None = None,
    ) -> None:
        if not data and not submit:
            return
        req: dict[str, Any] = {
            "op": "write",
            "name": self.name,
            "data_b64": base64.b64encode(data).decode("ascii"),
            "submit": bool(submit),
            "bracketed_paste": bool(bracketed_paste),
        }
        if submit_delay_ms is not None:
            req["submit_delay_ms"] = int(submit_delay_ms)
        self._send_json(req)

    def resize(
        self,
        cols: int,
        rows: int,
        *,
        pixel_w: int = 0,
        pixel_h: int = 0,
        force: bool = False,
    ) -> None:
        self._send_json(
            {
                "op": "resize",
                "name": self.name,
                "cols": int(cols),
                "rows": int(rows),
                "pixel_w": int(pixel_w),
                "pixel_h": int(pixel_h),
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


_SPAWNED_DAEMON_PROCS_LOCK = threading.Lock()
_SPAWNED_DAEMON_PROCS: dict[str, subprocess.Popen] = {}


def _track_spawned_daemon(runtime_dir: str, proc: subprocess.Popen) -> None:
    with _SPAWNED_DAEMON_PROCS_LOCK:
        # Opportunistically reap any previously exited tracked daemons
        for rdir, old in list(_SPAWNED_DAEMON_PROCS.items()):
            try:
                if old.poll() is not None:
                    _SPAWNED_DAEMON_PROCS.pop(rdir, None)
            except Exception:  # noqa: BLE001
                _SPAWNED_DAEMON_PROCS.pop(rdir, None)
        _SPAWNED_DAEMON_PROCS[runtime_dir] = proc


def _reap_spawned_daemon(runtime_dir: str, *, timeout: float = 3.0) -> None:
    with _SPAWNED_DAEMON_PROCS_LOCK:
        proc = _SPAWNED_DAEMON_PROCS.pop(runtime_dir, None)
    if proc is None:
        return
    try:
        if proc.poll() is None:
            proc.wait(timeout=max(0.05, float(timeout)))
    except Exception:  # noqa: BLE001
        pass


class NativePtyClient:
    """Unix-socket client for the independent per-node PtyDaemon."""

    def __init__(
        self,
        runtime_dir: str | None = None,
        *,
        node_ip: str = "127.0.0.1",
        auto_start: bool = True,
        daemon_timeout: float = 10.0,
        ring_max_bytes: int = DEFAULT_RING_MAX_BYTES,
        resize_lease_ttl: float = DEFAULT_RESIZE_LEASE_TTL,
        state_dir: str | None = None,
    ) -> None:
        self.socket_path_override = default_pty_socket_path(runtime_dir)
        self.runtime_dir = os.path.dirname(self.socket_path_override)
        self.node_ip = node_ip
        self.auto_start = auto_start
        self.daemon_timeout = float(daemon_timeout)
        self.ring_max_bytes = int(ring_max_bytes)
        self.resize_lease_ttl = float(resize_lease_ttl)
        self.state_dir = state_dir

    @property
    def socket_path(self) -> str:
        return self.socket_path_override

    @property
    def pid_path(self) -> str:
        return os.path.join(self.runtime_dir, "daemon.pid")

    @property
    def log_path(self) -> str:
        return os.path.join(self.runtime_dir, "daemon.log")

    @property
    def lock_path(self) -> str:
        return os.path.join(self.runtime_dir, "daemon.lock")

    @property
    def spawn_lock_path(self) -> str:
        return os.path.join(self.runtime_dir, "daemon.spawn.lock")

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
        """Ensure the detached PtyDaemon is running for this runtime_dir.

        Split-brain safety: NEVER unlinks ``daemon.sock`` or spawns a second daemon
        when ``daemon.lock`` (persistent flock) or ``daemon.pid`` indicates an existing
        PtyDaemon process is still alive. Under high host load, retries ``ping`` with
        backoff and raises ``PtyDaemonBusyError`` if still unresponsive.
        """
        try:
            res = self.ping(timeout=1.5)
            if res.get("ok"):
                return res
        except Exception:  # noqa: BLE001
            pass

        os.makedirs(self.runtime_dir, mode=0o700, exist_ok=True)
        with open(self.spawn_lock_path, "a+", encoding="utf-8") as lock_f:
            fcntl.flock(lock_f.fileno(), fcntl.LOCK_EX)
            try:
                try:
                    res = self.ping(timeout=1.5)
                    if res.get("ok"):
                        return res
                except Exception:  # noqa: BLE001
                    pass

                # Authoritative liveness check BEFORE touching daemon.sock!
                alive, existing_pid, reason = _probe_existing_daemon(self.runtime_dir)
                if alive:
                    busy_budget = max(0.5, float(self.daemon_timeout))
                    busy_deadline = time.monotonic() + busy_budget
                    attempt = 0
                    last_err = ""
                    while time.monotonic() < busy_deadline:
                        attempt += 1
                        remaining = busy_deadline - time.monotonic()
                        if remaining <= 0:
                            break
                        ping_t = min(remaining, min(4.0, 1.5 + 0.5 * attempt))
                        try:
                            res = self.ping(timeout=max(0.2, ping_t))
                            if res.get("ok"):
                                return res
                        except Exception as exc:  # noqa: BLE001
                            last_err = f"{type(exc).__name__}: {exc}"
                        alive, existing_pid, reason = _probe_existing_daemon(self.runtime_dir)
                        if not alive:
                            break
                        sleep_s = min(0.5, max(0.05, busy_deadline - time.monotonic()))
                        if sleep_s > 0:
                            time.sleep(sleep_s)
                    if alive:
                        raise PtyDaemonBusyError(
                            f"PtyDaemon pid={existing_pid} ({reason}) is still alive at "
                            f"{self.socket_path} but unresponsive after {busy_budget:.1f}s "
                            f"(last_err={last_err!r}); refusing to unlink socket / split-brain"
                        )

                # Never unlink daemon.sock without holding daemon.lock (TOCTOU orphan hazard);
                # PtyDaemon._bind_socket() unlinks stale daemon.sock strictly after acquiring daemon.lock.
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
                if self.state_dir:
                    cmd.extend(["--state-dir", self.state_dir])
                daemon_env = strip_internal_daemon_env(os.environ, keep_runtime_paths=True)
                proc: subprocess.Popen | None = None
                with open(self.log_path, "ab") as log_f:
                    proc = subprocess.Popen(
                        cmd,
                        stdin=subprocess.DEVNULL,
                        stdout=log_f,
                        stderr=log_f,
                        env=daemon_env,
                        start_new_session=True,
                        close_fds=True,
                    )

                deadline = time.monotonic() + self.daemon_timeout
                last_err = ""
                while time.monotonic() < deadline:
                    try:
                        res = self.ping(timeout=1.0)
                        if res.get("ok"):
                            if proc is not None:
                                _track_spawned_daemon(self.runtime_dir, proc)
                            return res
                    except Exception as exc:  # noqa: BLE001
                        last_err = f"{type(exc).__name__}: {exc}"
                    if proc is not None:
                        rc = proc.poll()
                        if rc is not None:
                            # Reaped early-exiting child; check once more if another daemon won the lock.
                            proc = None
                            try:
                                res = self.ping(timeout=1.0)
                                if res.get("ok"):
                                    return res
                            except Exception as exc:  # noqa: BLE001
                                last_err = f"{type(exc).__name__}: {exc}"
                            if rc != 0:
                                break
                            alive_now, _, _ = _probe_existing_daemon(self.runtime_dir)
                            if not alive_now:
                                break
                    time.sleep(0.03)

                # P2-5: Cleanly terminate and reap spawned Popen on startup failure so no zombie leaks.
                if proc is not None:
                    if proc.poll() is None:
                        try:
                            proc.terminate()
                            proc.wait(timeout=1.0)
                        except Exception:  # noqa: BLE001
                            try:
                                proc.kill()
                                proc.wait(timeout=1.0)
                            except Exception:  # noqa: BLE001
                                pass
                    else:
                        try:
                            proc.wait(timeout=0.1)
                        except Exception:  # noqa: BLE001
                            pass

                log_tail = ""
                try:
                    with open(self.log_path, "rb") as lf:
                        lf.seek(0, os.SEEK_END)
                        size = lf.tell()
                        lf.seek(max(0, size - 4096), os.SEEK_SET)
                        log_tail = lf.read(4096).decode("utf-8", errors="replace")[-1000:]
                except OSError:
                    pass
                raise RuntimeError(
                    f"failed to start PtyDaemon at {self.socket_path} within {self.daemon_timeout}s "
                    f"(last_err={last_err!r}, log={log_tail!r})"
                )
            finally:
                fcntl.flock(lock_f.fileno(), fcntl.LOCK_UN)

    def list_sessions(self, *, include_undoable: bool = False) -> list[dict[str, Any]]:
        res = self._rpc({"op": "list", "include_undoable": bool(include_undoable)})
        if not res.get("ok"):
            raise RuntimeError(str(res.get("error") or "list failed"))
        return list(res.get("sessions") or [])

    def restored_sessions(self) -> dict[str, dict[str, Any]]:
        res = self._rpc({"op": "restored_sessions"})
        if not res.get("ok"):
            return {}
        return dict(res.get("sessions") or {})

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
            "pixel_w": spec.pixel_w,
            "pixel_h": spec.pixel_h,
            "entity_id": spec.entity_id,
            "block_type": spec.block_type,
            "resume_id": spec.resume_id,
            "ephemeral": bool(spec.ephemeral),
        }
        if spec.systemd_scope is not None:
            req["systemd_scope"] = bool(spec.systemd_scope)
        if spec.command is not None:
            req["command"] = list(spec.command)
        env_map: dict[str, str] = dict(spec.env) if spec.env is not None else {}
        # Keep KORE_SERVER_URL and KORE_SERVER consistent: an explicit value on
        # spec.env must NOT be overridden or split by a stale value in os.environ.
        explicit_srv = (
            str(env_map.get("KORE_SERVER_URL") or "").strip()
            or str(env_map.get("KORE_SERVER") or "").strip()
        )
        if explicit_srv:
            env_map.setdefault("KORE_SERVER_URL", explicit_srv)
            env_map.setdefault("KORE_SERVER", explicit_srv)
        else:
            env_srv = (
                os.environ.get("KORE_SERVER_URL", "").strip()
                or os.environ.get("KORE_SERVER", "").strip()
            )
            if env_srv:
                env_map["KORE_SERVER_URL"] = env_srv
                env_map["KORE_SERVER"] = env_srv
        # Forward caller's token/bin/virtual-ssh-agent env if not already specified on spec.env
        for k in (
            "KORE_WB_TOKEN",
            "KORE_BIN_DIR",
        ):
            if k not in env_map:
                val = os.environ.get(k, "").strip()
                if val:
                    env_map[k] = val
        if "SSH_AUTH_SOCK" not in env_map:
            virt_ssh = os.environ.get("KORE_VIRTUAL_SSH_AUTH_SOCK", "").strip()
            if virt_ssh:
                env_map["SSH_AUTH_SOCK"] = virt_ssh
        if env_map:
            req["env"] = env_map
        res = self._rpc(req, timeout=10.0)
        if not res.get("ok"):
            err = str(res.get("error") or "create failed")
            if "FileExistsError" in err or "already exists" in err:
                raise FileExistsError(err)
            raise RuntimeError(err)
        return dict(res["session"])

    def write(
        self,
        name: str,
        data: bytes,
        *,
        auto_wake: bool = False,
        submit: bool = False,
        bracketed_paste: bool = False,
        submit_delay_ms: int | None = None,
    ) -> int:
        req: dict[str, Any] = {
            "op": "write",
            "name": name,
            "data_b64": base64.b64encode(data).decode("ascii"),
        }
        if submit:
            req["submit"] = True
        if bracketed_paste:
            req["bracketed_paste"] = True
        if submit_delay_ms is not None:
            req["submit_delay_ms"] = int(submit_delay_ms)
        if auto_wake:
            req["auto_wake"] = True
        res = self._rpc(req)
        if not res.get("ok"):
            raise RuntimeError(str(res.get("error") or "write failed"))
        return int(res.get("written") or 0)

    def write_atomic(
        self,
        name: str,
        data: bytes,
        *,
        submit: bool = False,
        bracketed_paste: bool = False,
        submit_delay_ms: int | None = None,
        auto_wake: bool = False,
    ) -> int:
        req: dict[str, Any] = {
            "op": "write_atomic",
            "name": name,
            "data_b64": base64.b64encode(data).decode("ascii"),
            "submit": bool(submit),
            "bracketed_paste": bool(bracketed_paste),
        }
        if submit_delay_ms is not None:
            req["submit_delay_ms"] = int(submit_delay_ms)
        if auto_wake:
            req["auto_wake"] = True
        res = self._rpc(req)
        if not res.get("ok"):
            raise RuntimeError(str(res.get("error") or "write_atomic failed"))
        return int(res.get("written") or 0)

    def resize(
        self,
        name: str,
        cols: int,
        rows: int,
        *,
        pixel_w: int = 0,
        pixel_h: int = 0,
        owner: str = "",
        force: bool = False,
    ) -> dict[str, Any]:
        return self._rpc(
            {
                "op": "resize",
                "name": name,
                "cols": int(cols),
                "rows": int(rows),
                "pixel_w": int(pixel_w),
                "pixel_h": int(pixel_h),
                "owner": owner,
                "force": bool(force),
            }
        )

    def release_resize(self, name: str, owner: str) -> dict[str, Any]:
        return self._rpc({"op": "release_resize", "name": name, "owner": owner})

    def own_block(
        self,
        name: str,
        *,
        client_id: str,
        action: str = "take",
        cols: int = 0,
        rows: int = 0,
        pixel_w: int = 0,
        pixel_h: int = 0,
    ) -> dict[str, Any]:
        return self._rpc(
            {
                "op": "pty_own_block",
                "session": name,
                "client_id": client_id,
                "action": action,
                "cols": int(cols),
                "rows": int(rows),
                "pixel_w": int(pixel_w),
                "pixel_h": int(pixel_h),
            }
        )

    def disown_block(self, name: str, *, client_id: str) -> dict[str, Any]:
        return self.own_block(name, client_id=client_id, action="disown")

    def client_disconnect(
        self, client_id: str, *, grace_s: float = DEFAULT_OWNERSHIP_GRACE_S
    ) -> dict[str, Any]:
        return self._rpc(
            {"op": "pty_client_disconnect", "client_id": client_id, "grace_s": float(grace_s)}
        )

    pty_client_disconnect = client_disconnect

    def client_reconnect(self, client_id: str) -> dict[str, Any]:
        return self._rpc({"op": "pty_client_reconnect", "client_id": client_id})

    pty_client_reconnect = client_reconnect

    def kill(self, name: str, *, remove: bool = True) -> bool:
        res = self._rpc({"op": "kill", "name": name, "remove": bool(remove)}, timeout=10.0)
        return bool(res.get("ok"))

    def kill_many(self, names: list[str], *, remove: bool = True) -> dict[str, bool]:
        res = self._rpc({"op": "kill_many", "names": list(names), "remove": bool(remove)}, timeout=15.0)
        return dict(res.get("results") or {})

    def close_session(
        self, name: str, *, undoable_for_secs: int = DEFAULT_UNDOABLE_SECS
    ) -> dict[str, Any]:
        return self._rpc(
            {"op": "pty_close", "session": name, "undoable_for_secs": int(undoable_for_secs)},
            timeout=10.0,
        )

    def undo_close(self, undo_id_or_name: str) -> dict[str, Any]:
        return self._rpc({"op": "pty_undo_close", "undo_id": undo_id_or_name}, timeout=5.0)

    def list_undoable(self) -> list[dict[str, Any]]:
        res = self._rpc({"op": "pty_list_undoable"}, timeout=5.0)
        return list(res.get("entries") or [])

    def activity(self, name: str = "") -> dict[str, Any]:
        return self._rpc({"op": "pty_activity", "session": name}, timeout=5.0)

    def activity_ack(self, name: str, *, record_id: str | None = None) -> dict[str, Any]:
        req: dict[str, Any] = {"op": "pty_activity_ack", "session": name}
        if record_id is not None:
            req["record_id"] = record_id
        return self._rpc(req, timeout=5.0)

    def resume_intent(self, name: str) -> dict[str, Any]:
        return self._rpc({"op": "pty_resume_intent", "session": name}, timeout=5.0)

    def restore_session(
        self,
        name: str,
        *,
        trust_rules: list[str] | None = None,
        allow_root: bool = False,
        spawn_path: str | None = None,
        require_resolved_binary: bool = True,
    ) -> dict[str, Any]:
        req: dict[str, Any] = {
            "op": "pty_restore_session",
            "session": name,
            "allow_root": bool(allow_root),
            "require_resolved_binary": bool(require_resolved_binary),
        }
        if trust_rules is not None:
            req["trust_rules"] = list(trust_rules)
        if spawn_path is not None:
            req["spawn_path"] = spawn_path
        return self._rpc(req, timeout=10.0)

    pty_restore_session = restore_session

    def snapshot(
        self,
        name: str,
        *,
        compress: bool = True,
        fmt: str = "wire",
        max_scrollback_bytes: int = 4 * 1024 * 1024,
        include_scrollback: bool = True,
    ) -> dict[str, Any]:
        return self._rpc(
            {
                "op": "pty_snapshot",
                "session": name,
                "compress": bool(compress),
                "format": fmt,
                "max_scrollback_bytes": int(max_scrollback_bytes),
                "include_scrollback": bool(include_scrollback),
            },
            timeout=10.0,
        )

    pty_snapshot = snapshot

    def recovery_snapshot(
        self,
        name: str,
        *,
        compress: bool = True,
        fmt: str = "wire",
    ) -> dict[str, Any]:
        return self._rpc(
            {
                "op": "pty_recovery_snapshot",
                "session": name,
                "compress": bool(compress),
                "format": fmt,
            },
            timeout=10.0,
        )

    pty_recovery_snapshot = recovery_snapshot

    def format_slice(
        self,
        name: str,
        *,
        mode: str = "viewport",
        lines: int = 120,
        ansi: bool = False,
        max_bytes: int = 262144,
        inline_limit: int = 524288,
    ) -> dict[str, Any]:
        return self._rpc(
            {
                "op": "pty_format_slice",
                "session": name,
                "mode": mode,
                "lines": int(lines),
                "ansi": bool(ansi),
                "max_bytes": int(max_bytes),
                "inline_limit": int(inline_limit),
            },
            timeout=10.0,
        )

    pty_format_slice = format_slice

    def blob_read(self, blob_id: str, *, offset: int = 0, max_bytes: int = 65536) -> dict[str, Any]:
        return self._rpc(
            {
                "op": "pty_blob_read",
                "blob_id": blob_id,
                "offset": int(offset),
                "max_bytes": int(max_bytes),
            },
            timeout=5.0,
        )

    pty_blob_read = blob_read

    def flush_snapshot(self) -> dict[str, Any]:
        return self._rpc({"op": "flush_snapshot"}, timeout=5.0)

    def events_since(self, name: str, *, since_seq: int = 0) -> dict[str, Any]:
        return self._rpc(
            {
                "op": "pty_events_since",
                "session": name,
                "name": name,
                "since_seq": max(0, int(since_seq)),
            },
            timeout=5.0,
        )

    def read_tail(
        self,
        name: str,
        *,
        lines: int = 120,
        ansi: bool = False,
        max_bytes: int = 262144,
        screen: bool = False,
    ) -> dict[str, Any]:
        req: dict[str, Any] = {
            "op": "read",
            "name": name,
            "lines": int(lines),
            "ansi": bool(ansi),
            "max_bytes": int(max_bytes),
        }
        if screen:
            req["screen"] = True
        return self._rpc(req, timeout=5.0)

    def promote(self, name: str) -> dict[str, Any]:
        return self._rpc({"op": "promote", "name": name}, timeout=5.0)

    def update_binding(self, name: str, **kwargs: Any) -> dict[str, Any]:
        payload: dict[str, Any] = {"op": "update_binding", "name": name, "session": name}
        for k, v in kwargs.items():
            if v is not None:
                payload[k] = v
        return self._rpc(payload, timeout=5.0)

    pty_update_binding = update_binding

    def wake(
        self,
        name: str,
        *,
        command: list[str] | tuple[str, ...] | str | None = None,
        cwd: str | None = None,
        provider: str | None = None,
        resume_id: str | None = None,
        cols: int | None = None,
        rows: int | None = None,
        **kwargs: Any,
    ) -> dict[str, Any]:
        payload: dict[str, Any] = {"op": "wake", "name": name, "session": name}
        if command is not None:
            if isinstance(command, str):
                parsed = shlex.split(command)
                if parsed:
                    payload["command"] = parsed
            elif isinstance(command, (list, tuple)):
                payload["command"] = [str(x) for x in command]
            else:
                payload["command"] = [str(command)]
        if cwd is not None:
            payload["cwd"] = str(cwd)
        if provider is not None:
            payload["provider"] = str(provider)
        if resume_id is not None:
            payload["resume_id"] = str(resume_id)
        if cols is not None:
            payload["cols"] = int(cols)
        if rows is not None:
            payload["rows"] = int(rows)
        for k, v in kwargs.items():
            if v is not None and k not in payload:
                payload[k] = v
        return self._rpc(payload, timeout=10.0)

    pty_wake = wake

    def reload(self, *, timeout: float = 10.0) -> dict[str, Any]:
        """Hot-reload PtyDaemon with zero dropped shims and wait for the replacement PID."""
        budget = max(1.0, float(timeout))
        deadline = time.monotonic() + budget
        old_pid = 0
        try:
            p = self.ping(timeout=min(1.5, budget))
            if p.get("ok"):
                old_pid = int(p.get("pid") or 0)
        except Exception:  # noqa: BLE001
            old_pid = _read_pidfile_int(self.pid_path) or 0

        try:
            res = self._raw_rpc({"op": "reload"}, timeout=min(5.0, budget))
            if res.get("old_pid"):
                old_pid = int(res["old_pid"])
        except Exception as exc:  # noqa: BLE001
            # Connection drop right after reload request can happen if daemon exits quickly
            if old_pid <= 0:
                return {"ok": False, "error": f"reload failed: {type(exc).__name__}: {exc}"}

        _reap_spawned_daemon(self.runtime_dir, timeout=1.0)
        last_err = ""
        while time.monotonic() < deadline:
            try:
                p2 = self.ping(timeout=0.8)
                if p2.get("ok"):
                    new_pid = int(p2.get("pid") or 0)
                    if new_pid > 0 and new_pid != old_pid:
                        return {"ok": True, "old_pid": old_pid, "new_pid": new_pid}
            except Exception as exc:  # noqa: BLE001
                last_err = f"{type(exc).__name__}: {exc}"
            time.sleep(0.05)
        return {
            "ok": False,
            "old_pid": old_pid,
            "new_pid": 0,
            "error": f"timed out waiting for reloaded PtyDaemon (last_err={last_err!r})",
        }

    pty_reload = reload

    def _open_stream_once(
        self,
        op: str,
        name: str,
        *,
        since_seq: int,
        client_id: str,
        timeout: float,
    ) -> PtyStream:
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(timeout)
        try:
            sock.connect(self.socket_path)
            req = {
                "op": op,
                "session": name,
                "name": name,
                "since_seq": max(0, int(since_seq)),
                "client_id": client_id,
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

    def open_stream(
        self,
        name: str,
        *,
        since_seq: int = 0,
        client_id: str = "",
        timeout: float = 5.0,
        prefer_op: str = "attach",
    ) -> PtyStream:
        """Open a live PTY event stream with zero-downtime legacy PtyDaemon compat.

        Uses ``op='attach'`` by default (supported by both pre-upgrade legacy and
        current daemons). If a caller requests ``prefer_op='stream'`` against a
        legacy daemon returning ``unknown op 'stream'``, transparently falls back
        to ``op='attach'`` (and vice versa).
        """
        if self.auto_start:
            self.ensure_daemon()
        cid = client_id or f"c-{secrets.token_hex(6)}"
        primary_op = "stream" if prefer_op == "stream" else "attach"
        fallback_op = "attach" if primary_op == "stream" else "stream"
        try:
            return self._open_stream_once(
                primary_op, name, since_seq=since_seq, client_id=cid, timeout=timeout
            )
        except RuntimeError as exc:
            msg = str(exc).lower()
            if "unknown op" in msg and primary_op in msg:
                return self._open_stream_once(
                    fallback_op, name, since_seq=since_seq, client_id=cid, timeout=timeout
                )
            raise

    def shutdown(self, *, kill_sessions: bool = True) -> bool:
        if not os.path.exists(self.socket_path):
            _reap_spawned_daemon(self.runtime_dir, timeout=0.5)
            return False
        try:
            res = self._raw_rpc(
                {"op": "shutdown", "kill_sessions": bool(kill_sessions)}, timeout=5.0
            )
            ok = bool(res.get("ok"))
            if ok:
                _reap_spawned_daemon(self.runtime_dir, timeout=3.0)
            return ok
        except OSError:
            _reap_spawned_daemon(self.runtime_dir, timeout=0.5)
            return False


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
        state_dir: str | None = None,
    ) -> None:
        self.client = client or NativePtyClient(
            runtime_dir=runtime_dir,
            node_ip=node_ip,
            ring_max_bytes=ring_max_bytes,
            resize_lease_ttl=resize_lease_ttl,
            state_dir=state_dir,
        )

    def list_sessions(self) -> list[SessionMeta]:
        return [SessionMeta.from_dict(rec) for rec in self.client.list_sessions()]

    def create(self, spec: SessionSpec) -> SessionMeta:
        rec = self.client.create(spec)
        return SessionMeta.from_dict(rec)

    def write(self, session_id: str, data: bytes) -> None:
        self.client.write(session_id, data)

    def write_atomic(
        self,
        session_id: str,
        data: bytes,
        *,
        submit: bool = False,
        bracketed_paste: bool = False,
        submit_delay_ms: int | None = None,
    ) -> int:
        return self.client.write_atomic(
            session_id,
            data,
            submit=submit,
            bracketed_paste=bracketed_paste,
            submit_delay_ms=submit_delay_ms,
        )

    def resize(
        self,
        session_id: str,
        cols: int,
        rows: int,
        *,
        pixel_w: int = 0,
        pixel_h: int = 0,
        owner: str = "",
        force: bool = False,
    ) -> dict[str, Any]:
        return self.client.resize(
            session_id, cols, rows, pixel_w=pixel_w, pixel_h=pixel_h, owner=owner, force=force
        )

    def own_block(
        self,
        session_id: str,
        *,
        client_id: str,
        action: str = "take",
        cols: int = 0,
        rows: int = 0,
        pixel_w: int = 0,
        pixel_h: int = 0,
    ) -> dict[str, Any]:
        return self.client.own_block(
            session_id,
            client_id=client_id,
            action=action,
            cols=cols,
            rows=rows,
            pixel_w=pixel_w,
            pixel_h=pixel_h,
        )

    def disown_block(self, session_id: str, *, client_id: str) -> dict[str, Any]:
        return self.client.disown_block(session_id, client_id=client_id)

    def kill(self, session_id: str) -> bool:
        return self.client.kill(session_id)

    def close_session(
        self, session_id: str, *, undoable_for_secs: int = DEFAULT_UNDOABLE_SECS
    ) -> dict[str, Any]:
        return self.client.close_session(session_id, undoable_for_secs=undoable_for_secs)

    def undo_close(self, undo_id_or_name: str) -> dict[str, Any]:
        return self.client.undo_close(undo_id_or_name)

    def list_undoable(self) -> list[dict[str, Any]]:
        return self.client.list_undoable()

    def events_since(self, name: str, *, since_seq: int = 0) -> dict[str, Any]:
        return self.client.events_since(name, since_seq=since_seq)

    def snapshot(
        self,
        session_id: str,
        *,
        compress: bool = True,
        fmt: str = "wire",
        max_scrollback_bytes: int = 4 * 1024 * 1024,
        include_scrollback: bool = True,
    ) -> dict[str, Any]:
        return self.client.snapshot(
            session_id,
            compress=compress,
            fmt=fmt,
            max_scrollback_bytes=max_scrollback_bytes,
            include_scrollback=include_scrollback,
        )

    pty_snapshot = snapshot

    def recovery_snapshot(
        self,
        session_id: str,
        *,
        compress: bool = True,
        fmt: str = "wire",
    ) -> dict[str, Any]:
        return self.client.recovery_snapshot(session_id, compress=compress, fmt=fmt)

    pty_recovery_snapshot = recovery_snapshot

    def format_slice(
        self,
        session_id: str,
        *,
        mode: str = "viewport",
        lines: int = 120,
        ansi: bool = False,
        max_bytes: int = 262144,
        inline_limit: int = 524288,
    ) -> dict[str, Any]:
        return self.client.format_slice(
            session_id,
            mode=mode,
            lines=lines,
            ansi=ansi,
            max_bytes=max_bytes,
            inline_limit=inline_limit,
        )

    pty_format_slice = format_slice

    def blob_read(self, blob_id: str, *, offset: int = 0, max_bytes: int = 65536) -> dict[str, Any]:
        return self.client.blob_read(blob_id, offset=offset, max_bytes=max_bytes)

    pty_blob_read = blob_read

    def client_disconnect(
        self, client_id: str, *, grace_s: float = DEFAULT_OWNERSHIP_GRACE_S
    ) -> dict[str, Any]:
        return self.client.client_disconnect(client_id, grace_s=grace_s)

    pty_client_disconnect = client_disconnect

    def client_reconnect(self, client_id: str) -> dict[str, Any]:
        return self.client.client_reconnect(client_id)

    pty_client_reconnect = client_reconnect

    def restore_session(
        self,
        session_id: str,
        *,
        trust_rules: list[str] | None = None,
        allow_root: bool = False,
        spawn_path: str | None = None,
        require_resolved_binary: bool = True,
    ) -> dict[str, Any]:
        return self.client.restore_session(
            session_id,
            trust_rules=trust_rules,
            allow_root=allow_root,
            spawn_path=spawn_path,
            require_resolved_binary=require_resolved_binary,
        )

    pty_restore_session = restore_session

    def read_tail(
        self,
        session_id: str,
        *,
        lines: int = 120,
        ansi: bool = False,
        max_bytes: int = 262144,
        screen: bool = False,
    ) -> dict[str, Any]:
        return self.client.read_tail(
            session_id,
            lines=lines,
            ansi=ansi,
            max_bytes=max_bytes,
            screen=screen,
        )

    def promote(self, session_id: str) -> dict[str, Any]:
        return self.client.promote(session_id)

    def update_binding(self, session_id: str, **kwargs: Any) -> dict[str, Any]:
        return self.client.update_binding(session_id, **kwargs)

    pty_update_binding = update_binding

    def wake(
        self,
        session_id: str,
        *,
        command: list[str] | tuple[str, ...] | str | None = None,
        cwd: str | None = None,
        provider: str | None = None,
        resume_id: str | None = None,
        cols: int | None = None,
        rows: int | None = None,
        **kwargs: Any,
    ) -> dict[str, Any]:
        return self.client.wake(
            session_id,
            command=command,
            cwd=cwd,
            provider=provider,
            resume_id=resume_id,
            cols=cols,
            rows=rows,
            **kwargs,
        )

    pty_wake = wake

    def reload(self, *, timeout: float = 10.0) -> dict[str, Any]:
        return self.client.reload(timeout=timeout)

    pty_reload = reload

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
        on_event: Callable[[dict[str, Any]], None] | None = None,
    ) -> NativePtyTap:
        return NativePtyTap(
            session_id,
            hist_lines=hist_lines,
            max_bytes=max_bytes,
            client=self.client,
            since_seq=since_seq,
            client_id=client_id,
            on_event=on_event,
        )


# ===================================================================== NativePtyTap & in_process_tap


class NativePtyTap:
    """In-process streaming tap for Native PTY sessions (zero tap subprocesses).

    Implements the exact `start()` / `pull(max_wait)` / `close()` contract AND
    provides `iter_protocol_lines()` / `stream_to()` speaking the verbatim
    `r/o/g/h/e` protocol, plus `since_seq`, `seq_gap` detection, and optional
    `on_event` callback for zero-polling in-process server integration (REX-07).
    """

    def __init__(
        self,
        session: str,
        hist_lines: int = 400,
        max_bytes: int = DEFAULT_ATTACH_REPLAY_MAX_BYTES,
        *,
        client: NativePtyClient | None = None,
        runtime_dir: str | None = None,
        since_seq: int = 0,
        client_id: str = "",
        on_event: Callable[[dict[str, Any]], None] | None = None,
    ) -> None:
        self.session = session
        self.hist_lines = int(hist_lines)
        self.max_bytes = max(1024, int(max_bytes))
        self._client = client or NativePtyClient(runtime_dir=runtime_dir)
        self.since_seq = max(0, int(since_seq))
        self.client_id = client_id or f"tap-{secrets.token_hex(6)}"
        self._on_event = on_event

        self._stream: PtyStream | None = None
        self._thread: threading.Thread | None = None
        self._queue: deque[tuple[str, int, Any]] = deque()
        self._queued_bytes = 0
        self._min_seq = 0
        self.lock = threading.Lock()
        self.ev = threading.Event()
        self.pane = session
        self.geom = ""
        self.dead = ""
        self.dropped = 0
        self.last_seq = self.since_seq
        self.truncated = False
        self.seq_gap: dict[str, int] | None = None
        self.dormant = False
        self._closed_by_user = False

    def drain_up_to(self, min_seq: int) -> int:
        """Advance minimum output seq floor and discard queued output chunks with ``seq <= min_seq``.

        Prevents stale pre-snapshot bytes from replaying on top of an authoritative
        ``recovery_snapshot`` while preserving non-output items (``geom``), ``meta``/
        ``exit`` events, and output chunks with ``seq > min_seq``.
        Returns the number of discarded output bytes.
        """
        floor = max(0, int(min_seq))
        dropped_bytes = 0
        with self.lock:
            if floor > self._min_seq:
                self._min_seq = floor
            if floor > self.last_seq:
                self.last_seq = floor
            if self._min_seq > 0 and self._queue:
                kept: deque[tuple[str, int, Any]] = deque()
                for kind, item_seq, val in self._queue:
                    if kind == "data" and item_seq > 0 and item_seq <= self._min_seq:
                        self._queued_bytes -= len(val)
                        dropped_bytes += len(val)
                    else:
                        kept.append((kind, item_seq, val))
                self._queue = kept
                if self._queued_bytes < 0:
                    self._queued_bytes = 0
        return dropped_bytes

    def _emit_callback(self, event: dict[str, Any]) -> None:
        if self._on_event is not None:
            try:
                self._on_event(event)
            except Exception:  # noqa: BLE001
                pass

    def _reconnect_stream(self, *, old_pid: int = 0, max_wait_s: float = 10.0) -> PtyStream | None:
        """Reconnect to a reloaded/restarted PtyDaemon with since_seq=self.last_seq."""
        with self.lock:
            old = self._stream
            self._stream = None
        if old is not None:
            try:
                old.close()
            except Exception:  # noqa: BLE001
                pass
        deadline = time.monotonic() + max(0.2, float(max_wait_s))
        while time.monotonic() < deadline:
            with self.lock:
                if self._closed_by_user or self.dead:
                    return None
            if old_pid > 0:
                try:
                    p = self._client.ping(timeout=0.5)
                    if not p.get("ok") or int(p.get("pid") or 0) == old_pid:
                        time.sleep(0.08)
                        continue
                except Exception:  # noqa: BLE001
                    time.sleep(0.1)
                    continue
            try:
                with self.lock:
                    cur_seq = self.last_seq
                new_stream = self._client._open_stream_once(
                    "attach",
                    self.session,
                    since_seq=cur_seq,
                    client_id=self.client_id,
                    timeout=1.5,
                )
                with self.lock:
                    if self._closed_by_user or self.dead:
                        try:
                            new_stream.close()
                        except Exception:  # noqa: BLE001
                            pass
                        return None
                    self._stream = new_stream
                    ready = new_stream.ready
                    self.dormant = bool(ready.get("dormant") or ready.get("status") == "dormant")
                return new_stream
            except Exception as exc:  # noqa: BLE001
                msg = str(exc).lower()
                if "not found" in msg or "no such session" in msg:
                    return None
                time.sleep(0.1)
        return None

    def _pump(self) -> None:
        assert self._stream is not None
        stream = self._stream
        has_pending_exit = False
        pending_exit_code: Any = None
        try:
            while True:
                try:
                    ev = stream.read_event(timeout=0.5)
                except Exception as exc:  # noqa: BLE001
                    if self._closed_by_user:
                        return
                    if is_daemon_reloading(self._client.runtime_dir):
                        reconn = self._reconnect_stream(max_wait_s=10.0)
                        if reconn is not None:
                            stream = reconn
                            if stream.ready.get("status") == "exited":
                                has_pending_exit = True
                                pending_exit_code = stream.ready.get("exit_code")
                            else:
                                has_pending_exit = False
                                pending_exit_code = None
                            continue
                    with self.lock:
                        if not self.dead:
                            self.dead = f"pty stream error: {type(exc).__name__}: {exc}"
                    self.ev.set()
                    return
                if ev is None:
                    if self.dead or self._closed_by_user:
                        return
                    continue
                etype = ev.get("type")
                ev_seq = 0
                if "seq" in ev:
                    try:
                        ev_seq = int(ev["seq"])
                    except (TypeError, ValueError):
                        ev_seq = 0
                if ev_seq > 0:
                    with self.lock:
                        self.last_seq = max(self.last_seq, ev_seq)
                if etype == "output":
                    data_b64 = ev.get("data_b64") or ""
                    if not data_b64:
                        continue
                    chunk = base64.b64decode(data_b64.encode("ascii"))
                    if not chunk:
                        continue
                    with self.lock:
                        if self._min_seq > 0 and ev_seq > 0 and ev_seq <= self._min_seq:
                            continue
                        if self._queued_bytes + len(chunk) > self.max_bytes:
                            saved_non_data: list[tuple[str, int, Any]] = []
                            while self._queue and self._queued_bytes + len(chunk) > self.max_bytes:
                                kind, item_seq, val = self._queue.popleft()
                                if kind == "data":
                                    self._queued_bytes -= len(val)
                                    self.dropped += len(val)
                                else:
                                    # Preserve the latest non-data item (e.g. geom) while draining stale data
                                    saved_non_data = [(kind, item_seq, val)]
                            for item in reversed(saved_non_data):
                                self._queue.appendleft(item)
                            if len(chunk) > self.max_bytes:
                                trimmed = _trim_front_escape_safe(chunk, self.max_bytes)
                                self.dropped += len(chunk) - len(trimmed)
                                chunk = trimmed
                        self._queue.append(("data", ev_seq, chunk))
                        self._queued_bytes += len(chunk)
                        cb_seq = ev_seq or self.last_seq
                    self._emit_callback({"type": "output", "seq": cb_seq, "bytes": chunk})
                    self.ev.set()
                elif etype == "resize":
                    cols = int(ev.get("cols") or 0)
                    rows = int(ev.get("rows") or 0)
                    if cols > 0 and rows > 0:
                        g = f"{cols}x{rows}"
                        with self.lock:
                            self.geom = g
                            self._queue.append(("geom", ev_seq, g))
                            cb_seq = ev_seq or self.last_seq
                        self._emit_callback(
                            {"type": "resize", "seq": cb_seq, "cols": cols, "rows": rows}
                        )
                        self.ev.set()
                elif etype == "seq_gap":
                    gap = {
                        "requested_seq": int(ev.get("requested_seq") or self.since_seq),
                        "base_seq": int(ev.get("base_seq") or 0),
                    }
                    with self.lock:
                        self.truncated = True
                        self.seq_gap = gap
                    self._emit_callback({"type": "seq_gap", **gap})
                elif etype == "replay_done":
                    if has_pending_exit:
                        ec = pending_exit_code
                        with self.lock:
                            self.dead = self.dead or f"process exited (code={ec})"
                        self._emit_callback({"type": "exit", "seq": self.last_seq, "code": ec})
                        self.ev.set()
                        return
                    continue
                elif etype == "session_dormant":
                    with self.lock:
                        self.dormant = True
                    self._emit_callback(ev)
                elif etype == "session_woken":
                    with self.lock:
                        self.dormant = False
                    self._emit_callback(ev)
                elif etype == "daemon_reloading":
                    old_pid = int(ev.get("old_pid") or 0)
                    self._emit_callback(ev)
                    reconn = self._reconnect_stream(old_pid=old_pid, max_wait_s=10.0)
                    if reconn is not None:
                        stream = reconn
                        if stream.ready.get("status") == "exited":
                            has_pending_exit = True
                            pending_exit_code = stream.ready.get("exit_code")
                        else:
                            has_pending_exit = False
                            pending_exit_code = None
                        continue
                    with self.lock:
                        self.dead = self.dead or "daemon_reloading timeout"
                    self._emit_callback({"type": "eof", "seq": self.last_seq})
                    self.ev.set()
                    return
                elif etype in ("activity", "meta"):
                    self._emit_callback(ev)
                elif etype == "exit":
                    has_pending_exit = False
                    code = ev.get("code")
                    with self.lock:
                        self.dead = self.dead or f"process exited (code={code})"
                    self._emit_callback({"type": "exit", "seq": self.last_seq, "code": code})
                    self.ev.set()
                    return
                elif etype == "eof":
                    if self._closed_by_user:
                        return
                    if has_pending_exit:
                        ec = pending_exit_code
                        with self.lock:
                            self.dead = self.dead or f"process exited (code={ec})"
                        self._emit_callback({"type": "exit", "seq": self.last_seq, "code": ec})
                        self.ev.set()
                        return
                    should_retry = is_daemon_reloading(
                        self._client.runtime_dir
                    ) or _probe_existing_daemon(self._client.runtime_dir)[0]
                    if should_retry:
                        reconn = self._reconnect_stream(max_wait_s=10.0)
                        if reconn is not None:
                            stream = reconn
                            if stream.ready.get("status") == "exited":
                                has_pending_exit = True
                                pending_exit_code = stream.ready.get("exit_code")
                            else:
                                has_pending_exit = False
                                pending_exit_code = None
                            continue
                    with self.lock:
                        self.dead = self.dead or "pty stream closed"
                    self._emit_callback({"type": "eof", "seq": self.last_seq})
                    self.ev.set()
                    return
        finally:
            try:
                stream.close()
            except Exception:  # noqa: BLE001
                pass
            with self.lock:
                cur_stream = self._stream
                if cur_stream is stream:
                    self._stream = None
            if cur_stream is not None and cur_stream is not stream:
                try:
                    cur_stream.close()
                except Exception:  # noqa: BLE001
                    pass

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
        ready_seq = int(ready.get("seq") or 0)
        ready_base_seq = int(ready.get("base_seq") or 0)
        self.pane = str(ready.get("name") or self.session)
        self.geom = f"{cols}x{rows}"
        self.dormant = bool(ready.get("dormant") or ready.get("status") == "dormant")
        self.truncated = bool(ready.get("truncated", False))
        if self.truncated:
            self.last_seq = ready_seq
            self.seq_gap = {
                "requested_seq": self.since_seq,
                "base_seq": ready_base_seq,
            }

        try:
            replay = stream.read_replay(timeout=5.0)
        except Exception as exc:  # noqa: BLE001
            self.dead = f"pty stream error: {type(exc).__name__}: {exc}"
            replay = []
        paint_buf = bytearray()
        replay_max_seq = 0
        for ev in replay:
            if "seq" in ev:
                try:
                    ev_s = int(ev["seq"])
                    if ev_s > replay_max_seq:
                        replay_max_seq = ev_s
                except (TypeError, ValueError):
                    pass
            etype = ev.get("type")
            if etype == "seq_gap":
                self.truncated = True
                self.seq_gap = {
                    "requested_seq": int(ev.get("requested_seq") or self.since_seq),
                    "base_seq": int(ev.get("base_seq") or ready_base_seq),
                }
            elif etype == "output":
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
            elif etype == "eof":
                self.dead = self.dead or "pty stream closed"

        if stream.eof and not self.dead:
            self.dead = "pty stream closed"
        if not self.dead and ready.get("status") == "exited":
            self.dead = f"process exited (code={ready.get('exit_code')})"

        paint = bytes(paint_buf)
        if len(paint) > self.max_bytes:
            paint = _trim_front_escape_safe(paint, self.max_bytes)
            self.truncated = True
            if self.seq_gap is None:
                self.seq_gap = {
                    "requested_seq": self.since_seq,
                    "base_seq": ready_base_seq,
                }

        if self.truncated:
            self.last_seq = max(ready_seq, replay_max_seq)
        else:
            self.last_seq = max(self.last_seq, ready_seq, replay_max_seq)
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
            "status": str(ready.get("status") or ("dormant" if self.dormant else "running")),
            "dormant": self.dormant,
            "dead": self.dead,
            "seq": self.last_seq,
            "base_seq": int(ready.get("base_seq") or 0),
            "truncated": self.truncated,
            "seq_gap": self.seq_gap,
        }

    def pull(self, max_wait: float = 2.0) -> dict[str, Any]:
        with self.lock:
            has_items = bool(self._queue) or bool(self.dead)
        if not has_items:
            self.ev.wait(max_wait)
        self.ev.clear()

        geom = ""
        out_parts: list[bytes] = []
        batch_seq = 0
        popped_any = False
        with self.lock:
            while self._queue:
                kind, item_seq, val = self._queue[0]
                if kind == "geom":
                    if out_parts:
                        break
                    self._queue.popleft()
                    geom = val
                    popped_any = True
                    if item_seq > batch_seq:
                        batch_seq = item_seq
                else:
                    self._queue.popleft()
                    self._queued_bytes -= len(val)
                    out_parts.append(val)
                    popped_any = True
                    if item_seq > batch_seq:
                        batch_seq = item_seq
            dropped, self.dropped = self.dropped, 0
            seq_gap, self.seq_gap = self.seq_gap, None
            dead = self.dead
            if not popped_any or batch_seq == 0:
                batch_seq = self.last_seq
            elif dead and not self._queue:
                batch_seq = max(batch_seq, self.last_seq)
            if self._queue:
                self.ev.set()

        return {
            "bytes": b"".join(out_parts),
            "geom": geom,
            "dead": dead,
            "dropped": dropped,
            "at": time.time(),
            "seq": batch_seq,
            "seq_gap": seq_gap,
        }

    def close(self) -> bool:
        with self.lock:
            self._closed_by_user = True
            self.dead = self.dead or "closed"
            stream = self._stream
        self.ev.set()
        if stream is not None:
            try:
                stream.close()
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

    def iter_events(self, *, pull_wait: float = 2.0) -> Iterator[tuple[str, int, Any]]:
        """Yield structured ``(kind, seq, payload)`` tuples including ``seq_gap``."""
        try:
            res = self.start()
            if not res.get("ok"):
                yield ("error", self.last_seq, str(res.get("error") or "attach failed"))
                return
            if res.get("seq_gap"):
                yield ("seq_gap", int(res["seq_gap"].get("base_seq") or 0), res["seq_gap"])
            yield ("ready", self.last_seq, {"cols": res["cols"], "rows": res["rows"]})
            paint = res.get("paint") or b""
            if paint:
                yield ("output", self.last_seq, paint)
            if res.get("dead"):
                yield ("exit", self.last_seq, res["dead"])
                return
            while True:
                got = self.pull(pull_wait)
                if got.get("geom"):
                    yield ("geom", got["seq"], got["geom"])
                data = got.get("bytes") or b""
                if data:
                    yield ("output", got["seq"], data)
                elif not got.get("dead"):
                    yield ("heartbeat", got["seq"], time.time())
                if got.get("dead"):
                    yield ("exit", got["seq"], got["dead"])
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


_IN_PROCESS_CLIENTS_LOCK = threading.Lock()
_IN_PROCESS_CLIENTS: dict[str, NativePtyClient] = {}


def in_process_tap(
    session: str,
    *,
    since_seq: int = 0,
    runtime_dir: str | None = None,
    client: NativePtyClient | None = None,
    client_id: str = "",
    on_event: Callable[[dict[str, Any]], None] | None = None,
    hist_lines: int = 400,
    max_bytes: int = DEFAULT_ATTACH_REPLAY_MAX_BYTES,
) -> NativePtyTap:
    """Attach directly to local PtyDaemon Unix socket in-process (zero subprocess fork, REX-07)."""
    if client is None:
        rdir = pty_runtime_dir(runtime_dir)
        with _IN_PROCESS_CLIENTS_LOCK:
            client = _IN_PROCESS_CLIENTS.get(rdir)
            if client is None:
                client = NativePtyClient(runtime_dir=rdir)
                _IN_PROCESS_CLIENTS[rdir] = client
    return NativePtyTap(
        session,
        hist_lines=hist_lines,
        max_bytes=max_bytes,
        client=client,
        since_seq=since_seq,
        client_id=client_id,
        on_event=on_event,
    )


# ===================================================================== CLI entrypoint


def _main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="native_pty", description="Kore independent persistent per-node PTY daemon"
    )
    parser.add_argument("--daemon", action="store_true", help="Run the PTY daemon")
    parser.add_argument("--runtime-dir", default="", help="Override host-local PTY runtime dir")
    parser.add_argument("--state-dir", default="", help="Optional sharded persistent state dir")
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
            state_dir=args.state_dir or None,
        )
    parser.print_help()
    return 2


if __name__ == "__main__":
    sys.exit(_main())
