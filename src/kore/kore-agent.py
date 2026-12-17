#!/usr/bin/env python3
"""kore-agent — the per-node HTTP agent the server reaches a client node through.

One of these runs on every CLIENT node (a machine that joined with `kore client`). It
gives the server three things over HTTP:

  * run a tmux command on this node   -> POST /exec
  * stream a pane's bytes             -> GET  /tap   (the r/o/g/h/e protocol, verbatim)
  * let the server discover this node -> a heartbeat into the agent registry

Discovery is PUSH: the agent POSTs its own record to the server's register door
(KORE_BRIDGE_URL) every ~15s, so the server never pulls a node list. The server's OWN
node needs no agent — the engine runs those commands locally.

stdlib only — it has to run wherever `claude` and `tmux` already do, with no install.
Threaded by necessity: one /exec and several /tap can be in flight at once.

SECURITY: /exec is arbitrary RCE. KORE_AGENT_TOKEN is the whole fence (a shared secret —
a leak is RCE on this node). Empty token is refused unless bound to localhost.
"""

from __future__ import annotations

import base64
import fcntl
import hashlib
import hmac
import inspect
import json
import os
import re
import shlex
import signal
import socket
import ssl
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, unquote, urlsplit

# ------------------------------------------------------------------------- config

# The agent's listen port. The server must be able to reach it, so a FIXED default makes the
# firewall rule easy to write; if it is taken we fall back to an OS-chosen port (portfile +
# the registered agent_url always say which one). KORE_AGENT_PORT=0 asks for OS-chosen.
DEFAULT_AGENT_PORT = 8199
_port_env = os.environ.get("KORE_AGENT_PORT", "")
KORE_AGENT_PORT = int(_port_env) if _port_env.strip() else DEFAULT_AGENT_PORT
KORE_AGENT_BIND = os.environ.get("KORE_AGENT_BIND", "0.0.0.0")
KORE_AGENT_TOKEN = os.environ.get("KORE_AGENT_TOKEN", "")
# The server's web base URL (e.g. http://10.0.0.7:8198). A client agent POSTs its record
# here every heartbeat; it is REQUIRED — an agent with no server to report to has nothing
# to do, and `kore client` always sets it. There is no shared-file registry fallback.
KORE_BRIDGE_URL = os.environ.get("KORE_BRIDGE_URL", "")
KORE_NODE_IP = os.environ.get("KORE_NODE_IP", "").strip()
TMUX_PREFIX = os.environ.get("KORE_BRIDGE_PREFIX", "kore-")
HEARTBEAT_S = float(os.environ.get("KORE_AGENT_HEARTBEAT_S", "15"))
# Agent-side counterparts of the tap policy keys in koreops' DEFAULT_POLICY. The server
# passes hist/max_bytes per request; these are only the fallbacks and the pull cadence.
TAP_PULL_WAIT_S = float(os.environ.get("KORE_AGENT_TAP_WAIT_S", "2.0"))
KORE_AGENT_REVERSE = os.environ.get("KORE_AGENT_REVERSE", "").strip().lower() in ("1", "true", "yes", "on")
KORE_AGENT_TLS_CERT = os.environ.get("KORE_AGENT_TLS_CERT", "").strip()
KORE_AGENT_TLS_KEY = os.environ.get("KORE_AGENT_TLS_KEY", "").strip()
KORE_AGENT_TLS_CA = os.environ.get("KORE_AGENT_TLS_CA", "").strip()
KORE_AGENT_SCHEME = "https" if KORE_AGENT_TLS_CERT else "http"

# Everything this agent writes is hot or host-bound, so it lives in the host-LOCAL runtime
# dir, never in ~/.kore: that is often an NFS/GPFS home, where one open() can stall for
# minutes — a hook stuck there held up the user's Claude prompt until Claude's hook timeout.
# Keep the default in sync with cli.RUNTIME_DIR and kore-bridge's _HOOK_STATE_DIR.
RUNTIME_DIR = os.environ.get("KORE_RUNTIME_DIR") or os.path.join(
    tempfile.gettempdir(), f"kore-{os.getuid()}")
_HOST = (socket.gethostname() or "host").split(".")[0]
PORTFILE = os.path.join(RUNTIME_DIR, f"agent-{_HOST}.port")
LOCKFILE = os.path.join(RUNTIME_DIR, "agent.lock")
# Outcome of the latest registration attempt, read by `kore client` / `kore status`.
STATUSFILE = os.path.join(RUNTIME_DIR, f"client-{_HOST}.status")
# Per-session agent-status files, written by the Claude Code hooks (see the hook section
# below) and read by the server's session_state(). A session name is globally unique in
# kore, so a flat dir keyed by tmux session name is safe.
AGENT_STATE_DIR = os.path.join(RUNTIME_DIR, "agent-state")
# How long a hook may take before it gives up. Claude Code waits for every hook, so a hook
# that wedges (on anything) stalls the user's prompt; losing one state update is cheaper.
HOOK_DEADLINE_S = 2.0
# Claude Code user settings — where we register our lifecycle hooks (idempotently).
CLAUDE_SETTINGS = os.path.expanduser(
    os.environ.get("KORE_CLAUDE_SETTINGS") or "~/.claude/settings.json")
# Lifecycle hooks we subscribe to. We match-all (no matcher) and classify in the handler.
HOOK_EVENTS = ("Notification", "Stop", "UserPromptSubmit",
               "SessionStart", "SessionEnd", "SubagentStop")

IP_RE = re.compile(r"^\d{1,3}(\.\d{1,3}){3}\Z")
SESSION_NAME_RE = re.compile(r"^[a-zA-Z0-9_-]{1,64}\Z")
_SAFE_HOOK_SESSION_RE = re.compile(r"^[A-Za-z0-9._:-]{1,128}\Z")

STARTED_AT = time.time()


def log(msg: str) -> None:
    print(f"[kore-agent] {msg}", file=sys.stderr, flush=True)


# -------------------------------------------------------------------- node identity


def detect_node_ip() -> str:
    """This host's bridge-reachable egress IP. KORE_NODE_IP is the escape hatch.

    The UDP-connect trick sends no packet — connect() on a datagram socket only picks
    the outbound interface, whose address is the one a peer across the intranet would
    see. gethostbyname is the fallback; loopback only if everything else fails (which is
    a misconfig the registry entry will make visible)."""
    if KORE_NODE_IP and IP_RE.match(KORE_NODE_IP):
        return KORE_NODE_IP
    try:
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        try:
            s.connect(("10.255.255.255", 1))
            ip = s.getsockname()[0]
        finally:
            s.close()
        if IP_RE.match(ip):
            return ip
    except OSError:
        pass
    try:
        ip = socket.gethostbyname(socket.gethostname())
        if IP_RE.match(ip):
            return ip
    except OSError:
        pass
    return "127.0.0.1"


NODE_IP = detect_node_ip()


def _compute_server_id() -> str:
    """Stable per-host identifier used for multi-alias server_id deduplication (REX-26)."""
    for p in ("/etc/machine-id", "/var/lib/dbus/machine-id"):
        try:
            with open(p, encoding="utf-8") as fh:
                val = fh.read().strip()
            if val:
                return f"srv_{hashlib.sha256(f'{val}:{os.getuid()}'.encode()).hexdigest()[:16]}"
        except OSError:
            continue
    raw = f"{socket.gethostname()}:{NODE_IP}:{os.getuid()}"
    return f"srv_{hashlib.sha256(raw.encode('utf-8')).hexdigest()[:16]}"


SERVER_ID = _compute_server_id()


def list_kore_sessions() -> list[str]:
    """Local tmux sessions named with the kore- prefix. [] if tmux has no server yet."""
    import subprocess

    try:
        r = subprocess.run(["tmux", "list-sessions", "-F", "#{session_name}"],
                           capture_output=True, text=True, timeout=10)
    except Exception:  # noqa: BLE001 - no tmux / no server is just "no sessions"
        return []
    if r.returncode != 0:
        return []
    return [ln.strip() for ln in r.stdout.splitlines()
            if ln.strip().startswith(TMUX_PREFIX)]


# ============================================================================ PaneTap
#
# The resident half of the byte stream: it holds one read-only `tmux -C attach -r` on this
# node and turns control-mode notifications into the r/o/g/h/e protocol. Pure stdlib and
# self-contained, so the server can also import it in-process (koreops.agent_mod()) to tap
# its OWN node's panes without going over HTTP — one class, used both over the wire and in
# process, so a pane renders identically whichever node it lives on.


_TUI_REDRAW_RE = re.compile(rb"\x1b\[(?:\?2026[hl]|\d*[ABCDGHJK]|\d+;\d+[Hf])")


def _parse_probe_fields(fields: list[str]) -> dict | None:
    if len(fields) < 6:
        return None
    try:
        return {
            "pane": fields[0],
            "cols": int(fields[1]),
            "rows": int(fields[2]),
            "cx": int(fields[3]),
            "cy": int(fields[4]),
            "alt": fields[5] == "1",
            "cvis": (fields[6] != "0") if len(fields) > 6 else True,
            "mouse_any": (fields[7] == "1") if len(fields) > 7 else False,
            "mouse_sgr": (fields[8] == "1") if len(fields) > 8 else False,
            "hist_size": int(fields[9]) if len(fields) > 9 and fields[9].isdigit() else 0,
        }
    except ValueError:
        return None


