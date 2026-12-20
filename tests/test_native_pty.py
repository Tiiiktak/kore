"""Tests for kore.backends (base, tmux adapter, and persistent Native PTY daemon)."""

from __future__ import annotations

import base64
import os
import re
import stat
import sys
import tempfile
import threading
import time
from pathlib import Path
from typing import Any

import pytest

SRC_DIR = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src")
if SRC_DIR not in sys.path:
    sys.path.insert(0, SRC_DIR)

from kore.backends import (
    EventRing,
    NativePtyBackend,
    NativePtyClient,
    NativePtyTap,
    SessionBackend,
    SessionMeta,
    SessionSpec,
    TmuxBackend,
    build_provider_command,
    build_provider_shell_cmd,
)


def _short_runtime_dir(tmp_path: Path) -> tuple[str, tempfile.TemporaryDirectory | None]:
    """Use tmp_path when short enough for AF_UNIX sun_path, else a short temp dir."""
    cand = str(tmp_path / "p")
    if len(os.path.join(cand, "daemon.sock").encode("utf-8")) <= 100:
        os.makedirs(cand, mode=0o700, exist_ok=True)
        return cand, None
    td = tempfile.TemporaryDirectory(prefix="kp-")
    return td.name, td


@pytest.fixture()
def pty_env(tmp_path: Path):
    """Isolated PtyDaemon + NativePtyClient + NativePtyBackend, torn down cleanly."""
    rdir, fallback_td = _short_runtime_dir(tmp_path)
    client = NativePtyClient(runtime_dir=rdir, node_ip="127.0.0.1", resize_lease_ttl=30.0)
    backend = NativePtyBackend(client=client)
    try:
        yield rdir, client, backend
    finally:
        try:
            client.shutdown(kill_sessions=True)
        except Exception:  # noqa: BLE001
            pass
        deadline = time.monotonic() + 3.0
        while client.is_running() and time.monotonic() < deadline:
            time.sleep(0.05)
        if fallback_td is not None:
            fallback_td.cleanup()


def _read_until(stream, needle: bytes, timeout: float = 5.0) -> tuple[bytes, list[dict[str, Any]]]:
    """Accumulate output events from a PtyStream until `needle` appears."""
    buf = bytearray()
    events: list[dict[str, Any]] = []
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        rem = max(0.05, deadline - time.monotonic())
        ev = stream.read_event(timeout=min(0.25, rem))
        if ev is None:
            continue
        events.append(ev)
        if ev.get("type") == "output" and ev.get("data_b64"):
            buf += base64.b64decode(ev["data_b64"])
            if needle in buf:
                return bytes(buf), events
        elif ev.get("type") in ("exit", "eof"):
            break
    return bytes(buf), events


def _pid_alive(pid: int) -> bool:
    """Return True if pid exists and is not a zombie."""
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    try:
        with open(f"/proc/{pid}/stat", encoding="utf-8") as f:
            parts = f.read().rsplit(")", 1)[-1].split()
        if parts and parts[0] == "Z":
            return False
    except OSError:
        pass
    return True


# ------------------------------------------------------------------ Base & Tmux tests


def test_provider_commands_and_shell_cmds():
    assert build_provider_command("claude") == ["claude", "--dangerously-skip-permissions"]
    assert build_provider_command("claude", resume_id="sess-123") == [
        "claude",
        "--dangerously-skip-permissions",
        "--resume",
        "sess-123",
    ]
    assert build_provider_command("agy") == ["agy"]
    assert build_provider_command("agy", resume_id="conv-9") == ["agy", "--resume", "conv-9"]
    assert build_provider_command("codex") == ["codex"]
    sh_cmd = build_provider_command("shell")
    assert len(sh_cmd) == 2 and sh_cmd[1] == "-l"

    shell_str = build_provider_shell_cmd("claude", "~/work", resume_id="r1")
    assert 'cd "$HOME"' in shell_str
    assert "IS_SANDBOX=1" in shell_str
    assert "--dangerously-skip-permissions" in shell_str
    assert "--resume r1" in shell_str

    with pytest.raises(ValueError):
        build_provider_command("unknown-agent")


