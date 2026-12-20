"""A throwaway, fully isolated kore board for end-to-end tests.

Nothing here touches the live board: own port, own KORE_STATE_HOME / KORE_RUNTIME_DIR /
HOME, a private tmux server (TMUX_TMPDIR), and a fake `claude` on PATH. Everything lives
under one temp dir that is removed on exit. Stdlib only.
"""
from __future__ import annotations

import contextlib
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
KORE = os.path.join(ROOT, "kore")
PREFIX = "e2e-"
SELF_IP = "127.0.0.1"


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class Board:
    def __init__(self, tmp: str, port: int, env: dict, allowlist: str | None) -> None:
        self.tmp, self.port, self.env, self.allowlist = tmp, port, env, allowlist
        self.url = f"http://127.0.0.1:{port}"
        self.token = ""

    # -- http ---------------------------------------------------------------------
    def req(self, method: str, path: str, body: dict | None = None, *, auth: bool = True,
            timeout: float = 20):
        data = json.dumps(body).encode() if body is not None else None
        r = urllib.request.Request(self.url + path, data=data, method=method)
        if data is not None:
            r.add_header("Content-Type", "application/json")
        if auth:
            r.add_header("Authorization", "Bearer " + self.token)
        try:
            with urllib.request.urlopen(r, timeout=timeout) as resp:
                raw = resp.read()
                return resp.status, (json.loads(raw) if raw[:1] in (b"{", b"[") else raw)
        except urllib.error.HTTPError as e:
            raw = e.read()
            try:
                return e.code, json.loads(raw)
            except ValueError:
                return e.code, raw

    def get(self, path: str, **kw):
        return self.req("GET", path, **kw)

    def post(self, path: str, body: dict | None = None, **kw):
        return self.req("POST", path, body or {}, **kw)

    # -- tmux (private server) -----------------------------------------------------
    def tmux(self, *args: str) -> subprocess.CompletedProcess:
        return subprocess.run(["tmux", *args], env=self.env, capture_output=True, text=True)

    def new_session(self, name: str, cwd: str | None = None, cmd: str = "") -> None:
        a = ["new-session", "-d", "-s", PREFIX + name, "-x", "120", "-y", "30"]
        if cwd:
            a += ["-c", cwd]
        if cmd:
            a.append(cmd)
        r = self.tmux(*a)
        assert r.returncode == 0, r.stderr

    def capture(self, name: str) -> str:
        return self.tmux("capture-pane", "-p", "-t", PREFIX + name).stdout

    def wait_for(self, fn, timeout: float = 15, every: float = 0.2, what: str = "condition"):
        end = time.time() + timeout
        last = None
        while time.time() < end:
            try:
                last = fn()
                if last:
                    return last
            except Exception as e:  # noqa: BLE001 - retried until the deadline
                last = e
            time.sleep(every)
        raise AssertionError(f"timed out waiting for {what} (last={last!r})")

    def log(self) -> str:
        p = os.path.join(self.env["KORE_RUNTIME_DIR"], "server.log")
        for f in os.listdir(self.env["KORE_RUNTIME_DIR"]):
            if f.startswith("server-") and f.endswith(".log"):
                p = os.path.join(self.env["KORE_RUNTIME_DIR"], f)
        try:
            with open(p, encoding="utf-8", errors="replace") as fh:
                return fh.read()
        except OSError:
            return ""


