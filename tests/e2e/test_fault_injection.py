#!/usr/bin/env python3
"""L4: break the things that actually broke in production, and assert the board degrades
instead of hanging. Each test names the incident it reproduces (see docs/LESSONS.md)."""

import os
import signal
import subprocess
import time

import pytest

from sandbox import PREFIX, WS, board

NODE = "127.0.0.1"


def roster(b, timeout=20):
    """force=1 skips koreops' 20s roster cache, so every call really reaches the engine
    (and therefore the registry file). Without it these tests only hit the cache."""
    t0 = time.monotonic()
    s, d = b.get("/api/kore/roster?force=1", timeout=timeout)
    return s, d, time.monotonic() - t0


def test_roster_survives_a_hung_state_mount():
    """LESSON nfs-hot-read: sessions.json on a stalled mount must not stall roster polls.
    A FIFO with no writer makes open() block forever — the same signature as a dead GPFS."""
    with board() as b:
        b.new_session("alive", cmd="cat")
        reg = os.path.join(b.env["KORE_STATE_HOME"], "sessions.json")
        # A registry that really exists and is really read (a bare tmux session is not
        # registered, so without this the FIFO below would never be opened and the test
        # would pass against the buggy code too).
        with open(reg, "w") as f:
            f.write('{"%salive": {"node_ip": "%s", "cwd": "/", "role": "r1"}}' % (PREFIX, NODE))
        s, d, _ = roster(b)
        row = [x for x in d["sessions"] if x["name"] == PREFIX + "alive"]
        assert s == 200 and row and row[0]["role"] == "r1", "registry was not read"
        os.remove(reg)
        os.mkfifo(reg)                                   # every open() on it now blocks
        try:
            time.sleep(2.5)                              # let the registry copy go stale
            for _ in range(5):
                s, d, took = roster(b, timeout=8)
                assert s == 200 and d["ok"], d
                assert took < 4.0, f"roster blocked {took:.1f}s on a hung registry"
                assert any(x["name"] == PREFIX + "alive" for x in d["sessions"])
                time.sleep(0.7)
        finally:
            # release any parked reader so teardown cannot hang
            try:
                fd = os.open(reg, os.O_WRONLY | os.O_NONBLOCK)
                os.close(fd)
            except OSError:
                pass


def test_read_agent_is_replaced_after_it_wedges():
    """LESSON read-agent-wedge: a SIGSTOPped read agent trips the watchdog; the board
    stays up and answers again once it is replaced."""
    with board() as b:
        b.new_session("a1", cmd="cat")
        assert roster(b)[0] == 200
        out = subprocess.run(["pgrep", "-f", "koreops.py read-agent"], capture_output=True, text=True)
        pids = [int(x) for x in out.stdout.split()
                if b.tmp in open(f"/proc/{x}/environ", "rb").read().decode("utf-8", "replace")]
        assert pids, "no sandbox read-agent found"
        for p in pids:
            os.kill(p, signal.SIGSTOP)
        try:
            ok = False
            end = time.time() + 90
            while time.time() < end:
                try:
                    s, d = b.get("/api/kore/roster", timeout=30)
                    if s == 200 and d.get("ok") and any(
                            x["name"] == PREFIX + "a1" for x in d["sessions"]):
                        ok = True
                        break
                except Exception:       # noqa: BLE001 - a slow/failed poll while it is replaced
                    pass
                time.sleep(1)
            assert ok, "roster never recovered after the read agent wedged"
            assert b.get("/api/health", auth=False)[0] == 200
        finally:
            for p in pids:
                try:
                    os.kill(p, signal.SIGCONT)
                    os.kill(p, signal.SIGKILL)
                except OSError:
                    pass


def test_killed_tap_is_reported_and_logged_with_a_reason():
    """LESSON tap-silent-exit: when a tap dies on its own the browser gets an `err` frame
    AND the server log says why (so 'terminals keep disconnecting' is diagnosable)."""
    with board() as b:
        b.new_session("t1", cmd="cat")
        ws = WS(b)
        ws.send_json({"t": "sub", "id": "k1", "node_ip": NODE, "name": PREFIX + "t1"})
        # wait for THIS sub's hello: the connection-level mux hello (no id) arrives first
        ws.collect(lambda fr: any(f.get("t") == "hello" and f.get("id") == "k1" for f in fr), 15)

        def _taps():
            out = subprocess.run(["pgrep", "-f", "koreops.py tap"], capture_output=True, text=True)
            pids = []
            for x in out.stdout.split():
                try:
                    with open(f"/proc/{x}/environ", "rb") as fh:
                        if b.tmp in fh.read().decode("utf-8", "replace"):
                            pids.append(int(x))
                except OSError:
                    pass
            return pids
        victims = b.wait_for(_taps, timeout=10, what="sandbox tap child")
        for p in victims:
            os.kill(p, signal.SIGKILL)
        got = ws.collect(lambda fr: any(f.get("t") in ("err", "end") for f in fr), 15)
        assert any(f.get("t") in ("err", "end") for f in got), got
        b.wait_for(lambda: "tap ended" in b.log(), timeout=10, what="'tap ended' in the server log")
        ws.close()