def test_tmux_backend_adapter_protocol():
    class FakeBridge:
        TMUX_PREFIX = "kore-"

        def __init__(self) -> None:
            self.cmds: list[str] = []
            self.sessions: set[str] = set()
            self.reg: dict[str, dict[str, Any]] = {}
            self._lock = threading.Lock()

        def _local_node_ip(self) -> str:
            return "127.0.0.1"

        def validate_ip(self, ip: str) -> str:
            return ip

        def norm_name(self, name: str) -> str:
            return name if name.startswith(self.TMUX_PREFIX) else self.TMUX_PREFIX + name

        def session_lock(self, node_ip: str, name: str):
            return self._lock

        def has_session(self, node_ip: str, name: str) -> bool:
            return name in self.sessions

        def sh(self, node_ip: str, cmd: str, timeout: int = 30) -> dict[str, Any]:
            self.cmds.append(cmd)
            if "tmux new-session" in cmd:
                m = re.search(r"-s (\S+)", cmd)
                if m:
                    self.sessions.add(m.group(1))
                return {"stdout": "OK\n", "stderr": "", "rc": 0}
            if "tmux display-message" in cmd:
                return {"stdout": "120\t36\t4321\tagy\t/tmp\n", "stderr": "", "rc": 0}
            return {"stdout": "", "stderr": "", "rc": 0}

        def register(self, name: str, node_ip: str, cwd: str, role: str) -> None:
            self.reg[name] = {"node_ip": node_ip, "cwd": cwd, "role": role}

        def load_registry(self) -> dict[str, Any]:
            return dict(self.reg)

        def capture(self, node_ip: str, name: str, lines: int = 40) -> str:
            return "> "

        def session_state(self, node_ip: str, name: str, pane: str) -> str:
            return "idle"

        def kore_list(self, node_ip: str | None = None, with_summary: bool = False) -> dict[str, Any]:
            return {
                "ok": True,
                "sessions": [
                    {
                        "name": name,
                        "node_ip": "127.0.0.1",
                        "cwd": self.reg.get(name, {}).get("cwd", "~"),
                        "role": self.reg.get(name, {}).get("role", ""),
                        "state": "idle",
                        "command": "agy",
                        "live_cwd": "/tmp",
                    }
                    for name in sorted(self.sessions)
                ],
            }

        def kore_stop(self, node_ip: str, name: str) -> dict[str, Any]:
            full = self.norm_name(name)
            existed = full in self.sessions
            self.sessions.discard(full)
            return {"ok": existed, "name": full}

    br = FakeBridge()
    tb = TmuxBackend(br)
    assert isinstance(tb, SessionBackend)

    meta = tb.create(SessionSpec(name="worker1", cwd="/tmp", role="dev", provider="agy", resume_id="c1"))
    assert meta.name == "kore-worker1"
    assert meta.backend == "tmux"
    assert meta.provider == "agy"
    assert any("agy --resume c1" in c for c in br.cmds)

    listed = tb.list_sessions()
    assert len(listed) == 1 and listed[0].name == "kore-worker1"

    tb.write("worker1", b"hi\r")
    assert any("tmux send-keys -t =kore-worker1: -H 68 69 0d" in c for c in br.cmds)

    rz = tb.resize("worker1", 140, 44, owner="tab1")
    assert rz["ok"] is True and rz["cols"] == 140 and rz["rows"] == 44

    got = tb.get_meta("worker1")
    assert got is not None and got.pid == 4321

    assert tb.kill("worker1") is True
    assert tb.get_meta("worker1") is None


def test_event_ring_eviction_and_utf8_safety():
    ring = EventRing(max_bytes=4096, initial_cols=80, initial_rows=24)
    for i in range(40):
        ring.append_output(f"line-{i:03d}-你好世界-\x1b[32mOK\x1b[0m\n".encode("utf-8") * 10)
    assert ring.buffered_bytes <= 4096
    assert ring.base_seq > 0
    evs, truncated = ring.events_since(1)
    assert truncated is True
    assert evs and all(ev["seq"] > 1 for ev in evs)
    # Full replay from 0 is not marked truncated-for-cursor, and every chunk decodes cleanly.
    evs0, _ = ring.events_since(0)
    combined = b"".join(base64.b64decode(e["data_b64"]) for e in evs0 if e["type"] == "output")
    decoded = combined.decode("utf-8")
    assert "你好世界" in decoded