class PaneTap:
    def __init__(self, session: str, hist_lines: int, max_bytes: int, window: int | None = None, pane: int | None = None):
        import re as _re
        import threading

        self.session = session
        # Optional tmux window/pane indices. The control-mode attach stays session-scoped (it
        # already delivers %output for every pane in every window); window/pane only scope the
        # probe + capture to that pane. None = the session's active window / active pane. A
        # pane index needs a window to address, so it's ignored without one.
        self.window = int(window) if window is not None else None
        # pane INDEX (addressing); distinct from self.pane below, which holds the probed
        # pane-ID ("%5") used to demux %output. A pane index needs a window.
        self.pane_idx = int(pane) if (pane is not None and self.window is not None) else None
        self.tgt = session
        if self.window is not None:
            self.tgt += f":{self.window}"
            if self.pane_idx is not None:
                self.tgt += f".{self.pane_idx}"
        self.hist_lines = int(hist_lines)
        self.max_bytes = int(max_bytes)
        # `%output` escaping: any byte tmux will not put on a line verbatim becomes a
        # backslash and three octal digits. It escapes the backslash itself as \134,
        # which is what makes one non-overlapping pass unambiguous.
        self.octal = _re.compile(rb"\\([0-7]{3})")
        self.buf = bytearray()
        self._capturing = False
        self._attach_chunks: list[tuple[float, bytes]] = []
        self.lock = threading.Lock()
        self.ev = threading.Event()
        self.proc = None
        self._pump_thread = None
        self.pane = ""
        self.geom = ""
        self.dead = ""
        self.dropped = 0
        self.recheck = False

    # -- tmux by argv, never a shell string: nothing here is quoted because nothing
    #    here is parsed.
    def _tmux(self, *args, timeout=20):
        import subprocess

        try:
            r = subprocess.run(["tmux", *args], stdout=subprocess.PIPE,
                               stderr=subprocess.PIPE, timeout=timeout)
            return r.returncode, r.stdout, r.stderr
        except Exception as exc:  # noqa: BLE001 - 包括 tmux 根本不在 PATH 上
            return 127, b"", f"{type(exc).__name__}: {exc}".encode()

    def _probe(self):
        """Which pane is on screen, how big, where the cursor is, and key terminal
        modes — in one call, so the numbers cannot disagree with each other."""
        rc, out, _ = self._tmux(
            "display-message", "-p", "-t", self.tgt,
            "#{pane_id} #{pane_width} #{pane_height} #{cursor_x} #{cursor_y} "
            "#{?alternate_on,1,0} #{?cursor_flag,1,0} "
            "#{?mouse_any_flag,1,0} #{?mouse_sgr_flag,1,0} #{history_size}")
        if rc != 0:
            return None
        return _parse_probe_fields(out.decode("utf8", "replace").split())

    def _atomic_capture_and_probe(self, pr: dict, *, hist: bool = False):
        """Run capture-pane + display-message in ONE atomic tmux server command turn.

        Returns `(pr_exact, scrollback_lines, screen_lines)` so cursor `(cx, cy)`,
        screen buffer (`alt`), and visible cells cannot drift apart under active TUI redraws.
        """
        want_hist = bool(hist and not pr["alt"] and self.hist_lines > 0)
        sentinel = f"__KORE_PROBE_{os.getpid()}_{time.monotonic_ns()}__"
        fmt = (
            f"{sentinel} #{{pane_id}} #{{pane_width}} #{{pane_height}} #{{cursor_x}} "
            f"#{{cursor_y}} #{{?alternate_on,1,0}} #{{?cursor_flag,1,0}} "
            f"#{{?mouse_any_flag,1,0}} #{{?mouse_sgr_flag,1,0}} #{{history_size}}"
        )
        start_line = f"-{self.hist_lines}" if want_hist else "0"
        rc, combined, _ = self._tmux(
            "capture-pane", "-e", "-p", "-t", self.tgt, "-S", start_line, "-E", "-",
            ";",
            "display-message", "-p", "-t", self.tgt, fmt,
        )
        marker = sentinel.encode("ascii")
        if rc == 0 and marker in combined:
            idx = combined.rfind(marker)
            cap_raw = combined[:idx]
            probe_raw = combined[idx + len(marker):].decode("utf8", "replace").strip()
            pr_exact = _parse_probe_fields(probe_raw.split()) or pr
            all_lines = cap_raw.split(b"\n")
            if all_lines and all_lines[-1] == b"":
                all_lines.pop()
            rows = max(1, pr_exact["rows"])
            if want_hist and not pr_exact["alt"]:
                # capture-pane -S -N -E - returns scrollback lines followed by `rows` viewport lines.
                if len(all_lines) > rows:
                    old_lines = all_lines[:-rows]
                    screen_lines = all_lines[-rows:]
                else:
                    old_lines = []
                    screen_lines = all_lines
            else:
                old_lines = []
                screen_lines = all_lines
            return pr_exact, old_lines, screen_lines

        # Safe fallback for older tmux or test doubles that don't support `;` chaining.
        old_lines = []
        if want_hist:
            rc_old, old, _ = self._tmux("capture-pane", "-e", "-p", "-t", self.tgt,
                                        "-S", f"-{self.hist_lines}", "-E", "-1")
            if rc_old == 0 and old.strip():
                old_lines = old.split(b"\n")
                if old_lines and old_lines[-1] == b"":
                    old_lines.pop()
        rc_scr, screen, _ = self._tmux("capture-pane", "-e", "-p", "-t", self.tgt,
                                       "-S", "0", "-E", "-")
        screen_lines = screen.split(b"\n") if rc_scr == 0 else []
        if screen_lines and screen_lines[-1] == b"":
            screen_lines.pop()
        pr_exact = self._probe() or pr
        return pr_exact, old_lines, screen_lines

    def _paint_with_probe(self, pr=None, hist=False):
        """Atomic screen capture returning `(paint_bytes, exact_probe_dict)`."""
        pr = pr or self._probe()
        if pr is None:
            return b"", None
        pr, old_lines, screen_lines = self._atomic_capture_and_probe(pr, hist=hist)
        out = bytearray()
        # Wrap initial paint in DEC Mode 2026 synchronized output for atomic rendering.
        out += b"\x1b[?2026h"
        replayed = False
        if pr["alt"]:
            # Explicitly enter alternate screen and home/clear viewport so incremental
            # fullscreen TUI updates land in the alternate buffer, not normal scrollback.
            out += b"\x1b[?1049h\x1b[H\x1b[2J"
        else:
            # Ensure we leave alternate screen if a previous paint or program used it.
            out += b"\x1b[?1049l"
            if hist and old_lines and any(ln.strip() for ln in old_lines):
                out += b"\r\n".join(old_lines) + b"\x1b[0m\r\n"
                replayed = True
            if not replayed:
                out += b"\x1b[H\x1b[2J"  # erase the viewport, keep the scrollback
        # Exactly one screenful, padded if tmux trimmed trailing blank lines: the
        # cursor address below is viewport-relative, so a short screen would put the
        # cursor on the wrong row.
        lines = (screen_lines + [b""] * pr["rows"])[:pr["rows"]]
        out += b"\r\n".join(lines) + b"\x1b[0m"
        out += b"\x1b[%d;%dH" % (pr["cy"] + 1, pr["cx"] + 1)
        out += b"\x1b[?25h" if pr.get("cvis", True) else b"\x1b[?25l"
        if pr.get("mouse_any"):
            out += b"\x1b[?1000h\x1b[?1002h"
            if pr.get("mouse_sgr"):
                out += b"\x1b[?1006h"
        out += b"\x1b[?2026l"
        return bytes(out), pr

    def _paint(self, pr=None, hist=False):
        """One screenful of bytes that makes an emulator look like the far side."""
        paint, _ = self._paint_with_probe(pr=pr, hist=hist)
        return paint

    def _line(self, line: bytes) -> None:
        """One control-mode notification. Everything we do not name here is ignored
        on purpose — control mode gains notifications between tmux versions, and an
        unknown line must never be able to stop the stream."""
        if line.startswith(b"%output "):
            pid, _, payload = line[8:].partition(b" ")
            if self.pane and pid.decode("ascii", "replace") != self.pane:
                return  # another pane in that session is churning; not what we watch
            data = self.octal.sub(lambda m: bytes([int(m.group(1), 8)]), payload)
            now_mono = time.monotonic()
            with self.lock:
                if self._capturing:
                    self._attach_chunks.append((now_mono, data))
                else:
                    self.buf += data
                    if len(self.buf) > self.max_bytes:
                        # Never truncate a byte stream in the middle: half an escape
                        # sequence corrupts the emulator for good. Drop the backlog and
                        # let pull() repaint from a capture instead.
                        self.dropped += len(self.buf)
                        self.buf = bytearray()
            self.ev.set()
        elif line.startswith((b"%layout-change", b"%window-pane-changed",
                              b"%session-window-changed", b"%window-add")):
            self.recheck = True
            self.ev.set()
        elif line == b"%exit" or line.startswith(b"%exit "):
            # The ONLY end-of-stream signal: tmux sends it when THIS control client is done
            # (its session was killed, or it was detached). `%unlinked-window-close` is NOT
            # one — tmux sends it to every control client whenever a window not linked to
            # the attached session closes ANYWHERE on the server, so treating it as death
            # made every terminal reattach each time an unrelated session closed a window.
            self.dead = self.dead or "对面的 tmux 说 %exit —— session 关了或者被 kill 了"
            self.ev.set()

    def _pump(self):
        """The reader thread: blocking read, line framing, nothing else. It must not
        raise — a dead pump with a live actor is a stream that hangs instead of
        saying why, so every exit path writes `self.dead` first."""
        import os as _os

        proc = self.proc
        stdout = proc.stdout if proc is not None else None
        if stdout is None:
            self.dead = self.dead or "tmux -C stdout 未打开"
            self.ev.set()
            return
        rest = b""
        try:
            fd = stdout.fileno()
            while True:
                try:
                    chunk = _os.read(fd, 65536)
                except Exception as exc:  # noqa: BLE001
                    self.dead = f"读 tmux -C 的管子炸了: {type(exc).__name__}: {exc}"
                    break
                if not chunk:
                    self.dead = self.dead or "tmux -C 的管子到头了（对面 detach 或 tmux 退了）"
                    break
                rest += chunk
                while b"\n" in rest:
                    line, rest = rest.split(b"\n", 1)
                    try:
                        self._line(line.rstrip(b"\r"))
                    except Exception as exc:  # noqa: BLE001
                        self.dead = f"这行控制模式没看懂: {type(exc).__name__}: {exc}"
        finally:
            try:
                stdout.close()
            except (OSError, ValueError):
                pass
            self.ev.set()

    def start(self):
        """Attach, then paint, then throw away whatever arrived in between.

        That order is the point: paint-then-attach would lose every byte the pane
        produced in the gap, and those bytes are gone for good. Attaching first can
        only produce the opposite problem — bytes that are *also* in the capture — and
        those we can simply drop, which is what the buffer clear below does.
        """
        import subprocess
        import threading

        pr = self._probe()
        if pr is None:
            return {"ok": False,
                    "error": f"问不出 {self.session} 的 pane —— session 不在那个节点上？"}
        try:
            self.proc = subprocess.Popen(
                ["tmux", "-C", "attach", "-r", "-t", self.session],
                # `-r` is the read-only flag and it is load-bearing: measured, an
                # `attach -r` does NOT resize the far window, while a plain attach
                # makes that window follow this client. stdin is a pipe we never
                # write to and never close — closing it would EOF the control client.
                stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL, bufsize=0)
        except Exception as exc:  # noqa: BLE001
            return {"ok": False, "error": f"起不来 tmux -C: {type(exc).__name__}: {exc}"}
        try:
            with self.lock:
                self._capturing = True
                self._attach_chunks = []
            pump_t = threading.Thread(target=self._pump, daemon=True)
            self._pump_thread = pump_t
            pump_t.start()
            pr = self._probe() or pr
            self.pane, self.geom = pr["pane"], f"{pr['cols']}x{pr['rows']}"
            t_before = time.monotonic()
            paint, pr_after = self._paint_with_probe(pr, hist=True)
            t_after = time.monotonic()
            if pr_after is not None:
                pr = pr_after
                self.pane, self.geom = pr["pane"], f"{pr['cols']}x{pr['rows']}"
            # Snapshot/stream sync boundary: drop only chunks guaranteed to predate the
            # capture. On alternate screen OR when an inline `alt=0` TUI (Ink/Claude/AGY)
            # emits cursor-positioning/erase/Mode-2026 redraws during the atomic capture,
            # keep chunks from t_before onward so live redraws are never dropped.
            with self.lock:
                self._capturing = False
                in_window = [chunk for ts_c, chunk in self._attach_chunks if t_before <= ts_c <= t_after]
                has_tui_redraw = any(_TUI_REDRAW_RE.search(c) for c in in_window)
                cutoff = t_before if (pr["alt"] or has_tui_redraw) else t_after
                kept = bytearray()
                for ts_c, chunk in self._attach_chunks:
                    if ts_c >= cutoff:
                        kept += chunk
                self._attach_chunks = []
                if len(kept) > self.max_bytes:
                    self.buf = bytearray()
                    self.dropped = len(kept)
                else:
                    self.buf = kept
                    self.dropped = 0
            if self.buf or self.dropped:
                self.ev.set()
            else:
                self.ev.clear()
            return {"ok": True, "pane": self.pane, "cols": pr["cols"], "rows": pr["rows"],
                    "alt": pr["alt"], "paint": paint, "pid": self.proc.pid, "dead": self.dead}
        except Exception:
            self.close()
            raise

    def pull(self, max_wait: float = 2.0):
        """Blocking read of the backlog: bytes come back the instant they exist, and
        an empty answer means `max_wait` of genuine quiet. This is the call that
        replaces the tick — there is no interval anywhere in this path."""
        import time as _t

        if not self.buf and not self.dead and not self.recheck:
            self.ev.wait(max_wait)
        self.ev.clear()
        geom, paint = "", b""
        if self.recheck:
            self.recheck = False
            pr = self._probe()
            if pr is not None:
                g = f"{pr['cols']}x{pr['rows']}"
                if pr["pane"] != self.pane or g != self.geom:
                    # A different pane, or the same pane at a different size: the
                    # bytes we are holding were computed against the old screen.
                    self.pane, self.geom, geom = pr["pane"], g, g
                    paint = self._paint(pr)
        with self.lock:
            out, self.buf = bytes(self.buf), bytearray()
            dropped, self.dropped = self.dropped, 0
        if dropped and not paint:
            paint, geom = self._paint(), self.geom
        if paint:
            out = b""  # the whole screen is in `paint`; replaying old bytes after it
                       # is how you get a garbled one
        return {"bytes": paint or out, "geom": geom, "dead": self.dead,
                "dropped": dropped, "at": _t.time()}

    def close(self):
        import subprocess
        import threading

        proc = self.proc
        self.proc = None
        pump_t = self._pump_thread
        self._pump_thread = None
        if proc is not None:
            # Close stdin first (detaches control client) and terminate/reap proc BEFORE
            # touching stdout so `_pump` hits clean EOF instead of racing a reused FD.
            if proc.stdin is not None:
                try:
                    proc.stdin.close()
                except (OSError, ValueError):
                    pass
            try:
                proc.terminate()
            except OSError:
                pass
            try:
                proc.wait(timeout=0.5)
            except (subprocess.TimeoutExpired, OSError):
                try:
                    proc.kill()
                except OSError:
                    pass
                try:
                    proc.wait(timeout=1.0)
                except (subprocess.TimeoutExpired, OSError):
                    pass
            if pump_t is not None and pump_t.is_alive() and pump_t is not threading.current_thread():
                pump_t.join(timeout=1.0)
            if proc.stdout is not None and (pump_t is None or not pump_t.is_alive()):
                try:
                    proc.stdout.close()
                except (OSError, ValueError):
                    pass
        self.dead = self.dead or "closed"
        self.ev.set()
        return True