def test_killing_the_tmux_session_ends_the_stream_cleanly():
    with board() as b:
        b.new_session("gone", cmd="cat")
        ws = WS(b)
        ws.send_json({"t": "sub", "id": "g1", "node_ip": NODE, "name": PREFIX + "gone"})
        ws.collect(lambda fr: any(f.get("t") == "hello" for f in fr), 15)
        b.tmux("kill-session", "-t", PREFIX + "gone")
        got = ws.collect(lambda fr: any(f.get("t") in ("err", "end") for f in fr), 15)
        assert any(f.get("t") in ("err", "end") for f in got), got
        assert b.get("/api/health", auth=False)[0] == 200
        ws.close()


def test_many_subscriptions_are_capped_not_unbounded():
    """The board must refuse past tap_max_streams instead of spawning children forever."""
    # 497ed48 raised the default cap to 32; pin it below the 12 subs opened here.
    with board(extra_env={"WB_MAX_STREAMS": "8"}) as b:
        for i in range(12):
            b.new_session(f"c{i}", cmd="cat")
        ws = WS(b)
        for i in range(12):
            ws.send_json({"t": "sub", "id": f"c{i}", "node_ip": NODE, "name": f"{PREFIX}c{i}"})
        got = ws.collect(lambda fr: sum(1 for f in fr if f.get("t") == "err") >= 1, 20)
        errs = [f for f in got if f.get("t") == "err"]
        assert errs and "too many" in errs[0]["error"], got
        ws.close()


def test_board_restart_preserves_sessions_and_token():
    with board() as b:
        b.new_session("keep", cmd="cat")
        tok = b.token
        r = subprocess.run(["python3", os.path.join(os.path.dirname(__file__), "..", "..", "kore"),
                            "server", "--restart"], env=b.env, capture_output=True, text=True, timeout=60)
        assert r.returncode == 0, r.stderr
        b.wait_for(lambda: b.get("/api/health", auth=False)[0] == 200, 20, what="board back")
        assert open(os.path.join(b.env["KORE_STATE_HOME"], "wb.token")).read().strip() == tok
        s, d, _ = roster(b)
        assert s == 200 and any(x["name"] == PREFIX + "keep" for x in d["sessions"])


def test_closing_a_window_in_ANOTHER_session_does_not_end_this_tap():
    """LESSON tap-false-exit: tmux sends %unlinked-window-close to every control client when
    a window that is not linked to its session closes anywhere on the server. The tap read
    that as 'my session is gone', so terminals reattached every time some other session
    closed a window — the 'keeps disconnecting' report."""
    with board() as b:
        b.new_session("watched", cmd="cat")
        b.new_session("other", cmd="cat")
        assert b.tmux("new-window", "-t", PREFIX + "other", "cat").returncode == 0
        ws = WS(b)
        ws.send_json({"t": "sub", "id": "w1", "node_ip": NODE, "name": PREFIX + "watched"})
        assert ws.collect(lambda fr: any(f.get("t") == "hello" for f in fr), 15)
        for _ in range(3):                                   # churn windows elsewhere
            b.tmux("new-window", "-t", PREFIX + "other", "cat")
            time.sleep(0.4)
            b.tmux("kill-window", "-t", PREFIX + "other:{end}")
            time.sleep(0.4)
        got = ws.collect(lambda fr: any(f.get("t") in ("err", "end") for f in fr), 4)
        assert not [f for f in got if f.get("t") in ("err", "end")], \
            f"tap was ended by an unrelated session's window closing: {got}"
        assert "tap ended" not in b.log()
        # and it still streams
        b.post("/api/kore/input", {"node_ip": NODE, "name": "watched", "hex": "71 71 0d",
                                   "confirm": f"input:{NODE}:{PREFIX}watched", "echo": False})
        got = ws.collect(lambda fr: b"qq" in b"".join(
            __import__("base64").b64decode(f.get("b64", "")) for f in fr if f.get("t") == "out"), 10)
        assert any(f.get("t") == "out" for f in got)
        ws.close()


def test_killing_the_watched_session_itself_still_ends_the_tap():
    with board() as b:
        b.new_session("victim", cmd="cat")
        ws = WS(b)
        ws.send_json({"t": "sub", "id": "v1", "node_ip": NODE, "name": PREFIX + "victim"})
        ws.collect(lambda fr: any(f.get("t") == "hello" for f in fr), 15)
        b.tmux("kill-session", "-t", PREFIX + "victim")
        got = ws.collect(lambda fr: any(f.get("t") in ("err", "end") for f in fr), 15)
        assert any(f.get("t") in ("err", "end") for f in got), got
        ws.close()