# ------------------------------------------------------------------ Native PTY daemon tests


def test_daemon_startup_write_and_utf8_ansi_streaming(pty_env, tmp_path: Path):
    rdir, client, backend = pty_env
    assert isinstance(backend, SessionBackend)

    pong = client.ensure_daemon()
    assert pong["ok"] is True
    assert isinstance(pong["pid"], int) and pong["pid"] > 0

    # Verify Unix socket permissions are 0600 and pidfile exists in host-local runtime dir.
    sock_mode = stat.S_IMODE(os.stat(client.socket_path).st_mode)
    assert sock_mode == 0o600
    assert os.path.isfile(client.pid_path)

    meta = backend.create(
        SessionSpec(
            name="utf8test",
            cwd=str(tmp_path),
            role="tester",
            provider="shell",
            runtime="native-pty",
            cols=100,
            rows=30,
            command=["/bin/bash", "--noprofile", "--norc"],
        )
    )
    assert isinstance(meta, SessionMeta)
    assert meta.name == "kore-utf8test"
    assert meta.backend == "native-pty"
    assert meta.status == "running"
    assert meta.pid is not None and _pid_alive(meta.pid)
    # The daemon canonicalises its state under <runtime_dir>/pty/ (default_pty_socket_path).
    assert os.path.isfile(os.path.join(os.path.dirname(client.socket_path), "sessions", "kore-utf8test.json"))

    with backend.attach("kore-utf8test", since_seq=0) as stream:
        stream.read_replay(timeout=2.0)
        # Send command producing UTF-8 Chinese + ANSI color escape sequence.
        cmd = "printf '\\033[32m你好世界-KORE-OK\\033[0m\\n'\n".encode("utf-8")
        backend.write("kore-utf8test", cmd)
        expected = b"\x1b[32m" + "你好世界-KORE-OK".encode("utf-8") + b"\x1b[0m"
        out, _ = _read_until(stream, expected, timeout=5.0)
        assert expected in out


def test_sequence_numbered_replay_on_reconnect(pty_env, tmp_path: Path):
    _rdir, _client, backend = pty_env
    backend.create(
        SessionSpec(
            name="replay1",
            cwd=str(tmp_path),
            provider="shell",
            runtime="native-pty",
            command=["/bin/bash", "--noprofile", "--norc"],
        )
    )

    # First attach: produce marker 1 (formatted so PTY echo does not match the result)
    # and record seq right after the rendered output arrives.
    with backend.attach("kore-replay1", since_seq=0) as s1:
        s1.read_replay(timeout=2.0)
        backend.write("kore-replay1", b"printf 'MARKER_%s_111\\n' ONE\n")
        out1, _ = _read_until(s1, b"MARKER_ONE_111", timeout=5.0)
        assert b"MARKER_ONE_111" in out1
        seq_after_one = s1.last_seq
        assert seq_after_one > 0

    # No client is attached now. Produce marker 2 and a resize while disconnected.
    res_rz = backend.resize("kore-replay1", 112, 34, owner="resizer-1")
    assert res_rz["ok"] is True
    backend.write("kore-replay1", b"printf 'MARKER_%s_222\\n' TWO\n")
    # Wait briefly for the PTY daemon to buffer the output while detached.
    deadline = time.monotonic() + 5.0
    while time.monotonic() < deadline:
        info = backend.client.info("kore-replay1")
        if info and int(info.get("seq", 0)) > res_rz["seq"]:
            time.sleep(0.2)
            break
        time.sleep(0.05)

    # Reconnect with since_seq=0 -> full replay must contain BOTH markers and the resize in monotonic order.
    with backend.attach("kore-replay1", since_seq=0) as s_full:
        replay_full = s_full.read_replay(timeout=3.0)
        seqs = [ev["seq"] for ev in replay_full]
        assert seqs == sorted(seqs) and len(seqs) == len(set(seqs))
        full_bytes = b"".join(
            base64.b64decode(ev["data_b64"]) for ev in replay_full if ev["type"] == "output"
        )
        assert b"MARKER_ONE_111" in full_bytes
        assert b"MARKER_TWO_222" in full_bytes
        assert any(
            ev["type"] == "resize" and ev["cols"] == 112 and ev["rows"] == 34
            for ev in replay_full
        )

    # Reconnect with since_seq=seq_after_one -> must receive ONLY post-checkpoint events (no MARKER_ONE).
    with backend.attach("kore-replay1", since_seq=seq_after_one) as s_delta:
        replay_delta = s_delta.read_replay(timeout=3.0)
        assert replay_delta
        assert all(ev["seq"] > seq_after_one for ev in replay_delta)
        delta_seqs = [ev["seq"] for ev in replay_delta]
        assert delta_seqs == sorted(delta_seqs)
        delta_bytes = b"".join(
            base64.b64decode(ev["data_b64"]) for ev in replay_delta if ev["type"] == "output"
        )
        assert b"MARKER_ONE_111" not in delta_bytes
        assert b"MARKER_TWO_222" in delta_bytes