# ===================================================================== agent registry
#
# A client has exactly one way to appear in the roster: POST its own record to the
# server's register door every heartbeat. The server keeps one key per node_ip (under its
# own file lock) and stamps its own clock on `last_seen`, so a node with a skewed clock
# cannot age itself out early. We never delete anyone's key — a reader prunes by TTL, so a
# single missed beat is survivable (flap-safe).


def _my_record(port: int) -> dict:
    return {"agent_url": f"{KORE_AGENT_SCHEME}://{NODE_IP}:{port}", "last_seen": time.time(),
            "started_at": STARTED_AT, "pid": os.getpid(), "sessions": list_kore_sessions(),
            "hostname": socket.gethostname(), "server_id": SERVER_ID}


class RegisterRejected(RuntimeError):
    """The server refused our token (HTTP 401/403): retrying cannot help."""


def _write_status(**kw) -> None:
    """Record the latest registration outcome for `kore client` / `kore status`."""
    rec = {"at": time.time(), "pid": os.getpid(), "node_ip": NODE_IP,
           "server": KORE_BRIDGE_URL, **kw}
    try:
        os.makedirs(RUNTIME_DIR, mode=0o700, exist_ok=True)
        tmp = f"{STATUSFILE}.tmp.{os.getpid()}"
        with open(tmp, "w") as f:
            json.dump(rec, f)
        os.replace(tmp, STATUSFILE)
    except OSError:
        pass


def publish(port: int) -> dict:
    """One heartbeat: POST our record to the server. Returns the server's answer (which
    includes whether the server could reach us back). Raises on failure; RegisterRejected
    when the token is refused."""
    return _register_via_bridge(_my_record(port))


def _register_via_bridge(rec: dict) -> dict:
    import urllib.error
    import urllib.request

    body = json.dumps({"node_ip": NODE_IP, **rec}).encode("utf-8")
    headers = {"Content-Type": "application/json"}
    if KORE_AGENT_TOKEN:
        headers["Authorization"] = "Bearer " + KORE_AGENT_TOKEN
    req = urllib.request.Request(KORE_BRIDGE_URL.rstrip("/") + "/api/agents/register",
                                 data=body, headers=headers, method="POST")
    handlers: list = [urllib.request.ProxyHandler({})]
    if KORE_BRIDGE_URL.strip().lower().startswith("https://"):
        mh = _load_multihost()
        ssl_ctx = mh.build_ssl_context(
            server_side=False,
            ca_file=KORE_AGENT_TLS_CA,
            cert_file=KORE_AGENT_TLS_CERT,
            key_file=KORE_AGENT_TLS_KEY,
        )
        if ssl_ctx is not None:
            handlers.append(urllib.request.HTTPSHandler(context=ssl_ctx))
    opener = urllib.request.build_opener(*handlers)
    try:
        with opener.open(req, timeout=10) as resp:
            raw = resp.read()
    except urllib.error.HTTPError as exc:
        if exc.code in (401, 403):
            raise RegisterRejected(f"server rejected the token (HTTP {exc.code})") from None
        raise
    try:
        ans = json.loads(raw.decode("utf-8") or "{}")
    except ValueError:
        ans = {}
    return ans if isinstance(ans, dict) else {}


def unpublish() -> None:
    """Nothing to do on the way out: the server TTL-prunes a client whose heartbeats stop,
    and it exposes no un-register door. Kept as the shutdown hook's no-op seam."""
    return


def beat(port: int) -> bool:
    """One heartbeat with its outcome recorded. False only when the token was rejected
    (the caller then shuts down: retrying a wrong token forever helps nobody)."""
    try:
        ans = publish(port)
    except RegisterRejected as exc:
        log(f"REGISTRATION REFUSED by {KORE_BRIDGE_URL}: {exc}. Check --token.")
        _write_status(ok=False, rejected=True, error=str(exc))
        return False
    except Exception as exc:  # noqa: BLE001 - transient: keep beating
        log(f"heartbeat to {KORE_BRIDGE_URL} failed: {exc!r}")
        _write_status(ok=False, rejected=False, error=f"{type(exc).__name__}: {exc}")
        return True
    _write_status(ok=True, agent_url=f"{KORE_AGENT_SCHEME}://{NODE_IP}:{port}",
                  reachable=ans.get("reachable"), reach_error=ans.get("reach_error", ""))
    return True


def heartbeat_loop(port: int, stop: threading.Event, on_rejected) -> None:
    while not stop.wait(HEARTBEAT_S):
        if not beat(port):
            on_rejected()
            return


# ===================================================================== status hooks
# cmux's lesson (manaflow-ai/cmux): don't screen-scrape the terminal to guess what an
# agent is doing — let Claude Code's HOOKS tell you, authoritatively. Claude Code invokes
# `kore-agent.py hook <EVENT>` on each lifecycle event with a JSON payload on stdin; we map
# it to busy/waiting/idle/ended and drop a per-session state file the server reads (with the
# old regex scraper kept as a fallback for sessions that predate the hooks). State model
# mirrors cmux's ChatAgentState (working / needsInput / idle / ended).


def _tokens(s: str) -> list[str]:
    return re.findall(r"[a-z0-9]+", s.lower())


def _completion_cue(s: str) -> bool:
    # "done", "completed", "finished successfully" -> turn finished (cmux containsCompletionCue).
    return any(t == "done" or t in ("succeed", "succeeded")
               or t.startswith(("complet", "finish", "success")) for t in _tokens(s))


def _waiting_cue(s: str) -> bool:
    # "waiting for input", "needs your input", a trailing question (cmux containsWaitingCue).
    toks = _tokens(s)
    for i, t in enumerate(toks):
        if t in ("idle", "wait", "waiting", "awaiting"):
            return True
        if t == "input":
            prev = toks[i - 1] if i > 0 else ""
            if prev in ("need", "needs", "needed", "require", "requires", "required",
                        "request", "requests", "requested", "wait", "waiting", "awaiting",
                        "user", "your"):
                return True
        if t == "question" and "?" in s:
            return True
    return False