@contextlib.contextmanager
def board(allowlist: dict | None = None, extra_env: dict | None = None):
    tmp = tempfile.mkdtemp(prefix="kore-e2e-")
    try:
        for d in ("home", "state", "run", "tmux", "bin", "work"):
            os.makedirs(os.path.join(tmp, d))
        # a stand-in for Claude Code: prints a marker, then echoes whatever is typed
        fake = os.path.join(tmp, "bin", "claude")
        with open(fake, "w") as f:
            f.write("#!/bin/sh\necho FAKE-CLAUDE-READY\nwhile IFS= read -r l; do echo \"you said: $l\"; done\n")
        os.chmod(fake, 0o755)
        port = free_port()
        env = {k: v for k, v in os.environ.items()
               if k not in ("TMUX", "TMUX_PANE")
               and not k.upper().endswith("_PROXY")
               and not k.startswith(("KORE_", "WB_", "RSI_"))}
        env.update({
            "HOME": os.path.join(tmp, "home"),
            "KORE_STATE_HOME": os.path.join(tmp, "state"),
            "KORE_RUNTIME_DIR": os.path.join(tmp, "run"),
            "TMUX_TMPDIR": os.path.join(tmp, "tmux"),
            "PATH": os.path.join(tmp, "bin") + os.pathsep + env.get("PATH", ""),
            "WB_HOST": "127.0.0.1", "WB_PORT": str(port),
            "KORE_NODE_IP": SELF_IP, "KORE_BRIDGE_PREFIX": PREFIX,
            "KORE_NO_HOOKS": "1", "NO_PROXY": "*", "no_proxy": "*",
        })
        al = None
        if allowlist is not None:
            al = os.path.join(tmp, "allowlist.json")
            with open(al, "w") as f:
                json.dump({"kore": allowlist}, f)
            env["RSI_DISPATCH_ALLOWLIST"] = al
        env.update(extra_env or {})
        b = Board(tmp, port, env, al)
        r = subprocess.run([sys.executable, KORE, "server"], env=env, capture_output=True,
                           text=True, timeout=60, cwd=tmp)
        if r.returncode != 0:
            raise RuntimeError(f"kore server failed: {r.stdout[-800:]} {r.stderr[-800:]}")
        with open(os.path.join(tmp, "state", "wb.token")) as f:
            b.token = f.read().strip()
        b.wait_for(lambda: b.get("/api/health", auth=False)[0] == 200, 20, what="board health")
        try:
            yield b
        finally:
            subprocess.run([sys.executable, KORE, "down"], env=env, capture_output=True,
                           timeout=60, cwd=tmp)
            subprocess.run(["tmux", "kill-server"], env=env, capture_output=True)
            _shutdown_test_pty_daemons(env["KORE_RUNTIME_DIR"])
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def _shutdown_test_pty_daemons(runtime_dir: str) -> None:
    """Cleanly shut down any NativePtyDaemon spawned inside an isolated test runtime dir."""
    import signal as _signal  # noqa: PLC0415

    src_dir = os.path.join(ROOT, "src")
    if src_dir not in sys.path:
        sys.path.insert(0, src_dir)
    try:
        from kore.backends.native_pty import NativePtyClient  # noqa: PLC0415
    except Exception:  # noqa: BLE001
        NativePtyClient = None  # type: ignore[assignment]

    for cand in (runtime_dir, os.path.join(runtime_dir, "pty")):
        if NativePtyClient is not None:
            try:
                NativePtyClient(runtime_dir=cand, auto_start=False).shutdown(kill_sessions=True)
            except Exception:  # noqa: BLE001
                pass
        pid_file = os.path.join(cand, "daemon.pid")
        if os.path.isfile(pid_file):
            try:
                pid = int(open(pid_file, encoding="utf-8").read().strip())
                if pid > 1 and pid != os.getpid():
                    os.kill(pid, _signal.SIGTERM)
            except Exception:  # noqa: BLE001
                pass


# ---------------------------------------------------------------- minimal WS client
import base64 as _b64  # noqa: E402
import hashlib as _hl  # noqa: E402
import struct as _st  # noqa: E402


class WS:
    """Just enough RFC 6455 for the board's read-only /ws: text frames in, JSON out."""

    def __init__(self, board: "Board", path: str = "/ws", *, token: bool = True) -> None:
        self.s = socket.create_connection(("127.0.0.1", board.port), timeout=10)
        key = _b64.b64encode(os.urandom(16)).decode()
        q = f"?token={board.token}" if token else ""
        self.s.sendall((f"GET {path}{q} HTTP/1.1\r\nHost: 127.0.0.1\r\nUpgrade: websocket\r\n"
                        f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\n"
                        f"Sec-WebSocket-Version: 13\r\n\r\n").encode())
        head = b""
        while b"\r\n\r\n" not in head:
            c = self.s.recv(4096)
            if not c:
                break
            head += c
        self.status = int(head.split(b" ", 2)[1]) if head else 0
        self._buf = head.split(b"\r\n\r\n", 1)[1] if b"\r\n\r\n" in head else b""

    def _need(self, n: int) -> bytes:
        while len(self._buf) < n:
            c = self.s.recv(65536)
            if not c:
                raise EOFError("ws closed")
            self._buf += c
        out, self._buf = self._buf[:n], self._buf[n:]
        return out

    def send_json(self, obj: dict) -> None:
        data = json.dumps(obj).encode()
        mask = os.urandom(4)
        n = len(data)
        hdr = bytes([0x81]) + (bytes([0x80 | n]) if n < 126 else bytes([0x80 | 126]) + _st.pack(">H", n))
        self.s.sendall(hdr + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(data)))

    def recv_json(self, timeout: float = 10) -> dict | None:
        # Absolute deadline: non-text frames (pings, WS v3 binary terminal data) are skipped,
        # and a busy stream would otherwise keep this loop alive forever, one frame at a time.
        end = time.time() + timeout
        while True:
            left = end - time.time()
            if left <= 0:
                raise socket.timeout("no JSON frame before deadline")
            self.s.settimeout(left)
            b0, b1 = self._need(2)
            n = b1 & 0x7F
            if n == 126:
                n = _st.unpack(">H", self._need(2))[0]
            elif n == 127:
                n = _st.unpack(">Q", self._need(8))[0]
            payload = self._need(n)
            op = b0 & 0x0F
            if op == 0x1:
                return json.loads(payload)
            if op == 0x8:
                return None            # close; pings (0x9) are ignored

    def collect(self, until, timeout: float = 15) -> list:
        """Read frames until until(frames) is true (or timeout); returns every frame."""
        frames, end = [], time.time() + timeout
        while time.time() < end and not until(frames):
            try:
                m = self.recv_json(max(0.2, end - time.time()))
            except (socket.timeout, EOFError):
                break
            if m is None:
                break
            frames.append(m)
        return frames

    def close(self) -> None:
        try:
            self.s.close()
        except OSError:
            pass