def test_resize_and_exclusive_resize_lease_with_stty(pty_env, tmp_path: Path):
    _rdir, _client, backend = pty_env
    backend.create(
        SessionSpec(
            name="rztest",
            cwd=str(tmp_path),
            provider="shell",
            runtime="native-pty",
            cols=100,
            rows=30,
            command=["/bin/bash", "--noprofile", "--norc"],
        )
    )

    def check_stty_size(stream, tag: str) -> tuple[int, int]:
        token = f"SZ_{tag}="
        backend.write("kore-rztest", f"printf '{token}%s\\n' \"$(stty size)\"\n".encode("utf-8"))
        out, _ = _read_until(stream, token.encode("utf-8"), timeout=5.0)
        # Ensure we got the newline after the numbers too.
        deadline = time.monotonic() + 2.0
        while not re.search(rf"{token}(\d+) (\d+)", out.decode("utf-8", "replace")) and time.monotonic() < deadline:
            ev = stream.read_event(timeout=0.2)
            if ev and ev.get("type") == "output" and ev.get("data_b64"):
                out += base64.b64decode(ev["data_b64"])
        m = re.search(rf"{token}(\d+) (\d+)", out.decode("utf-8", "replace"))
        assert m is not None, f"stty size output not found in {out!r}"
        return int(m.group(1)), int(m.group(2))  # (rows, cols)

    # Client A attaches and acquires resize lease.
    stream_a = backend.attach("kore-rztest", since_seq=0, client_id="tab-a")
    try:
        stream_a.read_replay(timeout=2.0)
        assert check_stty_size(stream_a, "INIT") == (30, 100)

        r1 = backend.resize("kore-rztest", 132, 42, owner="tab-a")
        assert r1["ok"] is True
        assert r1["cols"] == 132 and r1["rows"] == 42
        assert check_stty_size(stream_a, "A1") == (42, 132)

        # Non-owner B is rejected without force.
        r_rej = backend.resize("kore-rztest", 80, 24, owner="tab-b", force=False)
        assert r_rej["ok"] is False
        assert r_rej["rejected"] is True
        assert r_rej["reason"] == "resize_lease_held"
        assert r_rej["owner"] == "tab-a"
        assert check_stty_size(stream_a, "STILL_A") == (42, 132)

        # Force overrides lease.
        r_force = backend.resize("kore-rztest", 88, 26, owner="tab-b", force=True)
        assert r_force["ok"] is True
        assert r_force["owner"] == "tab-b"
        assert check_stty_size(stream_a, "B_FORCE") == (26, 88)

        # Give lease back to tab-a so we can test disconnect-triggered release.
        r_a2 = backend.resize("kore-rztest", 110, 33, owner="tab-a", force=True)
        assert r_a2["ok"] is True
    finally:
        # Disconnecting tab-a automatically releases its resize lease!
        stream_a.close()

    # Wait briefly for daemon to process EOF on tab-a's stream socket.
    deadline = time.monotonic() + 2.0
    while time.monotonic() < deadline:
        info = backend.client.info("kore-rztest")
        if info and info.get("resize_owner") == "":
            break
        time.sleep(0.05)

    # Now tab-b can resize WITHOUT force!
    r_b2 = backend.resize("kore-rztest", 96, 28, owner="tab-b", force=False)
    assert r_b2["ok"] is True
    with backend.attach("kore-rztest", since_seq=0, client_id="tab-b") as stream_b:
        stream_b.read_replay(timeout=2.0)
        assert check_stty_size(stream_b, "B_AFTER_DC") == (28, 96)