def _classify_notification(payload: dict) -> tuple[str | None, str]:
    nt = str(payload.get("notification_type") or "").lower()
    low = " ".join(str(payload.get(k) or "") for k in ("title", "message")).lower()
    # Yellow ("需要人回复") is reserved for a genuine BLOCKING approval request. kore sessions
    # run --dangerously-skip-permissions so this is rare, but honor it when it happens.
    if nt == "permission_prompt" or "permission" in low or "approve" in low or "approval" in low:
        return "waiting", "permission"
    # Claude's idle nudge ("… is waiting for your input") and completion messages both mean the
    # agent is FINISHED and sitting idle — that is idle, NOT an urgent blink. (A real
    # AskUserQuestion choice menu is detected separately by the pane scraper on the server.)
    if nt.startswith("idle") or _waiting_cue(low) or _completion_cue(low):
        return "idle", "idle-prompt" if nt.startswith("idle") else "done"
    return None, ""   # unknown notification: make no claim, keep the current state


def classify_hook(event: str, payload: dict, prev: dict | None) -> tuple[str | None, str]:
    """Map a Claude Code hook event to a kore state, or (None, "") to leave it unchanged."""
    ev = event or str(payload.get("hook_event_name") or "")
    if ev == "UserPromptSubmit":
        return "busy", "prompt"
    if ev == "SessionStart":
        return "idle", "start"
    if ev == "SessionEnd":
        return "ended", str(payload.get("reason") or "")
    if ev == "SubagentStop":
        return "busy", "subagent"           # a subagent finished; the parent turn continues
    if ev == "Notification":
        return _classify_notification(payload)
    if ev == "Stop":
        # Preserve waiting across a same-turn Stop ONLY for a pending approval (cmux
        # stopPreservesNeedsInput). Anything else resolves to idle, so a finished agent
        # never stays yellow.
        if prev and prev.get("state") == "waiting" and prev.get("detail") == "permission":
            return "waiting", "permission"
        return "idle", "stop"
    return None, ""


def _resolve_tmux_context() -> tuple[str, str, int | None, int | None]:
    """Return (session_name, pane_id, window_index, pane_index) for this hook's pane."""
    pane = os.environ.get("TMUX_PANE", "")
    if not pane or not os.environ.get("TMUX"):
        return "", "", None, None
    import subprocess
    try:
        r = subprocess.run(
            ["tmux", "display-message", "-p", "-t", pane,
             "#{session_name}\t#{pane_id}\t#{window_index}\t#{pane_index}"],
            capture_output=True, text=True, timeout=5)
        if r.returncode == 0:
            parts = r.stdout.rstrip("\r\n").split("\t")
            sess = parts[0].strip() if len(parts) > 0 else ""
            pid = parts[1].strip() if len(parts) > 1 else pane
            widx = int(parts[2]) if len(parts) > 2 and parts[2].strip().isdigit() else None
            pidx = int(parts[3]) if len(parts) > 3 and parts[3].strip().isdigit() else None
            return sess, pid, widx, pidx
    except Exception:  # noqa: BLE001
        pass
    return "", pane, None, None


_HOOK_SHELL_WRAPPERS = frozenset({"sh", "bash", "dash", "zsh"})


def _read_proc_stat_info(pid: int, proc_root: str = "/proc") -> tuple[str, int, int]:
    """Read `(comm, ppid, start_ticks)` from Linux `/proc/<pid>/stat`, or `("", 0, 0)`."""
    if not isinstance(pid, int) or pid <= 0 or not proc_root:
        return "", 0, 0
    try:
        with open(os.path.join(proc_root, str(pid), "stat"), "r", encoding="utf-8", errors="replace") as fh:
            raw = fh.read(1024)
        lparen = raw.find("(")
        rparen = raw.rfind(")")
        if lparen == -1 or rparen == -1 or rparen <= lparen:
            return "", 0, 0
        comm = raw[lparen + 1:rparen]
        fields = raw[rparen + 1:].split()
        ppid = int(fields[1]) if len(fields) >= 2 and fields[1].isdigit() else 0
        start_ticks = int(fields[19]) if len(fields) >= 20 and fields[19].isdigit() else 0
        return comm, ppid, start_ticks
    except OSError:
        return "", 0, 0


def _read_pid_start_ticks(pid: int, proc_root: str = "/proc") -> int:
    """Read Linux process starttime ticks (field 22 of /proc/<pid>/stat), or 0."""
    _, _, ticks = _read_proc_stat_info(pid, proc_root=proc_root)
    return ticks


def _resolve_hook_ancestor_pid(
    start_pid: int | None = None,
    *,
    proc_root: str = "/proc",
    max_hops: int = 8,
) -> tuple[int, int]:
    """Walk `/proc/<pid>/stat` PPID upward skipping transient shell wrappers (`sh`/`bash`/`dash`/`zsh`).

    Returns `(ancestor_pid, start_ticks)` for the live ancestor agent process so hook PID
    verification never pins on the transient `/bin/sh -c` wrapper that exits right after the hook.
    """
    cur = os.getppid() if start_pid is None else int(start_pid)
    if cur <= 0:
        return 0, 0
    last_pid = cur
    last_ticks = 0
    seen: set[int] = set()
    for _ in range(max(1, int(max_hops))):
        if cur <= 1 or cur in seen:
            break
        seen.add(cur)
        comm, ppid, ticks = _read_proc_stat_info(cur, proc_root=proc_root)
        if not comm:
            break
        last_pid = cur
        last_ticks = ticks
        base_comm = comm.lstrip("-").strip().lower()
        if base_comm not in _HOOK_SHELL_WRAPPERS:
            return cur, ticks
        if ppid <= 1 or ppid in seen:
            break
        cur = ppid
    return last_pid, last_ticks


def _resolve_hook_context() -> tuple[str, str, int | None, int | None, str, str]:
    """Resolve hook terminal context across BOTH `native-pty` and `tmux`.

    Returns `(session_name, pane_id, window_index, pane_index, entity_id, backend)`.
    """
    entity_id = (os.environ.get("KORE_ENTITY_ID") or os.environ.get("KORE_SESSION_ID") or "").strip()
    backend_env = (os.environ.get("KORE_BACKEND") or "").strip().lower()
    pty_sess = (os.environ.get("KORE_PTY_NAME") or os.environ.get("KORE_SESSION") or "").strip()

    # Native PTY hooks do not have TMUX / TMUX_PANE: bind via KORE_PTY_NAME / KORE_SESSION.
    if pty_sess and (backend_env == "native-pty" or not os.environ.get("TMUX_PANE")):
        return pty_sess, "", None, None, entity_id, "native-pty"

    sess, pane_id, widx, pidx = _resolve_tmux_context()
    if sess:
        return sess, pane_id, widx, pidx, entity_id, "tmux"
    return "", pane_id, widx, pidx, entity_id, ""


def _resolve_tmux_session() -> str:
    """The tmux session name of the pane this hook fired in, or "" if not in tmux."""
    sess, _, _, _ = _resolve_tmux_context()
    return sess


def _pane_state_filename(session: str, pane_id: str) -> str:
    clean = re.sub(r"[^A-Za-z0-9_-]", "", pane_id.lstrip("%"))
    return f"{session}__p{clean}.json" if clean else f"{session}.json"


def _safe_hook_state_path(session: str, pane_id: str = "") -> str | None:
    """Resolve an agent-state JSON path safely inside ``AGENT_STATE_DIR`` (no traversal)."""
    if not isinstance(session, str) or not session or "/" in session or "\\" in session or ".." in session:
        return None
    if not _SAFE_HOOK_SESSION_RE.match(session):
        return None
    fname = _pane_state_filename(session, pane_id) if pane_id else f"{session}.json"
    base_real = os.path.realpath(AGENT_STATE_DIR)
    cand = os.path.join(AGENT_STATE_DIR, fname)
    cand_real = os.path.realpath(cand)
    if cand_real != base_real and not cand_real.startswith(base_real + os.sep):
        return None
    return cand


def _read_state(session: str, pane_id: str = "") -> dict | None:
    candidates: list[str] = []
    if pane_id:
        p = _safe_hook_state_path(session, pane_id)
        if p:
            candidates.append(p)
    p_base = _safe_hook_state_path(session)
    if p_base:
        candidates.append(p_base)
    for p in candidates:
        try:
            with open(p) as f:
                rec = json.load(f)
            if isinstance(rec, dict):
                return rec
        except Exception:  # noqa: BLE001
            continue
    return None


def _infer_hook_agent(payload: dict, transcript_path: str) -> str:
    """Infer canonical agent provider from hook payload or transcript path."""
    explicit = str(payload.get("agent") or payload.get("provider") or "").strip().lower()
    if explicit:
        try:
            from kore.providers.drivers import get_default_registry  # noqa: PLC0415
            resolved = get_default_registry().resolve_id(explicit)
            if resolved in ("claude", "agy", "codex", "acp"):
                return resolved
        except Exception:  # noqa: BLE001 - hook runs under `python3 -I` isolated mode
            pass
        if explicit in ("agy", "antigravity", "antigravity-cli"):
            return "agy"
        if explicit in ("codex", "openai-codex", "@openai/codex", "ducx", "ducxmax", "ducx-max") or explicit.startswith("ducxmax"):
            return "codex"
        if explicit in ("claude", "claude-code", "claude_code", "@anthropic-ai/claude-code"):
            return "claude"
        if explicit in ("acp", "opencode", "kiro", "kiro-cli", "pi", "muse", "aider"):
            return "acp"
        return explicit
    tp = (transcript_path or "").replace("\\", "/").lower()
    if "antigravity-cli/brain/" in tp or "/.system_generated/logs/transcript" in tp:
        return "agy"
    if "/.codex/sessions/" in tp or "/.ducx/sessions/" in tp:
        return "codex"
    if any(m in tp for m in ("/.local/share/opencode/", "/.opencode/", "/.kiro/", "/.pi/", "/.muse/")):
        return "acp"
    return "claude"