def test_persistence_across_client_disconnects(pty_env, tmp_path: Path):
    rdir, client1, backend1 = pty_env
    pong1 = client1.ensure_daemon()
    daemon_pid = pong1["pid"]

    backend1.create(
        SessionSpec(
            name="persist1",
            cwd=str(tmp_path),
            provider="shell",
            runtime="native-pty",
            command=["/bin/bash", "--noprofile", "--norc"],
        )
    )
    with backend1.attach("kore-persist1", since_seq=0) as s1:
        s1.read_replay(timeout=2.0)
        backend1.write("kore-persist1", b"export KORE_PERSIST_TOKEN=survived_99\necho SET_DONE\n")
        out, _ = _read_until(s1, b"SET_DONE", timeout=5.0)
        assert b"SET_DONE" in out

    # Simulate a brand-new server/client process connecting to the same host-local runtime dir.
    client2 = NativePtyClient(runtime_dir=rdir, node_ip="127.0.0.1", auto_start=False)
    backend2 = NativePtyBackend(client=client2)
    pong2 = client2.ping()
    assert pong2["pid"] == daemon_pid  # Same detached daemon survived!

    sessions = backend2.list_sessions()
    assert any(s.name == "kore-persist1" and s.status == "running" for s in sessions)

    with backend2.attach("kore-persist1", since_seq=0) as s2:
        s2.read_replay(timeout=2.0)
        backend2.write("kore-persist1", b"echo VAL=$KORE_PERSIST_TOKEN\n")
        out2, _ = _read_until(s2, b"VAL=survived_99", timeout=5.0)
        assert b"VAL=survived_99" in out2


def test_native_pty_tap_protocol_contract(pty_env, tmp_path: Path):
    _rdir, client, backend = pty_env
    backend.create(
        SessionSpec(
            name="tap1",
            cwd=str(tmp_path),
            provider="shell",
            runtime="native-pty",
            cols=90,
            rows=25,
            command=["/bin/bash", "--noprofile", "--norc"],
        )
    )

    # 1. Verify PaneTap-compatible start() / pull() / close() interface.
    tap = backend.tap("kore-tap1")
    try:
        res = tap.start()
        assert res["ok"] is True
        assert res["cols"] == 90 and res["rows"] == 25
        assert isinstance(res["paint"], bytes)
        assert res["dead"] == ""

        # Live output via pull().
        backend.write("kore-tap1", b"echo TAP_LIVE_HELLO\n")
        collected = bytearray()
        deadline = time.monotonic() + 5.0
        while b"TAP_LIVE_HELLO" not in collected and time.monotonic() < deadline:
            got = tap.pull(0.25)
            collected += got["bytes"]
        assert b"TAP_LIVE_HELLO" in collected

        # Resize triggers geom update on pull().
        backend.resize("kore-tap1", 105, 32, owner="tap-driver", force=True)
        seen_geom = ""
        deadline = time.monotonic() + 3.0
        while not seen_geom and time.monotonic() < deadline:
            got = tap.pull(0.25)
            if got["geom"]:
                seen_geom = got["geom"]
        assert seen_geom == "105x32"
    finally:
        assert tap.close() is True

    # 2. Verify verbatim r/o/g/h/e wire protocol via iter_protocol_lines().
    lines: list[str] = []

    def driver() -> None:
        time.sleep(0.25)
        backend.write("kore-tap1", b"echo PROTO_BYTE_STREAM\n")
        time.sleep(0.35)
        backend.resize("kore-tap1", 111, 35, owner="proto-driver", force=True)
        time.sleep(0.6)  # Allow at least one heartbeat on pull_wait=0.2
        backend.kill("kore-tap1")

    t = threading.Thread(target=driver, daemon=True)
    t.start()
    tap2 = NativePtyTap("kore-tap1", client=client)
    for line in tap2.iter_protocol_lines(pull_wait=0.2):
        lines.append(line)
        if line.startswith("e "):
            break
    t.join(timeout=5.0)

    assert lines[0] == "r 105x32"
    kinds = [ln.split(" ", 1)[0] for ln in lines]
    assert "o" in kinds
    assert "g" in kinds
    assert "h" in kinds
    assert kinds[-1] == "e"
    assert "g 111x35" in lines

    # Decode all `o` frames and confirm our marker arrived intact.
    decoded_stream = b"".join(
        base64.b64decode(ln[2:]) for ln in lines if ln.startswith("o ")
    )
    assert b"PROTO_BYTE_STREAM" in decoded_stream