def write_state(
    session: str,
    state: str,
    event: str,
    detail: str,
    *,
    pane_id: str = "",
    window_index: int | None = None,
    pane_index: int | None = None,
    provider_session_id: str = "",
    transcript_path: str = "",
    cwd: str = "",
    agent: str = "claude",
    entity_id: str = "",
    backend: str = "",
    hook_pid: int = 0,
    hook_pid_start_ticks: int = 0,
) -> None:
    os.makedirs(AGENT_STATE_DIR, mode=0o700, exist_ok=True)
    path = _safe_hook_state_path(session)
    if path is None:
        return
    now = time.time()
    prev_session = _read_state(session)
    prev_pane = _read_state(session, pane_id) if pane_id else prev_session
    prev = prev_pane or prev_session

    prev_ended = bool(prev and str(prev.get("state") or "").strip().lower() == "ended")
    eff_agent = agent or (str(prev.get("agent") or "claude") if (prev and not prev_ended) else "claude")
    prev_agent = str(prev.get("agent") or "").strip().lower() if prev else ""
    prev_tp = str(prev.get("transcript_path") or "").strip() if prev else ""
    prev_sid = str(prev.get("provider_session_id") or "").strip() if prev else ""

    # Never carry forward transcript/session identity across SessionStart, after a SessionEnd,
    # across an agent switch (e.g. claude -> agy), or when a new transcript/session id arrives.
    is_fresh_session = event == "SessionStart" or prev_ended
    agent_changed = bool(prev_agent and eff_agent and prev_agent != eff_agent.lower())
    tp_changed = bool(transcript_path and prev_tp and transcript_path != prev_tp)
    sid_changed = bool(provider_session_id and prev_sid and provider_session_id != prev_sid)

    since = now
    if (
        prev
        and not is_fresh_session
        and not agent_changed
        and not tp_changed
        and not sid_changed
        and prev.get("state") == state
        and prev.get("since")
    ):
        since = prev["since"]   # keep the start time while the state holds

    # Carry forward transcript binding ONLY within the same active session & agent across
    # hooks that omit it (e.g., Stop / Notification).
    can_carry_sid = bool(prev) and not (is_fresh_session or agent_changed or tp_changed)
    can_carry_tp = bool(prev) and not (is_fresh_session or agent_changed or sid_changed)
    can_carry_cwd = bool(prev) and not (is_fresh_session or agent_changed)

    eff_sid = provider_session_id or (prev_sid if can_carry_sid else "")
    eff_tp = transcript_path or (prev_tp if can_carry_tp else "")
    eff_cwd = cwd or (str(prev.get("cwd") or "") if can_carry_cwd else "")

    pane_entry: dict = {
        "state": state,
        "since": round(since, 3),
        "event": event,
        "detail": detail,
        "ts": round(now, 3),
        "agent": eff_agent,
    }
    if pane_id:
        pane_entry["pane_id"] = pane_id
    if entity_id:
        pane_entry["entity_id"] = entity_id
    if backend:
        pane_entry["backend"] = backend
    if hook_pid > 0:
        pane_entry["hook_pid"] = int(hook_pid)
    if hook_pid_start_ticks > 0:
        pane_entry["hook_pid_start_ticks"] = int(hook_pid_start_ticks)
    if window_index is not None:
        pane_entry["window_index"] = window_index
    if pane_index is not None:
        pane_entry["pane_index"] = pane_index
    if eff_sid:
        pane_entry["provider_session_id"] = eff_sid
    if eff_tp:
        pane_entry["transcript_path"] = eff_tp
    if eff_cwd:
        pane_entry["cwd"] = eff_cwd

    # Maintain multi-pane map inside the session file so a single tmux session running
    # multiple agents in split panes never cross-binds transcripts.
    panes_map: dict = {}
    if isinstance(prev_session, dict) and isinstance(prev_session.get("panes"), dict):
        panes_map = dict(prev_session["panes"])
    if pane_id:
        panes_map[pane_id] = dict(pane_entry)

    rec = dict(pane_entry)
    if panes_map:
        rec["panes"] = panes_map

    tmp = f"{path}.tmp.{os.getpid()}"
    with open(tmp, "w") as f:
        json.dump(rec, f)
    os.replace(tmp, path)

    if pane_id:
        ppath = _safe_hook_state_path(session, pane_id)
        if ppath is not None:
            ptmp = f"{ppath}.tmp.{os.getpid()}"
            with open(ptmp, "w") as f:
                json.dump(pane_entry, f)
            os.replace(ptmp, ppath)


def hook_main(event: str) -> int:
    """`kore-agent.py hook <EVENT>`: the Claude Code hook entry point. Never errors out and
    never takes longer than HOOK_DEADLINE_S — it always exits 0 with empty stdout so it
    cannot disturb Claude's flow. The work runs on a thread; past the deadline we leave
    without it (os._exit: a thread stuck in I/O must not hold the process open)."""
    t = threading.Thread(target=_hook_work, args=(event,), daemon=True)
    t.start()
    t.join(HOOK_DEADLINE_S)
    if t.is_alive():
        sys.stdout.flush()
        os._exit(0)
    return 0


def _load_agent_integration():
    """Lazy loader for kore.agent_integration (works under `python3 -I` and run-by-path)."""
    pkg_parent = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    if pkg_parent not in sys.path:
        sys.path.insert(0, pkg_parent)
    from kore import agent_integration as _ai  # noqa: PLC0415
    return _ai


def _hook_work(event: str) -> None:
    try:
        raw = sys.stdin.read()
    except Exception:  # noqa: BLE001
        raw = ""
    try:
        payload = json.loads(raw) if raw.strip() else {}
        if not isinstance(payload, dict):
            payload = {}
    except Exception:  # noqa: BLE001
        payload = {}
    norm_event = event or str(payload.get("hook_event_name") or "")
    try:
        session, pane_id, window_index, pane_index, entity_id, backend = _resolve_hook_context()
        if session:
            if backend == "native-pty":
                if TMUX_PREFIX and not session.startswith(TMUX_PREFIX):
                    session = TMUX_PREFIX + session
                valid_session = True
            else:
                # Only record kore-managed tmux sessions; a plain external tmux session stays untouched.
                valid_session = session.startswith(TMUX_PREFIX)
            if valid_session:
                state, detail = classify_hook(event, payload, _read_state(session, pane_id))
                if state is not None:
                    provider_session_id = str(payload.get("session_id") or payload.get("sessionId") or "").strip()
                    transcript_path = str(payload.get("transcript_path") or payload.get("transcriptPath") or "").strip()
                    cwd = str(payload.get("cwd") or "").strip()
                    agent = _infer_hook_agent(payload, transcript_path)
                    hook_pid, hook_pid_start_ticks = _resolve_hook_ancestor_pid()
                    write_state(
                        session,
                        state,
                        norm_event,
                        detail,
                        pane_id=pane_id,
                        window_index=window_index,
                        pane_index=pane_index,
                        provider_session_id=provider_session_id,
                        transcript_path=transcript_path,
                        cwd=cwd,
                        agent=agent,
                        entity_id=entity_id,
                        backend=backend,
                        hook_pid=hook_pid,
                        hook_pid_start_ticks=hook_pid_start_ticks,
                    )
        if norm_event == "SessionStart":
            # Delegate context injection + signed OSC 7577 relay to unified agent_integration.
            ai = _load_agent_integration()
            inferred_agent = _infer_hook_agent(
                payload, str(payload.get("transcript_path") or payload.get("transcriptPath") or "")
            )
            _rc, ctx_out = ai.run_session_start(
                agent=inferred_agent,
                session_naming=False,
                stdin_data=raw,
            )
            if ctx_out:
                sys.stdout.write(ctx_out)
                sys.stdout.flush()
    except Exception:  # noqa: BLE001 - a hook must never surface an error to Claude
        pass


_HOOK_SIG = "kore-agent.py hook "   # how we recognize (and replace) our own hook entries


def install_hooks() -> bool:
    """Idempotently register Kore lifecycle hooks across detected harnesses via agent_integration.

    Preserves user settings & unrelated hooks, cleans legacy `kore-agent.py hook` entries,
    and refuses to touch unreadable JSON. Opt out with KORE_NO_HOOKS=1.
    """
    if os.environ.get("KORE_NO_HOOKS"):
        return False
    prev_override = os.environ.get("KORE_CLAUDE_SETTINGS")
    default_claude = os.path.expanduser("~/.claude/settings.json")
    custom_claude = bool(CLAUDE_SETTINGS and os.path.abspath(CLAUDE_SETTINGS) != os.path.abspath(default_claude))
    try:
        if custom_claude:
            os.environ["KORE_CLAUDE_SETTINGS"] = CLAUDE_SETTINGS
        ai = _load_agent_integration()
        res = ai.skill_setup(agents=["claude"] if custom_claude else None)
        ok = bool(res.get("ok"))
        if ok:
            log(f"installed kore status hooks via agent_integration (agents={list(res.get('agents', {}).keys())})")
        else:
            log(f"NOT installing hooks cleanly: {res.get('conflicts')}")
        return ok
    except Exception as exc:  # noqa: BLE001
        log(f"hook install failed (non-fatal): {exc!r}")
        return False
    finally:
        if custom_claude:
            if prev_override is None:
                os.environ.pop("KORE_CLAUDE_SETTINGS", None)
            else:
                os.environ["KORE_CLAUDE_SETTINGS"] = prev_override


def _is_our_group(group: object) -> bool:
    if not isinstance(group, dict) or not isinstance(group.get("hooks"), list):
        return False
    return any(isinstance(h, dict) and _HOOK_SIG in str(h.get("command", ""))
               for h in group["hooks"])


# ============================================================================= HTTP


def _exec(cmd: str, timeout: int) -> dict:
    import subprocess

    proc = subprocess.Popen(
        cmd,
        shell=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        start_new_session=True,
    )
    try:
        stdout, stderr = proc.communicate(timeout=timeout)
        return {"stdout": stdout, "stderr": stderr, "rc": proc.returncode}
    except subprocess.TimeoutExpired:
        try:
            os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
        except OSError:
            try:
                proc.kill()
            except OSError:
                pass
        try:
            proc.communicate(timeout=2.0)
        except Exception:  # noqa: BLE001
            try:
                proc.wait(timeout=1.0)
            except Exception:  # noqa: BLE001
                pass
        return {"stdout": "", "stderr": f"command timed out after {timeout}s", "rc": 124}


def _load_node_runtime():
    """Lazy loader for kore.node_runtime (works under `python3 -I` and run-by-path)."""
    pkg_parent = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    if pkg_parent not in sys.path:
        sys.path.insert(0, pkg_parent)
    from kore import node_runtime as _nr  # noqa: PLC0415
    return _nr


def _load_multihost():
    """Lazy loader for kore.multihost helpers (works under `python3 -I` and run-by-path)."""
    pkg_parent = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    if pkg_parent not in sys.path:
        sys.path.insert(0, pkg_parent)
    from kore import multihost as _mh  # noqa: PLC0415
    return _mh


def _make_native_pty_tap(
    session: str,
    *,
    since_seq: int = 0,
    hist_lines: int = 400,
    max_bytes: int = 262144,
    on_event=None,
):
    pkg_parent = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    if pkg_parent not in sys.path:
        sys.path.insert(0, pkg_parent)
    from kore.backends.native_pty import NativePtyTap  # noqa: PLC0415
    tap_kw: dict = {"runtime_dir": RUNTIME_DIR}
    try:
        sig_params = inspect.signature(NativePtyTap.__init__).parameters
        if "since_seq" in sig_params:
            tap_kw["since_seq"] = since_seq
        if "hist_lines" in sig_params:
            tap_kw["hist_lines"] = int(hist_lines)
        if "max_bytes" in sig_params:
            tap_kw["max_bytes"] = int(max_bytes)
        if "on_event" in sig_params and on_event is not None:
            tap_kw["on_event"] = on_event
    except (TypeError, ValueError):
        tap_kw["since_seq"] = since_seq
    try:
        return NativePtyTap(session, **tap_kw)
    except TypeError:
        return NativePtyTap(session, runtime_dir=RUNTIME_DIR)


_TAP_FORWARDED_EVENT_TYPES = ("session_dormant", "session_woken", "daemon_reloading")


def _make_tap_event_sink():
    """Return `(events_list, lock, on_event_callback)` for NativePtyTap lifecycle events."""
    events: list[dict] = []
    lock = threading.Lock()

    def _on_event(ev: dict) -> None:
        if not isinstance(ev, dict):
            return
        if ev.get("type") in _TAP_FORWARDED_EVENT_TYPES:
            with lock:
                events.append(dict(ev))

    return events, lock, _on_event


def _drain_tap_events(events: list[dict], lock: threading.Lock) -> list[str]:
    with lock:
        evs = list(events)
        events.clear()
    out: list[str] = []
    for ev in evs:
        try:
            out.append(json.dumps(ev, separators=(",", ":")))
        except (TypeError, ValueError):
            continue
    return out


_MAX_JSON_BODY = 16 * 1024 * 1024        # 16 MiB cap on /exec & /runtime JSON bodies
_MAX_JSON_UPLOAD_BODY = 64 * 1024 * 1024  # 64 MiB cap on base64 JSON /upload (use binary stream for larger)


def _agent_version() -> str:
    try:
        pkg_parent = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        if pkg_parent not in sys.path:
            sys.path.insert(0, pkg_parent)
        import kore  # noqa: PLC0415
        return str(getattr(kore, "__version__", "0.9.0") or "0.9.0")
    except Exception:  # noqa: BLE001
        return "0.9.0"


def _const_eq(a: str, b: str) -> bool:
    return hmac.compare_digest(str(a).encode("utf-8"), str(b).encode("utf-8"))


def _check_agent_device_policy(*, reverse: bool = False, local_only: bool = False) -> str:
    """Enforce enterprise DevicePolicy on kore-agent; returns empty string when allowed, else refusal reason."""
    try:
        mh = _load_multihost()
        pol = mh.load_device_policy()
    except Exception as exc:  # noqa: BLE001
        if os.path.exists("/etc/kore/device-policy.json") or os.path.exists("/etc/kore/device-policy.d"):
            return f"device policy fail-closed: loader error ({type(exc).__name__})"
        return ""
    if pol.is_fail_closed:
        return f"device policy fail-closed: {pol.error}"
    if pol.enforced:
        if not pol.allow_remote_access and (reverse or not local_only):
            return "device policy forbids remote agent access"
        if pol.allowed_nodes and NODE_IP not in pol.allowed_nodes:
            return f"device policy forbids node {NODE_IP}"
        if pol.min_version and not mh.version_meets_minimum(_agent_version(), pol.min_version):
            return f"device policy requires kore >= {pol.min_version}"
    return ""


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    timeout = 75.0

    def log_message(self, fmt, *args):  # noqa: A003 - quiet; our own log() is enough
        return

    # -- DNS-rebinding Host guard (REX-24) ----------------------------------------
    def _check_host(self) -> bool:
        host_hdr = (self.headers.get("Host") or "").strip()
        if not host_hdr:
            if getattr(self, "request_version", "HTTP/1.1") != "HTTP/1.0":
                self._json(403, {"ok": False, "error": "forbidden: missing Host header on HTTP/1.1"})
                return False
            return True
        mh = _load_multihost()
        if mh.is_valid_host_header(host_hdr):
            return True
        self._json(403, {"ok": False, "error": f"forbidden: untrusted Host header {host_hdr!r}"})
        return False

    def _check_policy(self) -> bool:
        reason = _check_agent_device_policy(
            reverse=False,
            local_only=KORE_AGENT_BIND in ("127.0.0.1", "localhost", "::1"),
        )
        if reason:
            self._json(403, {"ok": False, "error": reason})
            return False
        return True

    # -- auth ---------------------------------------------------------------------
    def _bearer(self) -> bool:
        h = self.headers.get("Authorization", "")
        if not h.startswith("Bearer "):
            return False
        return _const_eq(h[7:].strip(), KORE_AGENT_TOKEN)

    def _authed(self, query: dict, *, allow_query: bool) -> bool:
        """Empty token => auth off (startup already refused that off localhost). /exec
        passes allow_query=False (Bearer only); /tap and the GETs accept ?token= too,
        because a stream client (EventSource-style) cannot always set a header."""
        if not KORE_AGENT_TOKEN:
            return True
        if self._bearer():
            return True
        if allow_query:
            return any(_const_eq(t, KORE_AGENT_TOKEN) for t in query.get("token", []))
        return False

    def _json(self, code: int, obj) -> None:
        body = json.dumps(obj, ensure_ascii=False).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def _deny(self) -> None:
        self._json(401, {"ok": False, "error": "unauthorized: kore-agent token required"})

    # -- GET: /ping /sessions /ports /tap -----------------------------------------
    def do_GET(self):  # noqa: N802
        if not self._check_host() or not self._check_policy():
            return
        parts = urlsplit(self.path)
        q = parse_qs(parts.query)
        if parts.path in ("/ping", "/sessions"):
            if not self._authed(q, allow_query=True):
                return self._deny()
            self._json(200, {"ok": True, "node_ip": NODE_IP, "pid": os.getpid(),
                             "started_at": STARTED_AT, "server_id": SERVER_ID,
                             "sessions": list_kore_sessions()})
            return
        if parts.path == "/ports":
            if not self._authed(q, allow_query=True):
                return self._deny()
            mh = _load_multihost()
            self._json(200, {"ok": True, "node_ip": NODE_IP,
                             "ports": mh.list_listening_ports_linux()})
            return
        if parts.path == "/tap":
            if not self._authed(q, allow_query=True):
                return self._deny()
            self._tap(q)
            return
        self._json(404, {"ok": False, "error": f"no endpoint {parts.path!r}"})

    # -- POST: /exec /runtime /upload ---------------------------------------------
    def do_POST(self):  # noqa: N802
        if not self._check_host() or not self._check_policy():
            return
        parts = urlsplit(self.path)
        if parts.path not in ("/exec", "/runtime", "/upload"):
            return self._json(404, {"ok": False, "error": f"no endpoint {parts.path!r}"})
        if not self._authed({}, allow_query=False):
            return self._deny()
        if parts.path == "/upload":
            return self._handle_upload(parts)
        try:
            n = int(self.headers.get("Content-Length") or 0)
        except ValueError:
            return self._json(400, {"ok": False, "error": "invalid Content-Length"})
        if n < 0:
            return self._json(400, {"ok": False, "error": "negative Content-Length"})
        if n > _MAX_JSON_BODY:
            return self._json(413, {"ok": False, "error": f"payload exceeds {_MAX_JSON_BODY} bytes"})
        raw = self.rfile.read(n) if n > 0 else b""
        try:
            body = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            return self._json(400, {"ok": False, "error": f"bad JSON: {exc}"})
        if parts.path == "/runtime":
            if not isinstance(body, dict) or not isinstance(body.get("op"), str):
                return self._json(400, {"ok": False, "error": "body needs a string 'op'"})
            params = body.get("params") if isinstance(body.get("params"), dict) else {}
            try:
                nr = _load_node_runtime()
                self._json(200, nr.dispatch(body["op"], params))
            except Exception as exc:  # noqa: BLE001
                self._json(500, {"ok": False, "error": f"{type(exc).__name__}: {exc}"})
            return
        if not isinstance(body, dict) or not isinstance(body.get("cmd"), str):
            return self._json(400, {"ok": False, "error": "body needs a string 'cmd'"})
        try:
            timeout = max(1, min(3600, int(body.get("timeout") or 30)))
        except (TypeError, ValueError):
            return self._json(400, {"ok": False, "error": "invalid 'timeout'"})
        self._json(200, _exec(body["cmd"], timeout))

    def _handle_upload(self, parts) -> None:
        """REX-31: Streaming atomic file upload (binary stream or JSON base64)."""
        mh = _load_multihost()
        mgr = mh.get_upload_manager()
        ctype = (self.headers.get("Content-Type") or "").split(";", 1)[0].strip().lower()
        try:
            n = int(self.headers.get("Content-Length") or 0)
        except ValueError:
            return self._json(400, {"ok": False, "error": "invalid Content-Length"})
        if n < 0:
            return self._json(400, {"ok": False, "error": "negative Content-Length"})
        try:
            if ctype == "application/json":
                if n > _MAX_JSON_UPLOAD_BODY:
                    return self._json(413, {"ok": False, "error": f"JSON upload exceeds {_MAX_JSON_UPLOAD_BODY} bytes; use binary stream"})
                raw = self.rfile.read(n) if n > 0 else b""
                body = json.loads(raw.decode("utf-8") or "{}")
                if not isinstance(body, dict):
                    return self._json(400, {"ok": False, "error": "JSON object required"})
                filename = str(body.get("filename") or "")
                cwd = str(body.get("cwd") or ".")
                sess = str(body.get("session_key") or body.get("session") or body.get("name") or "default")
                mode = int(body["mode"]) if body.get("mode") is not None else None
                mtime = float(body["mtime"]) if body.get("mtime") is not None else None
                data = base64.b64decode(str(body.get("data_b64") or "").encode("ascii"))
                res = mgr.save_stream(cwd, filename, data, session_key=sess, mode=mode, mtime=mtime)
                return self._json(200, res)

            if n > mgr.terminal_quota_bytes:
                return self._json(413, {"ok": False, "error": f"upload exceeds quota ({n} > {mgr.terminal_quota_bytes} bytes)"})
            q = parse_qs(parts.query)
            filename = unquote(self.headers.get("X-Kore-Filename") or "") or (q.get("filename") or [""])[0]
            cwd = unquote(self.headers.get("X-Kore-Cwd") or "") or (q.get("cwd") or ["."])[0]
            sess = unquote(self.headers.get("X-Kore-Session") or "") or (q.get("session") or ["default"])[0]
            mode_hdr = self.headers.get("X-Kore-Mode", "").strip()
            mtime_hdr = self.headers.get("X-Kore-Mtime", "").strip()
            mode = int(mode_hdr, 0) if mode_hdr else None
            mtime = float(mtime_hdr) if mtime_hdr else None
            res = mgr.save_stream(
                cwd,
                filename,
                self.rfile,
                session_key=sess,
                expected_size=n,
                mode=mode,
                mtime=mtime,
            )
            return self._json(200, res)
        except PermissionError as exc:
            return self._json(403, {"ok": False, "error": str(exc)})
        except ValueError as exc:
            return self._json(400, {"ok": False, "error": str(exc)})
        except OSError as exc:
            return self._json(507 if "disk" in str(exc).lower() else 500, {"ok": False, "error": str(exc)})
        except Exception as exc:  # noqa: BLE001
            return self._json(500, {"ok": False, "error": f"{type(exc).__name__}: {exc}"})

    # -- the tap: r/o/g/h/e over HTTP/1.1 chunked text/plain ----------------------
    def _tap(self, q: dict) -> None:
        session = (q.get("session") or [""])[0]
        if not SESSION_NAME_RE.match(session):
            return self._json(400, {"ok": False,
                                    "error": f"bad session name {session!r}"})
        try:
            hist = max(0, min(50000, int((q.get("hist") or ["400"])[0] or "400")))
            max_bytes = max(4096, min(8 * 1024 * 1024, int((q.get("max_bytes") or ["262144"])[0] or "262144")))
        except ValueError:
            return self._json(400, {"ok": False, "error": "invalid numeric tap parameter"})
        win_raw = (q.get("window") or [""])[0]
        window = int(win_raw) if win_raw.isdigit() else None
        pane_raw = (q.get("pane") or [""])[0]
        pane = int(pane_raw) if pane_raw.isdigit() else None
        since_raw = (q.get("since_seq") or ["0"])[0]
        since_seq = int(since_raw) if since_raw.isdigit() else 0

        self.close_connection = True
        self.send_response(200)
        self.send_header("Content-Type", "text/plain; charset=utf-8")
        self.send_header("Transfer-Encoding", "chunked")
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Accel-Buffering", "no")  # no proxy may batch the frames
        self.send_header("Connection", "close")
        self.end_headers()

        backend = (q.get("backend") or [""])[0].strip()
        use_pty = backend == "native-pty"
        if not use_pty and window is None and pane is None:
            try:
                nr = _load_node_runtime()
                if nr.pty_has(session):
                    use_pty = True
            except Exception:  # noqa: BLE001
                pass
        tap_events, tap_ev_lock, tap_on_event = _make_tap_event_sink()
        if use_pty:
            tap = _make_native_pty_tap(
                session, since_seq=since_seq, hist_lines=hist, max_bytes=max_bytes,
                on_event=tap_on_event,
            )
        else:
            tap = PaneTap(session, hist, max_bytes, window=window, pane=pane)
        last_beat = time.time()

        def emit(kind: str, payload: str = "") -> bool:
            """One protocol line as one HTTP chunk, flushed. False => the reader is gone
            (BrokenPipe) — the pipe is the liveness signal, exactly as in koreops._tap_say."""
            line = (f"{kind} {payload}\n" if payload else f"{kind}\n").encode("utf-8")
            try:
                self.wfile.write(b"%X\r\n" % len(line) + line + b"\r\n")
                self.wfile.flush()
                return True
            except (BrokenPipeError, ConnectionResetError, OSError, ValueError):
                return False

        def emit_tap_events() -> bool:
            for raw_ev in _drain_tap_events(tap_events, tap_ev_lock):
                if not emit("v", raw_ev):
                    return False
            return True

        try:
            res = tap.start()
            if not res.get("ok"):
                emit("e", str(res.get("error") or "attach 失败，没说为什么"))
                return
            emitted_gap = False
            if res.get("seq_gap"):
                gap = res["seq_gap"] if isinstance(res["seq_gap"], dict) else {}
                if not emit("q", f"{int(gap.get('base_seq') or 0)}:{int(gap.get('requested_seq') or since_seq)}"):
                    return
                emitted_gap = True
            if not emit("r", f"{res['cols']}x{res['rows']}"):
                return
            if res.get("paint") and not emit(
                    "o", base64.b64encode(res["paint"]).decode("ascii")):
                return
            if not emit_tap_events():
                return
            while True:
                got = tap.pull(TAP_PULL_WAIT_S)
                if not emit_tap_events():
                    return
                if got.get("seq_gap") and not emitted_gap:
                    gap = got["seq_gap"] if isinstance(got["seq_gap"], dict) else {}
                    if not emit("q", f"{int(gap.get('base_seq') or 0)}:{int(gap.get('requested_seq') or since_seq)}"):
                        return
                    emitted_gap = True
                if got.get("geom") and not emit("g", got["geom"]):
                    return
                data = got.get("bytes") or b""
                if data:
                    b64_data = base64.b64encode(data).decode("ascii")
                    seq_val = got.get("seq")
                    if seq_val is not None:
                        if not emit("s", f"{int(seq_val)} {b64_data}"):
                            return
                    elif not emit("o", b64_data):
                        return
                    last_beat = time.time()
                elif not got.get("dead"):
                    # The heartbeat is NOT optional: it is what makes teardown prompt on a
                    # quiet pane. A reader that has gone away turns the next write into a
                    # broken pipe, and that is the only thing that tears this down.
                    if time.time() - last_beat >= 2.0:
                        if not emit("h", f"{time.time():.3f}"):
                            return
                        last_beat = time.time()
                if got.get("dead"):
                    emit("e", str(got["dead"]))
                    return
        except (BrokenPipeError, ConnectionResetError, OSError):
            return
        except Exception as exc:  # noqa: BLE001
            emit("e", f"{type(exc).__name__}: {exc}")
        finally:
            # The browser closed -> the bridge closed its response -> our next write got
            # BrokenPipe -> here. Closing the pane kills the local `tmux -C attach -r`, so
            # the thing this stream borrowed is gone now, not whenever something notices.
            tap.close()
            try:
                self.wfile.write(b"0\r\n\r\n")  # terminating chunk, best effort
                self.wfile.flush()
            except (BrokenPipeError, ConnectionResetError, OSError, ValueError):
                pass