def test_clean_kill_tears_down_process_group_no_zombies(pty_env, tmp_path: Path):
    rdir, _client, backend = pty_env
    meta = backend.create(
        SessionSpec(
            name="killpg1",
            cwd=str(tmp_path),
            provider="shell",
            runtime="native-pty",
            command=["/bin/bash", "--noprofile", "--norc"],
        )
    )
    assert meta.pid is not None
    leader_pid = meta.pid

    with backend.attach("kore-killpg1", since_seq=0) as stream:
        stream.read_replay(timeout=2.0)
        backend.write("kore-killpg1", b"sleep 60 & echo CHILD_PID=$!\n")
        out, _ = _read_until(stream, b"CHILD_PID=", timeout=5.0)
        deadline = time.monotonic() + 2.0
        while not re.search(r"CHILD_PID=(\d+)", out.decode("utf-8", "replace")) and time.monotonic() < deadline:
            ev = stream.read_event(timeout=0.2)
            if ev and ev.get("type") == "output" and ev.get("data_b64"):
                out += base64.b64decode(ev["data_b64"])
        m = re.search(r"CHILD_PID=(\d+)", out.decode("utf-8", "replace"))
        assert m is not None, f"could not find CHILD_PID in {out!r}"
        child_pid = int(m.group(1))
        assert _pid_alive(leader_pid)
        assert _pid_alive(child_pid)

        assert backend.kill("kore-killpg1") is True

        # Stream should receive an exit event promptly.
        got_exit = False
        end_dl = time.monotonic() + 3.0
        while time.monotonic() < end_dl:
            ev = stream.read_event(timeout=0.2)
            if ev and ev.get("type") in ("exit", "eof"):
                got_exit = True
                break
        assert got_exit

    # Give kernel a moment to finish reaping, then verify neither leader nor child survived.
    deadline = time.monotonic() + 2.0
    while (_pid_alive(leader_pid) or _pid_alive(child_pid)) and time.monotonic() < deadline:
        time.sleep(0.05)

    assert not _pid_alive(leader_pid), f"leader pid {leader_pid} still alive/zombie"
    assert not _pid_alive(child_pid), f"child pid {child_pid} orphaned"
    assert backend.get_meta("kore-killpg1") is None
    assert not os.path.exists(os.path.join(rdir, "sessions", "kore-killpg1.json"))