# ============================================================================== main


def _write_portfile(port: int) -> None:
    os.makedirs(RUNTIME_DIR, mode=0o700, exist_ok=True)
    tmp = f"{PORTFILE}.tmp.{os.getpid()}"
    with open(tmp, "w") as f:
        f.write(str(port))
    os.replace(tmp, PORTFILE)


class _AgentServer(ThreadingHTTPServer):
    # listen() backlog (stdlib default 5): several taps + /exec arriving together must not
    # overflow it, or the kernel drops SYNs and the server's call waits out a retry.
    request_queue_size = 128
    tls_handshake_timeout = 10.0

    def process_request_thread(self, request, client_address):
        """Run TLS handshake inside the per-connection worker thread (never on accept thread)."""
        if isinstance(request, ssl.SSLSocket):
            try:
                request.settimeout(self.tls_handshake_timeout)
                request.do_handshake()
                request.settimeout(None)
            except (ssl.SSLError, OSError, TimeoutError) as exc:
                log(f"TLS handshake failed from {client_address}: {exc}")
                self.shutdown_request(request)
                return
        super().process_request_thread(request, client_address)


def _reverse_rpc_dispatch(op: str, params: dict) -> dict:
    """Handle multiplexed RPC requests arriving over outbound `/ws/agent` (REX-23)."""
    pol_err = _check_agent_device_policy(reverse=True)
    if pol_err:
        return {"ok": False, "error": pol_err}
    if op == "ping":
        return {
            "ok": True,
            "node_ip": NODE_IP,
            "pid": os.getpid(),
            "started_at": STARTED_AT,
            "server_id": SERVER_ID,
            "sessions": list_kore_sessions(),
        }
    if op == "exec":
        cmd = str(params.get("cmd") or "")
        timeout = int(params.get("timeout") or 30)
        return _exec(cmd, timeout)
    if op == "runtime":
        sub_op = str(params.get("op") or "")
        sub_params = params.get("params") if isinstance(params.get("params"), dict) else {}
        return _load_node_runtime().dispatch(sub_op, sub_params)
    if op == "ports":
        mh = _load_multihost()
        return {"ok": True, "node_ip": NODE_IP, "ports": mh.list_listening_ports_linux()}
    if op == "upload":
        mh = _load_multihost()
        mgr = mh.get_upload_manager()
        raw = base64.b64decode(str(params.get("data_b64") or "").encode("ascii"))
        return mgr.save_stream(
            str(params.get("cwd") or "."),
            str(params.get("filename") or ""),
            raw,
            session_key=str(params.get("session_key") or params.get("session") or "default"),
            mode=int(params["mode"]) if params.get("mode") is not None else None,
            mtime=float(params["mtime"]) if params.get("mtime") is not None else None,
        )
    return {"ok": False, "error": f"unknown reverse agent rpc op {op!r}"}


def _reverse_tap_dispatch(_stream_id: str, req: dict, emit, stop_ev: threading.Event) -> None:
    """Stream a pane or native-pty session back over the reverse WS channel (REX-23)."""
    session = str(req.get("session") or "")
    if not SESSION_NAME_RE.match(session):
        emit("e", 0, f"bad session name {session!r}")
        return
    try:
        hist = max(0, min(50000, int(req.get("hist") or 400)))
        max_bytes = max(4096, min(8 * 1024 * 1024, int(req.get("max_bytes") or 262144)))
        since_seq = max(0, int(req.get("since_seq") or 0))
    except (TypeError, ValueError):
        emit("e", 0, "invalid numeric tap parameter")
        return
    window = req.get("window")
    pane = req.get("pane")

    backend = str(req.get("backend") or "").strip()
    use_pty = backend == "native-pty"
    if not use_pty and window is None and pane is None:
        try:
            use_pty = _load_node_runtime().pty_has(session)
        except Exception:  # noqa: BLE001
            use_pty = False
    tap_events, tap_ev_lock, tap_on_event = _make_tap_event_sink()
    tap = _make_native_pty_tap(
        session, since_seq=since_seq, hist_lines=hist, max_bytes=max_bytes,
        on_event=tap_on_event,
    ) if use_pty else PaneTap(
        session, hist, max_bytes, window=window, pane=pane
    )
    seq = since_seq
    last_beat = time.time()

    def emit_tap_events() -> bool:
        for raw_ev in _drain_tap_events(tap_events, tap_ev_lock):
            if not emit("v", seq, raw_ev):
                return False
        return True

    try:
        res = tap.start()
        if not res.get("ok"):
            emit("e", seq, str(res.get("error") or "attach failed"))
            return
        if res.get("seq_gap"):
            if not emit("q", seq, json.dumps(res["seq_gap"])):
                return
        if not emit("r", seq, f"{res['cols']}x{res['rows']}"):
            return
        if res.get("paint"):
            seq = int(res.get("seq") or (seq + 1))
            if not emit("o", seq, base64.b64encode(res["paint"]).decode("ascii")):
                return
        if not emit_tap_events():
            return
        while not stop_ev.is_set():
            got = tap.pull(TAP_PULL_WAIT_S)
            if stop_ev.is_set():
                return
            if not emit_tap_events():
                return
            if got.get("seq_gap"):
                if not emit("q", seq, json.dumps(got["seq_gap"])):
                    return
            if got.get("geom"):
                if not emit("g", seq, str(got["geom"])):
                    return
            data = got.get("bytes") or b""
            if data:
                got_seq = got.get("seq")
                seq = int(got_seq) if got_seq is not None else (seq + 1)
                if not emit("o", seq, base64.b64encode(data).decode("ascii")):
                    return
                last_beat = time.time()
            elif not got.get("dead") and time.time() - last_beat >= 2.0:
                if not emit("h", seq, f"{time.time():.3f}"):
                    return
                last_beat = time.time()
            if got.get("dead"):
                emit("e", seq, str(got["dead"]))
                return
    finally:
        tap.close()