def test_native_pty_strips_tmux_env_vars(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    monkeypatch.setenv("TMUX", "/tmp/tmux-1000/default,999,0")
    monkeypatch.setenv("TMUX_PANE", "%42")
    rdir = str(tmp_path / "pty-env")
    client = NativePtyClient(runtime_dir=rdir, node_ip="127.0.0.1")
    backend = NativePtyBackend(client=client)
    try:
        backend.create(
            SessionSpec(
                name="envchk",
                cwd=str(tmp_path),
                provider="shell",
                runtime="native-pty",
                command=[
                    "/bin/sh",
                    "-c",
                    'printf "TMUX=%s|PANE=%s|KORE=%s\\n" "${TMUX:-NONE}" "${TMUX_PANE:-NONE}" "${KORE_SESSION:-NONE}"; sleep 2',
                ],
            )
        )
        with backend.attach("kore-envchk", since_seq=0) as stream:
            out, _ = _read_until(stream, b"KORE=kore-envchk", timeout=5.0)
            text = out.decode("utf-8", "replace")
            assert "TMUX=NONE|PANE=NONE|KORE=kore-envchk" in text
    finally:
        client.shutdown(kill_sessions=True)


def test_native_pty_ephemeral_promote_and_read_tail(tmp_path: Path):
    rdir = str(tmp_path / "pty-eph")
    client = NativePtyClient(runtime_dir=rdir, node_ip="127.0.0.1")
    backend = NativePtyBackend(client=client)
    try:
        meta = backend.create(
            SessionSpec(
                name="eph1",
                cwd=str(tmp_path),
                provider="shell",
                runtime="native-pty",
                ephemeral=True,
                command=[
                    "/bin/sh",
                    "-c",
                    'printf "\\033[32mHELLO_EPH_TAIL\\033[0m\\nLINE_TWO\\n"; sleep 5',
                ],
            )
        )
        assert meta.ephemeral is True

        # Wait until ring captures output, then verify ANSI-stripped read_tail
        deadline = time.monotonic() + 5.0
        txt = ""
        while time.monotonic() < deadline:
            rd = backend.read_tail("kore-eph1", lines=20, ansi=False)
            if rd.get("ok") and "LINE_TWO" in str(rd.get("text") or ""):
                txt = str(rd.get("text") or "")
                break
            time.sleep(0.05)
        assert "HELLO_EPH_TAIL" in txt
        assert "\x1b[" not in txt

        # Promote ephemeral -> persistent
        prom = backend.promote("kore-eph1")
        assert prom.get("ok") is True
        assert prom["session"]["ephemeral"] is False
        meta2 = backend.get_meta("kore-eph1")
        assert meta2 is not None and meta2.ephemeral is False
    finally:
        client.shutdown(kill_sessions=True)


def test_backend_router_cache_avoids_redundant_pty_list():
    from contextlib import nullcontext
    from kore.backends.router import BackendRouter, RuntimeRouteCache

    calls: list[str] = []

    class FakeBridge:
        def session_lock(self, _ip: str, _name: str):
            return nullcontext()

        def node_runtime_call(self, _ip: str, op: str, params: dict, timeout: int = 5):
            calls.append(op)
            if op == "pty_list":
                return {"ok": True, "sessions": [{"name": "kore-term-1"}]}
            if op == "pty_write":
                return {"ok": True, "sent_bytes": 1}
            if op == "pty_resize":
                return {"ok": True, "cols": params["cols"], "rows": params["rows"]}
            if op == "pty_read":
                return {"ok": True, "text": "ok", "cols": 80, "rows": 24, "status": "running"}
            return {"ok": False}

    router = BackendRouter(cache=RuntimeRouteCache(ttl_s=30.0))
    br = FakeBridge()
    r1 = router.write_pty_input(br, "127.0.0.1", "kore-term-1", b"a", 1)
    r2 = router.write_pty_input(br, "127.0.0.1", "kore-term-1", b"b", 1)
    r3 = router.resize_pty(br, "127.0.0.1", "kore-term-1", 100, 30)
    r4 = router.read_pty(br, "127.0.0.1", "kore-term-1", lines=10)
    assert r1 and r1["ok"] and r2 and r2["ok"] and r3 and r3["ok"] and r4 and r4["text"] == "ok"
    # pty_list called ONLY ONCE across 4 operations thanks to route cache!
    assert calls.count("pty_list") == 1
    router.forget("127.0.0.1", "kore-term-1")
    assert router.cache.get("127.0.0.1", "kore-term-1") is None