def _parse_agent_cli_args(argv: list[str]) -> dict:
    opts = {
        "reverse": KORE_AGENT_REVERSE,
        "server": KORE_BRIDGE_URL,
        "token": KORE_AGENT_TOKEN,
        "tls_cert": KORE_AGENT_TLS_CERT,
        "tls_key": KORE_AGENT_TLS_KEY,
        "tls_ca": KORE_AGENT_TLS_CA,
    }
    i = 0
    while i < len(argv):
        a = argv[i]
        if a == "--reverse":
            opts["reverse"] = True
        elif a == "--server" and i + 1 < len(argv):
            i += 1
            opts["server"] = argv[i]
        elif a == "--token" and i + 1 < len(argv):
            i += 1
            opts["token"] = argv[i]
        elif a == "--tls-cert" and i + 1 < len(argv):
            i += 1
            opts["tls_cert"] = argv[i]
        elif a == "--tls-key" and i + 1 < len(argv):
            i += 1
            opts["tls_key"] = argv[i]
        elif a == "--tls-ca" and i + 1 < len(argv):
            i += 1
            opts["tls_ca"] = argv[i]
        i += 1
    return opts


def _run_reverse_mode(server_url: str, token: str, stop: threading.Event) -> int:
    """REX-23: Outbound persistent WS client mode — zero inbound listening ports."""
    mh = _load_multihost()
    install_hooks()
    log(f"starting in --reverse outbound WS mode -> {server_url} (node_ip={NODE_IP}, zero inbound ports)")
    _write_status(ok=False, mode="reverse_ws", state="connecting", server=server_url, reachable=False)

    def _on_connected() -> None:
        _write_status(ok=True, mode="reverse_ws", state="connected", server=server_url, reachable=True)

    def _on_disconnected(msg: str) -> None:
        log(f"reverse WS: {msg}")
        _write_status(ok=False, mode="reverse_ws", state="reconnecting", server=server_url,
                      reachable=False, error=msg)

    ssl_ctx = mh.build_ssl_context(
        server_side=False,
        ca_file=KORE_AGENT_TLS_CA,
        cert_file=KORE_AGENT_TLS_CERT,
        key_file=KORE_AGENT_TLS_KEY,
    ) if server_url.strip().lower().startswith(("https://", "wss://")) else None
    client = mh.ReverseAgentClient(
        server_url,
        token=token,
        node_ip=NODE_IP,
        hostname=socket.gethostname(),
        version=_agent_version(),
        server_id=SERVER_ID,
        sessions_fn=list_kore_sessions,
        rpc_handler=_reverse_rpc_dispatch,
        tap_handler=_reverse_tap_dispatch,
        on_connect=_on_connected,
        ssl_context=ssl_ctx,
        heartbeat_s=HEARTBEAT_S,
    )
    rc = client.run_forever(stop, on_disconnect=_on_disconnected)
    if rc == 3:
        _write_status(ok=False, rejected=True, mode="reverse_ws", state="rejected",
                      server=server_url, reachable=False, error="token rejected by server")
    return rc


def _acquire_agent_lock(lock_path: str | None = None):
    """Acquire non-blocking host-local flock on `$RUNTIME_DIR/agent.lock` to refuse duplicate agents."""
    lpath = lock_path or os.path.join(RUNTIME_DIR, "agent.lock")
    os.makedirs(os.path.dirname(lpath) or RUNTIME_DIR, mode=0o700, exist_ok=True)
    fh = open(lpath, "a+", encoding="utf-8")
    try:
        fcntl.flock(fh.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        holder = ""
        try:
            fh.seek(0)
            holder = fh.read().strip()
        except OSError:
            pass
        fh.close()
        log(f"REFUSING to start: another kore-agent holds {lpath}" + (f" (pid={holder})" if holder else ""))
        return None
    try:
        fh.seek(0)
        fh.truncate()
        fh.write(f"{os.getpid()}\n")
        fh.flush()
    except OSError:
        pass
    return fh


def main(argv: list[str] | None = None) -> int:
    global KORE_BRIDGE_URL, KORE_AGENT_TOKEN, KORE_AGENT_TLS_CERT, KORE_AGENT_TLS_KEY, KORE_AGENT_TLS_CA, KORE_AGENT_SCHEME
    opts = _parse_agent_cli_args(list(sys.argv[1:] if argv is None else argv))
    if opts["server"]:
        KORE_BRIDGE_URL = opts["server"]
    if opts["token"]:
        KORE_AGENT_TOKEN = opts["token"]
    if opts["tls_cert"]:
        KORE_AGENT_TLS_CERT = opts["tls_cert"]
        KORE_AGENT_SCHEME = "https"
    if opts["tls_key"]:
        KORE_AGENT_TLS_KEY = opts["tls_key"]
    if opts["tls_ca"]:
        KORE_AGENT_TLS_CA = opts["tls_ca"]

    if not KORE_BRIDGE_URL:
        log("REFUSING to start: KORE_BRIDGE_URL is unset — a client agent has no server to "
            "report to. Join with `kore client --server <ip:port> --token <tok>`, which sets "
            "it for you; there is no default and no shared-file fallback.")
        return 2

    local_only = KORE_AGENT_BIND in ("127.0.0.1", "localhost", "::1")
    pol_err = _check_agent_device_policy(reverse=bool(opts["reverse"]), local_only=local_only)
    if pol_err:
        log(f"REFUSING to start: {pol_err}")
        _write_status(ok=False, rejected=True, error=pol_err)
        return 2

    stop = threading.Event()

    def _shutdown(signum, frame):  # noqa: ARG001
        stop.set()

    for sig in (signal.SIGTERM, signal.SIGINT):
        try:
            signal.signal(sig, _shutdown)
        except (ValueError, OSError):
            pass

    lock_fh = _acquire_agent_lock()
    if lock_fh is None:
        return 2

    try:
        if opts["reverse"]:
            return _run_reverse_mode(KORE_BRIDGE_URL, KORE_AGENT_TOKEN, stop)

        if not KORE_AGENT_TOKEN and not local_only:
            log(f"REFUSING to start: KORE_AGENT_TOKEN is empty and bind is {KORE_AGENT_BIND!r} "
                f"(/exec would be unauthenticated RCE). Set KORE_AGENT_TOKEN, or bind "
                f"KORE_AGENT_BIND=127.0.0.1 for a deliberately local-only agent.")
            return 2
        if not KORE_AGENT_TOKEN:
            log("WARNING: KORE_AGENT_TOKEN is empty — auth is OFF (bound to localhost only).")

        try:
            httpd = _AgentServer((KORE_AGENT_BIND, KORE_AGENT_PORT), Handler)
        except OSError as exc:
            log(f"REFUSING to start: cannot bind {KORE_AGENT_BIND}:{KORE_AGENT_PORT} ({exc})")
            return 2
        if KORE_AGENT_TLS_CERT:
            mh = _load_multihost()
            ssl_ctx = mh.build_ssl_context(
                server_side=True,
                cert_file=KORE_AGENT_TLS_CERT,
                key_file=KORE_AGENT_TLS_KEY,
                ca_file=KORE_AGENT_TLS_CA,
            )
            if ssl_ctx is not None:
                httpd.socket = ssl_ctx.wrap_socket(
                    httpd.socket, server_side=True, do_handshake_on_connect=False
                )
        httpd.daemon_threads = True
        port = httpd.server_address[1]
        _write_portfile(port)
        install_hooks()  # idempotent; opt out with KORE_NO_HOOKS=1
        log(f"listening on {KORE_AGENT_BIND}:{port} (node_ip={NODE_IP}, "
            f"url={KORE_AGENT_SCHEME}://{NODE_IP}:{port}, auth={'on' if KORE_AGENT_TOKEN else 'OFF'})")

        # Serve FIRST, then register: the server probes this agent back while answering the
        # registration (to tell the user whether server -> client works), so the agent must
        # already be answering requests when the first POST goes out.
        threading.Thread(target=httpd.serve_forever, daemon=True, name="kore-agent-http").start()

        # Seed the registration before the first heartbeat interval elapses. A refused token is
        # final (exit 3); any other failure is transient and the heartbeat keeps retrying.
        rc = 0
        if beat(port):
            threading.Thread(target=heartbeat_loop, args=(port, stop, stop.set), daemon=True,
                             name="kore-agent-heartbeat").start()
            while not stop.wait(1.0):
                pass
            if os.path.exists(STATUSFILE) and _rejected_now():
                rc = 3
        else:
            rc = 3
        httpd.shutdown()
        httpd.server_close()
        try:
            unpublish()
        except Exception:  # noqa: BLE001
            pass
        return rc
    finally:
        try:
            fcntl.flock(lock_fh.fileno(), fcntl.LOCK_UN)
        except OSError:
            pass
        try:
            lock_fh.close()
        except OSError:
            pass


def _rejected_now() -> bool:
    try:
        with open(STATUSFILE) as f:
            d = json.load(f)
        return bool(d.get("rejected")) and d.get("pid") == os.getpid()
    except (OSError, ValueError):
        return False


if __name__ == "__main__":
    # Subcommands that must run WITHOUT a server (Claude Code invokes the hook; the installer
    # runs on the self node where no agent lives) — handle them before main()'s env checks.
    _argv = sys.argv[1:]
    if _argv[:1] == ["hook"]:
        sys.exit(hook_main(_argv[1] if len(_argv) > 1 else ""))
    if _argv[:1] == ["install-hooks"]:
        sys.exit(0 if install_hooks() else 1)
    sys.exit(main())
