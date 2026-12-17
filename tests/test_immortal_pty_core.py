"""Slice-2 tests: Immortal PtyDaemon Core (shim recovery, kill -9 chaos, reload, dormant+wake).

All tests run in strictly isolated short temp dirs under /tmp and clean up every
spawned daemon, shim, and child process in tearDown. Never touches /tmp/kore-0.
"""
from __future__ import annotations

import base64
import os
import re
import shutil
import signal
import socket
import sys
import tempfile
import threading
import time
import unittest

_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
_SRC = os.path.join(_ROOT, "src")
if _SRC not in sys.path:
    sys.path.insert(0, _SRC)

from kore.backends.base import SessionSpec
from kore.backends.native_pty import (
    CLIENT_BACKPRESSURE_WATERMARK,
    NativePtyBackend,
    NativePtyClient,
    NativePtyTap,
    PtyDaemon,
    _ClientConn,
    _PtySession,
    _probe_existing_daemon,
    in_process_tap,
    is_daemon_reloading,
)
from kore.backends.shim_client import (
    ShimTransport,
    attach_shim,
    discover_live_shims,
    kill_shim_socket,
    spawn_shim,
)


def _pid_alive(pid: int) -> bool:
    if pid <= 1:
        return False
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    try:
        with open(f"/proc/{pid}/stat", encoding="utf-8") as fh:
            parts = fh.read().rsplit(")", 1)[-1].split()
        if parts and parts[0] == "Z":
            return False
    except OSError:
        pass
    return True


def _kill_pid_force(pid: int) -> None:
    if pid <= 1:
        return
    for sig in (signal.SIGTERM, signal.SIGKILL):
        if not _pid_alive(pid):
            return
        try:
            os.kill(pid, sig)
        except OSError:
            return
        dl = time.monotonic() + 1.0
        while _pid_alive(pid) and time.monotonic() < dl:
            time.sleep(0.02)


class TestImmortalPtyCore(unittest.TestCase):
    def setUp(self) -> None:
        # Short local SSD temp dir so shim sockets stay <= 104 bytes inside rdir/pty/s/
        self._td = tempfile.mkdtemp(prefix="ki-", dir="/tmp")
        self.rdir = os.path.join(self._td, "r")
        self.sdir = os.path.join(self._td, "s")
        os.makedirs(self.rdir, mode=0o700, exist_ok=True)
        os.makedirs(self.sdir, mode=0o700, exist_ok=True)
        self._prev_shim_env = os.environ.get("KORE_PTY_SHIM")
        os.environ["KORE_PTY_SHIM"] = "1"
        self._tracked_pids: set[int] = set()
        self.client = NativePtyClient(
            runtime_dir=self.rdir,
            state_dir=self.sdir,
            node_ip="127.0.0.1",
            daemon_timeout=15.0,
        )
        self.backend = NativePtyBackend(client=self.client)

    def tearDown(self) -> None:
        # 1. Cleanly shut down active daemon & kill all sessions
        dpid = 0
        try:
            p = self.client.ping(timeout=0.6)
            if p.get("ok"):
                dpid = int(p.get("pid") or 0)
        except Exception:  # noqa: BLE001
            pass
        try:
            self.client.shutdown(kill_sessions=True)
        except Exception:  # noqa: BLE001
            pass
        if dpid > 1:
            dl = time.monotonic() + 2.0
            while _pid_alive(dpid) and time.monotonic() < dl:
                time.sleep(0.03)
            if _pid_alive(dpid):
                _kill_pid_force(dpid)

        # 2. Kill any leftover shims in our isolated shims_dir
        shims_dir = os.path.join(self.client.runtime_dir, "s")
        for info in discover_live_shims(shims_dir, cleanup_stale=True):
            sp = info.get("sock_path")
            if sp:
                kill_shim_socket(sp, grace_ms=100, timeout=0.5)
            for key in ("child_pid", "shim_pid"):
                pid = int(info.get(key) or 0)
                if pid > 1:
                    self._tracked_pids.add(pid)

        # 3. Force-kill any tracked pids that might still be alive
        for pid in list(self._tracked_pids):
            if _pid_alive(pid):
                _kill_pid_force(pid)

        if self._prev_shim_env is None:
            os.environ.pop("KORE_PTY_SHIM", None)
        else:
            os.environ["KORE_PTY_SHIM"] = self._prev_shim_env

        shutil.rmtree(self._td, ignore_errors=True)

    def _wait_snapshot_contains(
        self, name: str, needle: str, *, timeout: float = 8.0
    ) -> dict:
        dl = time.monotonic() + timeout
        last_snap: dict = {}
        while time.monotonic() < dl:
            snap = self.client.snapshot(name, include_scrollback=True, compress=False)
            last_snap = snap
            if snap.get("ok"):
                combined = (snap.get("scrollback") or "") + "\n" + (snap.get("viewport") or "")
                if needle in combined:
                    return snap
            time.sleep(0.05)
        self.fail(
            f"snapshot for {name!r} did not contain {needle!r} within {timeout}s; "
            f"last_snap_ok={last_snap.get('ok')} tail={((last_snap.get('viewport') or '')[-300:])!r}"
        )

    # ------------------------------------------------------------------ Test 1: kill -9 chaos

    def test_1_sigkill_daemon_chaos_zero_byte_loss_and_child_preserved(self) -> None:
        meta = self.backend.create(
            SessionSpec(
                name="chaos1",
                cwd=self._td,
                provider="shell",
                runtime="native-pty",
                cols=100,
                rows=24,
                command=["/bin/bash", "--noprofile", "--norc"],
            )
        )
        assert meta.pid is not None
        child_pid = int(meta.pid)
        self._tracked_pids.add(child_pid)

        info0 = self.client.info("kore-chaos1")
        assert info0 is not None
        self.assertGreater(int(info0.get("shim_pid") or 0), 1)
        self._tracked_pids.add(int(info0["shim_pid"]))

        ping0 = self.client.ping()
        self.assertTrue(ping0["ok"])
        old_daemon_pid = int(ping0["pid"])
        self._tracked_pids.add(old_daemon_pid)

        # 1. Emit 80 pre-crash lines (forces scrollback > 24 rows) and flush VtStore checkpoint
        self.backend.write_atomic(
            "kore-chaos1",
            b"for i in $(seq 1 80); do printf 'PRE_CRASH_%03d\\n' $i; done",
            submit=True,
        )
        snap_pre = self._wait_snapshot_contains("kore-chaos1", "PRE_CRASH_080", timeout=8.0)
        pre_seq = int(snap_pre["seq"])
        self.assertGreater(pre_seq, 0)
        self.assertTrue(self.client.flush_snapshot().get("ok"))

        # 2. Launch background loop emitting 150 lines while we SIGKILL PtyDaemon!
        self.backend.write_atomic(
            "kore-chaos1",
            b"(sleep 0.25; for i in $(seq 1 150); do printf 'DURING_CRASH_%03d\\n' $i; done) &",
            submit=True,
        )
        time.sleep(0.08)

        # Brutal kill -9 on PtyDaemon!
        os.kill(old_daemon_pid, signal.SIGKILL)
        dl = time.monotonic() + 3.0
        while _pid_alive(old_daemon_pid) and time.monotonic() < dl:
            time.sleep(0.02)
        self.assertFalse(_pid_alive(old_daemon_pid))

        # Let background loop emit all 150 lines into detached kore-pty-shim while daemon is DEAD!
        time.sleep(0.8)
        self.assertTrue(_pid_alive(child_pid), "Child shell died when PtyDaemon was SIGKILLed!")

        # 3. Start a brand-new PtyDaemon on the exact same runtime_dir -> auto-recovers live shim
        ping1 = self.client.ensure_daemon()
        self.assertTrue(ping1["ok"])
        new_daemon_pid = int(ping1["pid"])
        self._tracked_pids.add(new_daemon_pid)
        self.assertNotEqual(new_daemon_pid, old_daemon_pid)

        info1 = self.client.info("kore-chaos1")
        self.assertIsNotNone(info1)
        assert info1 is not None
        self.assertEqual(info1["status"], "running")
        self.assertFalse(info1["dormant"])
        self.assertEqual(int(info1["pid"]), child_pid)

        # 4. Assert ALL 80 pre-crash + ALL 150 during-crash lines are present & seq is monotonic!
        snap_post = self._wait_snapshot_contains("kore-chaos1", "DURING_CRASH_150", timeout=8.0)
        combined = (snap_post.get("scrollback") or "") + "\n" + (snap_post.get("viewport") or "")
        for i in range(1, 81):
            self.assertIn(f"PRE_CRASH_{i:03d}", combined, f"Missing PRE_CRASH_{i:03d}")
        for i in range(1, 151):
            self.assertIn(f"DURING_CRASH_{i:03d}", combined, f"Missing DURING_CRASH_{i:03d}")
        self.assertGreater(int(snap_post["seq"]), pre_seq)

        # 5. Post-recovery interactive command works on the SAME child shell PID!
        self.backend.write_atomic("kore-chaos1", b"echo POST_RECOVERY_PID=$$", submit=True)
        snap_live = self._wait_snapshot_contains(
            "kore-chaos1", f"POST_RECOVERY_PID={child_pid}", timeout=5.0
        )
        self.assertGreater(int(snap_live["seq"]), int(snap_post["seq"]))

    # ------------------------------------------------------------------ Test 2: hot reload

    def test_2_reload_hot_upgrade_preserves_child_scrollback_and_live_tap(self) -> None:
        meta = self.backend.create(
            SessionSpec(
                name="reload1",
                cwd=self._td,
                provider="shell",
                runtime="native-pty",
                cols=100,
                rows=24,
                command=["/bin/bash", "--noprofile", "--norc"],
            )
        )
        assert meta.pid is not None
        child_pid = int(meta.pid)
        self._tracked_pids.add(child_pid)
        info0 = self.client.info("kore-reload1")
        assert info0 is not None
        self._tracked_pids.add(int(info0.get("shim_pid") or 0))

        # Emit 50 lines of scrollback before reload
        self.backend.write_atomic(
            "kore-reload1",
            b"for i in $(seq 1 50); do printf 'BEFORE_RELOAD_%03d\\n' $i; done",
            submit=True,
        )
        self._wait_snapshot_contains("kore-reload1", "BEFORE_RELOAD_050", timeout=6.0)

        # Attach live NativePtyTap BEFORE reload
        seen_events: list[dict] = []
        tap = in_process_tap(
            "kore-reload1",
            since_seq=0,
            client=self.client,
            on_event=lambda ev: seen_events.append(ev),
        )
        try:
            start_res = tap.start()
            self.assertTrue(start_res["ok"])
            self.assertEqual(start_res["dead"], "")

            # Confirm tap receives live output pre-reload
            self.backend.write_atomic("kore-reload1", b"echo TAP_PRE_''RELOAD", submit=True)
            pre_buf = bytearray()
            dl = time.monotonic() + 4.0
            while b"TAP_PRE_RELOAD" not in pre_buf and time.monotonic() < dl:
                got = tap.pull(0.25)
                pre_buf += got["bytes"]
            self.assertIn(b"TAP_PRE_RELOAD", pre_buf)

            # Trigger hot reload!
            rel = self.client.reload(timeout=10.0)
            self.assertTrue(rel.get("ok"), rel)
            old_pid = int(rel["old_pid"])
            new_pid = int(rel["new_pid"])
            self._tracked_pids.add(new_pid)
            self.assertGreater(old_pid, 0)
            self.assertGreater(new_pid, 0)
            self.assertNotEqual(new_pid, old_pid)
            self.assertFalse(is_daemon_reloading(self.rdir))

            # Child PID and full scrollback MUST be preserved!
            info1 = self.client.info("kore-reload1")
            self.assertIsNotNone(info1)
            assert info1 is not None
            self.assertEqual(int(info1["pid"]), child_pid)
            self.assertTrue(_pid_alive(child_pid))

            snap1 = self.client.snapshot("kore-reload1", include_scrollback=True, compress=False)
            self.assertTrue(snap1["ok"])
            comb = (snap1.get("scrollback") or "") + "\n" + (snap1.get("viewport") or "")
            self.assertIn("BEFORE_RELOAD_001", comb)
            self.assertIn("BEFORE_RELOAD_050", comb)

            # Give tap a brief moment to finish reconnecting to new_pid, then emit post-reload output!
            time.sleep(0.25)
            self.backend.write_atomic("kore-reload1", b"echo TAP_POST_''RELOAD_LIVE", submit=True)
            post_buf = bytearray()
            dl2 = time.monotonic() + 6.0
            while b"TAP_POST_RELOAD_LIVE" not in post_buf and time.monotonic() < dl2:
                got = tap.pull(0.3)
                post_buf += got["bytes"]
                if got["dead"]:
                    break
            self.assertEqual(tap.dead, "", f"Tap died across reload! dead={tap.dead!r}")
            self.assertIn(b"TAP_POST_RELOAD_LIVE", post_buf)
        finally:
            tap.close()

    # ------------------------------------------------------------------ Test 3: host-reboot dormant + wake

    def test_3_host_reboot_dormant_and_non_destructive_wake(self) -> None:
        meta = self.backend.create(
            SessionSpec(
                name="reboot1",
                cwd=self._td,
                provider="shell",
                runtime="native-pty",
                cols=100,
                rows=24,
                command=["/bin/bash", "--noprofile", "--norc"],
            )
        )
        assert meta.pid is not None
        child_pid = int(meta.pid)
        self._tracked_pids.add(child_pid)
        info0 = self.client.info("kore-reboot1")
        assert info0 is not None
        shim_pid = int(info0.get("shim_pid") or 0)
        shim_sock = str(info0.get("shim_sock") or "")
        self._tracked_pids.add(shim_pid)

        # 1. Emit 60 scrollback lines + bind provider session metadata
        self.backend.write_atomic(
            "kore-reboot1",
            b"for i in $(seq 1 60); do printf 'DORMANT_HIST_%03d\\n' $i; done",
            submit=True,
        )
        snap0 = self._wait_snapshot_contains("kore-reboot1", "DORMANT_HIST_060", timeout=6.0)
        seq0 = int(snap0["seq"])

        upd = self.client.update_binding(
            "kore-reboot1",
            detected_provider="claude",
            bound_session_id="sess-xyz",
            bound_transcript_path="/tmp/claude-sess-xyz.jsonl",
            binding_confidence="hook",
            first_prompt="fix the parser",
            generated_title="Fix the parser",
            title_source="first_prompt",
        )
        self.assertTrue(upd.get("ok"), upd)
        self.assertTrue(self.client.flush_snapshot().get("ok"))

        # 2. Simulate host reboot: detach daemon & kill shim+child (VtStore checkpoint survives!)
        self.assertTrue(self.client.shutdown(kill_sessions=False))
        dl = time.monotonic() + 3.0
        while self.client.is_running() and time.monotonic() < dl:
            time.sleep(0.03)
        if shim_sock:
            kill_shim_socket(shim_sock, grace_ms=100, timeout=0.5)
        _kill_pid_force(child_pid)
        _kill_pid_force(shim_pid)
        dl_sh = time.monotonic() + 3.0
        shims_dir = os.path.join(self.client.runtime_dir, "s")
        while discover_live_shims(shims_dir, cleanup_stale=True) and time.monotonic() < dl_sh:
            time.sleep(0.05)

        # 3. Start fresh PtyDaemon -> session MUST materialize as "dormant" with full scrollback!
        ping1 = self.client.ensure_daemon()
        self.assertTrue(ping1["ok"])
        self._tracked_pids.add(int(ping1["pid"]))

        info_d = self.client.info("kore-reboot1")
        self.assertIsNotNone(info_d)
        assert info_d is not None
        self.assertEqual(info_d["status"], "dormant")
        self.assertTrue(info_d["dormant"])
        self.assertEqual(int(info_d["pid"]), 0)
        self.assertEqual(info_d["detected_provider"], "claude")
        self.assertEqual(info_d["bound_session_id"], "sess-xyz")
        self.assertEqual(info_d["bound_transcript_path"], "/tmp/claude-sess-xyz.jsonl")
        self.assertEqual(info_d["first_prompt"], "fix the parser")
        self.assertEqual(info_d["generated_title"], "Fix the parser")
        self.assertTrue(info_d["resume_capable"])

        listed = self.client.list_sessions()
        self.assertEqual([s["name"] for s in listed], ["kore-reboot1"])
        self.assertEqual(listed[0]["status"], "dormant")

        # Snapshot returns ALL 60 scrollback lines while dormant!
        snap_d = self.client.snapshot("kore-reboot1", include_scrollback=True, compress=False)
        self.assertTrue(snap_d["ok"])
        self.assertTrue(snap_d["dormant"])
        self.assertEqual(snap_d["status"], "dormant")
        comb_d = (snap_d.get("scrollback") or "") + "\n" + (snap_d.get("viewport") or "")
        for i in range(1, 61):
            self.assertIn(f"DORMANT_HIST_{i:03d}", comb_d)
        self.assertGreater(int(snap_d["seq"]), seq0)

        # Write without auto_wake returns structured session_dormant error
        raw_w = self.client._raw_rpc(
            {
                "op": "write",
                "name": "kore-reboot1",
                "data_b64": base64.b64encode(b"echo nope\n").decode("ascii"),
            }
        )
        self.assertFalse(raw_w["ok"])
        self.assertEqual(raw_w.get("error"), "session_dormant")
        self.assertTrue(raw_w.get("dormant"))

        # 4. Attach tap while dormant -> receives session_dormant and stays OPEN!
        dormant_ev = threading.Event()
        woken_ev = threading.Event()
        tap_events: list[dict] = []

        def _on_ev(ev: dict) -> None:
            tap_events.append(ev)
            if ev.get("type") == "session_dormant":
                dormant_ev.set()
            elif ev.get("type") == "session_woken":
                woken_ev.set()

        tap = in_process_tap(
            "kore-reboot1",
            since_seq=int(snap_d["seq"]),
            client=self.client,
            on_event=_on_ev,
        )
        try:
            st = tap.start()
            self.assertTrue(st["ok"])
            self.assertEqual(st["dead"], "")
            self.assertTrue(st["dormant"])
            self.assertTrue(dormant_ev.wait(timeout=3.0), f"Did not get session_dormant: {tap_events}")
            self.assertEqual(tap.dead, "")

            # 5. Wake session -> transitions to running, preserves ALL 60 lines above divider, emits session_woken!
            w_res = self.client.wake(
                "kore-reboot1",
                command=["/bin/bash", "--noprofile", "--norc"],
            )
            self.assertTrue(w_res.get("ok"), w_res)
            self.assertTrue(w_res.get("woken"))
            new_child_pid = int(w_res["pid"])
            self.assertGreater(new_child_pid, 1)
            self._tracked_pids.add(new_child_pid)

            self.assertTrue(woken_ev.wait(timeout=3.0), f"Did not get session_woken: {tap_events}")
            self.assertFalse(tap.dormant)
            self.assertEqual(tap.dead, "")

            # Write a command to the newly woken live shell and verify tap receives it
            self.backend.write_atomic("kore-reboot1", b"echo WOKEN_LIVE_''OK", submit=True)
            live_buf = bytearray()
            dl_w = time.monotonic() + 5.0
            while b"WOKEN_LIVE_OK" not in live_buf and time.monotonic() < dl_w:
                got = tap.pull(0.25)
                live_buf += got["bytes"]
            self.assertIn(b"session resumed (claude)", live_buf)
            self.assertIn(b"WOKEN_LIVE_OK", live_buf)

            # Final snapshot MUST contain all 60 pre-reboot scrollback lines ABOVE divider AND live output below!
            snap_w = self._wait_snapshot_contains("kore-reboot1", "WOKEN_LIVE_OK", timeout=5.0)
            self.assertFalse(snap_w["dormant"])
            self.assertEqual(snap_w["status"], "running")
            comb_w = (snap_w.get("scrollback") or "") + "\n" + (snap_w.get("viewport") or "")
            for i in range(1, 61):
                self.assertIn(f"DORMANT_HIST_{i:03d}", comb_w)
            idx_hist = comb_w.index("DORMANT_HIST_060")
            idx_div = comb_w.index("session resumed (claude)")
            idx_live = comb_w.index("WOKEN_LIVE_OK")
            self.assertLess(idx_hist, idx_div)
            self.assertLess(idx_div, idx_live)
            self.assertGreater(int(snap_w["seq"]), int(snap_d["seq"]))
        finally:
            tap.close()

    # ------------------------------------------------------------------ Test 4: SIGTERM safety, inode guard & provider resume argv

    def test_4_sigterm_detaches_safely_and_inode_guard_and_resume_argv(self) -> None:
        meta = self.backend.create(
            SessionSpec(
                name="term1",
                cwd=self._td,
                provider="shell",
                runtime="native-pty",
                command=["/bin/bash", "--noprofile", "--norc"],
            )
        )
        assert meta.pid is not None
        child_pid = int(meta.pid)
        self._tracked_pids.add(child_pid)
        info0 = self.client.info("kore-term1")
        assert info0 is not None
        self._tracked_pids.add(int(info0.get("shim_pid") or 0))
        old_dpid = int(self.client.ping()["pid"])

        # Send SIGTERM to PtyDaemon -> MUST detach shims WITHOUT killing child!
        os.kill(old_dpid, signal.SIGTERM)
        dl = time.monotonic() + 4.0
        while _pid_alive(old_dpid) and time.monotonic() < dl:
            time.sleep(0.03)
        self.assertFalse(_pid_alive(old_dpid))
        self.assertTrue(_pid_alive(child_pid), "SIGTERM killed shim-backed child session!")

        # Restart daemon -> recovers live session with identical child PID
        ping1 = self.client.ensure_daemon()
        self.assertTrue(ping1["ok"])
        self._tracked_pids.add(int(ping1["pid"]))
        info1 = self.client.info("kore-term1")
        self.assertIsNotNone(info1)
        assert info1 is not None
        self.assertEqual(int(info1["pid"]), child_pid)
        self.assertEqual(info1["status"], "running")

        # Verify ProviderDriver.build_resume_argv() integration inside _resolve_wake_argv
        fake_bin_dir = os.path.join(self._td, "fakebin")
        os.makedirs(fake_bin_dir, mode=0o700, exist_ok=True)
        fake_claude = os.path.join(fake_bin_dir, "claude")
        with open(fake_claude, "w", encoding="utf-8") as fh:
            fh.write("#!/bin/sh\necho FAKE_CLAUDE\n")
        os.chmod(fake_claude, 0o755)

        d_unit = PtyDaemon(runtime_dir=os.path.join(self._td, "u_rt"), state_dir=os.path.join(self._td, "u_st"))
        try:
            d_unit._ensure_state_loaded()
            from kore.backends.native_pty import _PtySession

            dorm_s = _PtySession(
                name="kore-cl1",
                entity_id="session:test",
                block_id="block:test",
                block_type="terminal",
                provider="claude",
                cwd=self._td,
                resolved_cwd=self._td,
                cols=80,
                rows=24,
                pixel_w=0,
                pixel_h=0,
                role="",
                default_view="terminal",
                node_ip="127.0.0.1",
                command=[],
                transport=None,
                status="dormant",
                detected_provider="claude",
                provider_session_id="sess-resume-42",
                ring_max_bytes=65536,
                resize_lease_ttl=30.0,
                osc7577_token="tok",
            )
            argv, label, resumed_prov = d_unit._resolve_wake_argv(
                dorm_s, {}, {"PATH": fake_bin_dir + ":" + os.environ.get("PATH", "")}
            )
            self.assertTrue(resumed_prov)
            self.assertEqual(label, "claude")
            self.assertEqual(os.path.basename(argv[0]), "claude")
            self.assertIn("--resume", argv)
            self.assertIn("sess-resume-42", argv)

            # Inode-checked socket unlink guard: replacing socket path with new inode prevents unlink!
            d_unit._acquire_daemon_lock()
            d_unit._bind_socket()
            orig_sock = d_unit.socket_path
            os.unlink(orig_sock)
            replacement_sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            try:
                replacement_sock.bind(orig_sock)
                new_ino = os.stat(orig_sock).st_ino
                self.assertNotEqual(new_ino, d_unit._bound_sock_ino)
                d_unit.cleanup()
                # Replacement socket MUST still exist untouched!
                self.assertTrue(os.path.exists(orig_sock))
                self.assertEqual(os.stat(orig_sock).st_ino, new_ino)
            finally:
                replacement_sock.close()
                try:
                    os.unlink(orig_sock)
                except OSError:
                    pass
        finally:
            try:
                d_unit.cleanup()
            except Exception:  # noqa: BLE001
                pass

    # ------------------------------------------------------------------ Test 5: P0-4 backpressure zero-drop

    def test_5_p0_4_backpressure_read_does_not_drop_trailing_chunks(self) -> None:
        d = PtyDaemon(
            runtime_dir=os.path.join(self._td, "bp_rt"),
            state_dir=os.path.join(self._td, "bp_st"),
            use_shim=False,
        )
        s_a, s_b = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            d._ensure_state_loaded()
            s_a.setblocking(False)
            conn = _ClientConn(s_a)
            conn.mode = "stream"
            conn.session_name = "kore-bp"
            # Pre-fill just below watermark so the 1st chunk trips sess.backpressured = True
            conn.out_buf += b"x" * (CLIENT_BACKPRESSURE_WATERMARK - 8)
            d._clients[conn.fd] = conn

            class _MultiChunkTransport:
                io_fd = 999
                pid = 12345
                pgid = 12345
                pid_start_ticks = 0
                shim_sock = ""
                shim_pid = 0
                byte_seq = 0

                def read_chunks(self, max_bytes: int = 262144):  # noqa: ARG002
                    return (
                        [
                            (10, b"BP_CHUNK_1\r\n"),
                            (20, b"BP_CHUNK_2\r\n"),
                            (30, b"BP_CHUNK_3\r\n"),
                        ],
                        False,
                        None,
                    )

                def detach(self) -> None:
                    pass

            sess = _PtySession(
                name="kore-bp",
                entity_id="session:bp",
                block_id="block:bp",
                block_type="terminal",
                provider="shell",
                cwd=self._td,
                resolved_cwd=self._td,
                cols=80,
                rows=24,
                pixel_w=0,
                pixel_h=0,
                role="",
                default_view="terminal",
                node_ip="127.0.0.1",
                command=["/bin/sh"],
                transport=_MultiChunkTransport(),  # type: ignore[arg-type]
                ring_max_bytes=65536,
                resize_lease_ttl=30.0,
                osc7577_token="tok",
            )
            sess.subscribers.append(conn)
            d._sessions[sess.name] = sess
            d._fd_to_session[999] = sess

            d._on_pty_readable(sess)

            self.assertTrue(sess.backpressured)
            vp_text = "\n".join(sess.vt.get_viewport_lines())
            ring_text = sess.ring.tail_text(lines=20)
            for marker in ("BP_CHUNK_1", "BP_CHUNK_2", "BP_CHUNK_3"):
                self.assertIn(marker, vp_text, f"VT dropped {marker} under backpressure!")
                self.assertIn(marker, ring_text, f"Ring dropped {marker} under backpressure!")
            self.assertEqual(sess.byte_seq, 30)
        finally:
            d._sessions.clear()
            d._clients.clear()
            try:
                s_a.close()
            except OSError:
                pass
            try:
                s_b.close()
            except OSError:
                pass
            d.cleanup()

    # ------------------------------------------------------------------ Test 6: P0-5 live shim disconnect auto-reattach

    def test_6_p0_5_live_shim_disconnect_auto_reattaches_and_reap_fallback(self) -> None:
        meta = self.backend.create(
            SessionSpec(
                name="reatt1",
                cwd=self._td,
                provider="shell",
                runtime="native-pty",
                cols=80,
                rows=24,
                command=["/bin/bash", "--noprofile", "--norc"],
            )
        )
        assert meta.pid is not None
        child_pid = int(meta.pid)
        self._tracked_pids.add(child_pid)

        info0 = self.client.info("kore-reatt1")
        assert info0 is not None
        shim_sock = str(info0.get("shim_sock") or "")
        shim_pid = int(info0.get("shim_pid") or 0)
        self._tracked_pids.add(shim_pid)
        self.assertTrue(shim_sock)

        self.backend.write_atomic("kore-reatt1", b"echo BEFORE_DROP_''OK", submit=True)
        self._wait_snapshot_contains("kore-reatt1", "BEFORE_DROP_OK", timeout=5.0)

        # Force-disconnect daemon's active shim socket by briefly attaching a second client
        # (single-client shim drops the previous socket while child remains alive).
        tmp_t, _rep, _ack = attach_shim(shim_sock, since_byte_seq=0, timeout=2.0)
        tmp_t.detach()

        # Give daemon selector loop a moment to detect EOF and auto-reattach to live shim
        time.sleep(0.25)

        info1 = self.client.info("kore-reatt1")
        self.assertIsNotNone(info1)
        assert info1 is not None
        self.assertEqual(info1["status"], "running")
        self.assertEqual(int(info1["pid"]), child_pid)

        # Live writes & reads MUST continue working without wedging!
        self.backend.write_atomic("kore-reatt1", b"echo AFTER_REATTACH_''ALIVE", submit=True)
        self._wait_snapshot_contains("kore-reatt1", "AFTER_REATTACH_ALIVE", timeout=5.0)

        # Also verify _reap_children fallback finalizes wedged shim session whose child died
        d_unit = PtyDaemon(
            runtime_dir=os.path.join(self._td, "reap_rt"),
            state_dir=os.path.join(self._td, "reap_st"),
            use_shim=False,
        )
        try:
            d_unit._ensure_state_loaded()
            wedged = _PtySession(
                name="kore-wedged",
                entity_id="session:w",
                block_id="block:w",
                block_type="terminal",
                provider="shell",
                cwd=self._td,
                resolved_cwd=self._td,
                cols=80,
                rows=24,
                pixel_w=0,
                pixel_h=0,
                role="",
                default_view="terminal",
                node_ip="127.0.0.1",
                command=["/bin/sh"],
                transport=None,
                master_fd=None,
                status="running",
                pid=99999999,
                shim_sock=os.path.join(self._td, "nonexistent.sock"),
                ring_max_bytes=65536,
                resize_lease_ttl=30.0,
                osc7577_token="tok",
            )
            d_unit._sessions[wedged.name] = wedged
            d_unit._reap_children()
            self.assertEqual(wedged.status, "exited")
            self.assertEqual(wedged.exit_code, -signal.SIGKILL)

            # Verify _on_pty_writable catches OSError from ShimTransport.flush_writes()
            s1, s2 = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
            try:
                st = ShimTransport(
                    s1,
                    sock_path=os.path.join(self._td, "dead_flush.sock"),
                    shim_pid=0,
                    child_pid=99999998,
                    pgid=99999998,
                    child_start_ticks=1,
                )
                st._out_buf += b"pending"

                def _boom() -> bool:
                    raise BrokenPipeError("shim pipe broken")

                st.flush_writes = _boom  # type: ignore[method-assign]
                w_sess = _PtySession(
                    name="kore-werr",
                    entity_id="session:we",
                    block_id="block:we",
                    block_type="terminal",
                    provider="shell",
                    cwd=self._td,
                    resolved_cwd=self._td,
                    cols=80,
                    rows=24,
                    pixel_w=0,
                    pixel_h=0,
                    role="",
                    default_view="terminal",
                    node_ip="127.0.0.1",
                    command=["/bin/sh"],
                    transport=st,
                    status="running",
                    ring_max_bytes=65536,
                    resize_lease_ttl=30.0,
                    osc7577_token="tok",
                )
                d_unit._sessions[w_sess.name] = w_sess
                d_unit._on_pty_writable(w_sess)
                self.assertEqual(w_sess.status, "exited")
            finally:
                s2.close()
        finally:
            d_unit.cleanup()

    # ------------------------------------------------------------------ Test 7: P1-10, P1-11, P1-5, P2-2

    def test_7_dormant_read_newlines_wake_string_cmd_binding_guard_and_snapshot_meta(self) -> None:
        meta = self.backend.create(
            SessionSpec(
                name="meta1",
                cwd=self._td,
                provider="shell",
                runtime="native-pty",
                cols=80,
                rows=24,
                command=["/bin/bash", "--noprofile", "--norc"],
            )
        )
        assert meta.pid is not None
        child_pid = int(meta.pid)
        self._tracked_pids.add(child_pid)
        info0 = self.client.info("kore-meta1")
        assert info0 is not None
        shim_pid = int(info0.get("shim_pid") or 0)
        shim_sock = str(info0.get("shim_sock") or "")
        self._tracked_pids.add(shim_pid)

        # 1. Emit 4 distinct lines into VT (quote-split so echo never matches before execution)
        self.backend.write_atomic(
            "kore-meta1",
            b"printf 'READ_LINE_''1\\nREAD_LINE_''2\\nREAD_LINE_''3\\nREAD_LINE_''4\\n'",
            submit=True,
        )
        self._wait_snapshot_contains("kore-meta1", "READ_LINE_4", timeout=5.0)

        # 2. Security P1-5: _update_binding sets fields and NEVER overwrites with empty strings
        upd1 = self.client.update_binding(
            "kore-meta1",
            detected_provider="codex",
            bound_session_id="codex-sid-77",
            bound_transcript_path="/tmp/codex-77.jsonl",
            binding_confidence="hook",
            first_prompt="refactor parser",
            generated_title="Refactor parser",
            title_source="first_prompt",
            resume_binary="/usr/local/bin/codex",
            resume_argv=["codex", "resume", "codex-sid-77"],
        )
        self.assertTrue(upd1.get("ok"), upd1)

        # Attempt empty overwrite
        upd2 = self.client.update_binding(
            "kore-meta1",
            detected_provider="",
            bound_session_id="",
            bound_transcript_path="",
            binding_confidence="",
            first_prompt="",
            generated_title="",
            title_source="",
            resume_binary="",
            resume_argv=[],
        )
        self.assertTrue(upd2.get("ok"), upd2)
        sess_after = upd2["session"]
        self.assertEqual(sess_after["detected_provider"], "codex")
        self.assertEqual(sess_after["bound_session_id"], "codex-sid-77")
        self.assertEqual(sess_after["bound_transcript_path"], "/tmp/codex-77.jsonl")
        self.assertEqual(sess_after["binding_confidence"], "hook")
        self.assertEqual(sess_after["first_prompt"], "refactor parser")
        self.assertEqual(sess_after["generated_title"], "Refactor parser")
        self.assertEqual(sess_after["title_source"], "first_prompt")
        self.assertEqual(sess_after["resume_binary"], "/usr/local/bin/codex")
        self.assertEqual(sess_after["resume_argv"], ["codex", "resume", "codex-sid-77"])

        # Snapshot includes provider / detected_provider / bound_session_id / cwd / dormant / status
        snap_live = self.client.snapshot("kore-meta1", include_scrollback=True, compress=False)
        self.assertTrue(snap_live["ok"])
        self.assertEqual(snap_live["provider"], "shell")
        self.assertEqual(snap_live["detected_provider"], "codex")
        self.assertEqual(snap_live["bound_session_id"], "codex-sid-77")
        self.assertTrue(snap_live["cwd"])
        self.assertFalse(snap_live["dormant"])
        self.assertEqual(snap_live["status"], "running")

        self.assertTrue(self.client.flush_snapshot().get("ok"))

        # 3. Reboot into dormant session (ring.raw_bytes == 0)
        self.assertTrue(self.client.shutdown(kill_sessions=False))
        dl = time.monotonic() + 3.0
        while self.client.is_running() and time.monotonic() < dl:
            time.sleep(0.03)
        if shim_sock:
            kill_shim_socket(shim_sock, grace_ms=100, timeout=0.5)
        _kill_pid_force(child_pid)
        _kill_pid_force(shim_pid)
        dl_sh = time.monotonic() + 3.0
        shims_dir = os.path.join(self.client.runtime_dir, "s")
        while discover_live_shims(shims_dir, cleanup_stale=True) and time.monotonic() < dl_sh:
            time.sleep(0.05)

        ping1 = self.client.ensure_daemon()
        self.assertTrue(ping1["ok"])
        self._tracked_pids.add(int(ping1["pid"]))

        # P1-11: op="read" on dormant session returns newline-separated lines (not concatenated)
        read_res = self.client.read_tail("kore-meta1", lines=30, ansi=False)
        self.assertTrue(read_res.get("ok"), read_res)
        self.assertTrue(read_res.get("dormant"))
        read_lines = [ln.strip() for ln in str(read_res.get("text") or "").splitlines()]
        for marker in ("READ_LINE_1", "READ_LINE_2", "READ_LINE_3", "READ_LINE_4"):
            self.assertIn(marker, read_lines, f"op='read' garbled lines: {read_res.get('text')!r}")

        # Snapshot while dormant also includes metadata
        snap_d = self.client.snapshot("kore-meta1", include_scrollback=True, compress=False)
        self.assertTrue(snap_d["dormant"])
        self.assertEqual(snap_d["status"], "dormant")
        self.assertEqual(snap_d["detected_provider"], "codex")
        self.assertEqual(snap_d["bound_session_id"], "codex-sid-77")

        # P1-10: NativePtyClient.wake(command="echo hi") parses string via shlex.split (NEVER list(str))
        captured_payloads: list[dict] = []
        fake_client = NativePtyClient(runtime_dir=self.rdir, auto_start=False)
        fake_client._rpc = lambda req, timeout=10.0: (captured_payloads.append(req) or {"ok": True})  # type: ignore[method-assign]
        fake_client.wake("kore-meta1", command="echo 'hi there'")
        self.assertEqual(captured_payloads[0]["command"], ["echo", "hi there"])

        # Live dormant wake with a string command works cleanly!
        w_res = self.client.wake("kore-meta1", command="/bin/bash --noprofile --norc")
        self.assertTrue(w_res.get("ok"), w_res)
        self.assertEqual(w_res.get("command"), ["/bin/bash", "--noprofile", "--norc"])
        self._tracked_pids.add(int(w_res["pid"]))

    # ------------------------------------------------------------------ Test 8: P2-2 alt-screen exit on wake

    def test_8_p2_2_alt_screen_dormant_wake_exits_alt_screen_before_divider(self) -> None:
        meta = self.backend.create(
            SessionSpec(
                name="alt1",
                cwd=self._td,
                provider="shell",
                runtime="native-pty",
                cols=80,
                rows=24,
                command=["/bin/bash", "--noprofile", "--norc"],
            )
        )
        assert meta.pid is not None
        child_pid = int(meta.pid)
        self._tracked_pids.add(child_pid)
        info0 = self.client.info("kore-alt1")
        assert info0 is not None
        shim_pid = int(info0.get("shim_pid") or 0)
        shim_sock = str(info0.get("shim_sock") or "")
        self._tracked_pids.add(shim_pid)

        # Print primary screen line, then enter alt-screen + mouse + kitty kb modes
        # (quote-split ALT_TUI_BODY so echo never matches before printf executes)
        self.backend.write_atomic(
            "kore-alt1",
            b"printf 'PRIMARY_BEFORE_''ALT\\n'; printf '\\033[?1049h\\033[?1000h\\033[?1006h\\033[>1uALT_TUI_''BODY'",
            submit=True,
        )
        snap_alt = self._wait_snapshot_contains("kore-alt1", "ALT_TUI_BODY", timeout=5.0)
        self.assertTrue(snap_alt["alt_screen"])
        self.assertTrue(snap_alt["mouse_any"])
        self.assertTrue(snap_alt["mouse_sgr"])
        self.assertGreater(int(snap_alt["kitty_kb_flags"]), 0)
        self.assertTrue(self.client.flush_snapshot().get("ok"))

        # Reboot into dormant while in alt-screen
        self.assertTrue(self.client.shutdown(kill_sessions=False))
        dl = time.monotonic() + 3.0
        while self.client.is_running() and time.monotonic() < dl:
            time.sleep(0.03)
        if shim_sock:
            kill_shim_socket(shim_sock, grace_ms=100, timeout=0.5)
        _kill_pid_force(child_pid)
        _kill_pid_force(shim_pid)
        dl_sh = time.monotonic() + 3.0
        shims_dir = os.path.join(self.client.runtime_dir, "s")
        while discover_live_shims(shims_dir, cleanup_stale=True) and time.monotonic() < dl_sh:
            time.sleep(0.05)

        ping1 = self.client.ensure_daemon()
        self.assertTrue(ping1["ok"])
        self._tracked_pids.add(int(ping1["pid"]))

        snap_d = self.client.snapshot("kore-alt1", include_scrollback=True, compress=False)
        self.assertTrue(snap_d["dormant"])
        self.assertTrue(snap_d["alt_screen"])

        # Attach tap to inspect exact wake output ordering
        tap = in_process_tap("kore-alt1", since_seq=int(snap_d["seq"]), client=self.client)
        try:
            st = tap.start()
            self.assertTrue(st["ok"])
            w_res = self.client.wake("kore-alt1", command=["/bin/bash", "--noprofile", "--norc"])
            self.assertTrue(w_res.get("ok"), w_res)
            self._tracked_pids.add(int(w_res["pid"]))

            buf = bytearray()
            dl_w = time.monotonic() + 4.0
            while b"session resumed" not in buf and time.monotonic() < dl_w:
                buf += tap.pull(0.25)["bytes"]
            alt_exit_seq = b"\x1b[?1049l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[<16u"
            self.assertIn(alt_exit_seq, buf)
            self.assertIn(b"session resumed", buf)
            self.assertLess(buf.index(alt_exit_seq), buf.index(b"session resumed"))

            # Woken session MUST be back on primary screen with mouse & kitty modes cleared
            self.backend.write_atomic("kore-alt1", b"echo PRIMARY_AFTER_''WAKE", submit=True)
            snap_w = self._wait_snapshot_contains("kore-alt1", "PRIMARY_AFTER_WAKE", timeout=5.0)
            self.assertFalse(snap_w["alt_screen"])
            self.assertFalse(snap_w["mouse_any"])
            self.assertFalse(snap_w["mouse_sgr"])
            self.assertEqual(int(snap_w["kitty_kb_flags"]), 0)
            comb = (snap_w.get("scrollback") or "") + "\n" + (snap_w.get("viewport") or "")
            self.assertIn("PRIMARY_BEFORE_ALT", comb)
            self.assertIn("PRIMARY_AFTER_WAKE", comb)
        finally:
            tap.close()

    # ------------------------------------------------------------------ Test 9: P1-7, P1-8, P1-9, P1-12

    def test_9_tap_reconnect_exit_drain_fast_not_found_and_recovery_edge_cases(self) -> None:
        # P1-7 & P1-8: Tap reconnect drains replayed output before exit, never jumps last_seq early,
        # stops immediately on "not found", and closes raced stream on close().
        class _FakeStream:
            def __init__(self, ready: dict, events: list[dict]) -> None:
                self.ready = ready
                self._events = list(events)
                self.closed = False

            def read_event(self, timeout: float | None = None):  # noqa: ARG002
                if self._events:
                    return self._events.pop(0)
                return {"type": "eof"}

            def close(self) -> None:
                self.closed = True

        reconn_stream = _FakeStream(
            ready={"ok": True, "name": "kore-t", "status": "exited", "exit_code": 7, "seq": 15},
            events=[
                {
                    "type": "output",
                    "seq": 14,
                    "data_b64": base64.b64encode(b"FINAL_BEFORE_EXIT\n").decode("ascii"),
                },
                {"type": "replay_done", "seq": 15},
            ],
        )
        init_stream = _FakeStream(
            ready={"ok": True, "name": "kore-t", "status": "running", "seq": 10},
            events=[{"type": "daemon_reloading", "old_pid": 0}],
        )
        fake_client = NativePtyClient(runtime_dir=os.path.join(self._td, "tap_rt"), auto_start=False)
        fake_client._open_stream_once = lambda *a, **kw: reconn_stream  # type: ignore[method-assign]
        cb_events: list[dict] = []
        tap = NativePtyTap("kore-t", client=fake_client, since_seq=10, on_event=cb_events.append)
        tap._stream = init_stream  # type: ignore[assignment]
        tap.last_seq = 10
        tap._pump()

        got = tap.pull(0.1)
        self.assertIn(b"FINAL_BEFORE_EXIT", got["bytes"])
        self.assertIn("code=7", tap.dead)
        self.assertEqual(tap.last_seq, 15)
        self.assertTrue(init_stream.closed)
        self.assertTrue(reconn_stream.closed)
        self.assertEqual(cb_events[-1]["type"], "exit")
        self.assertEqual(cb_events[-1]["code"], 7)

        # P1-8: Fast abort (< 0.5s) on "not found"
        nf_client = NativePtyClient(runtime_dir=os.path.join(self._td, "nf_rt"), auto_start=False)
        attempts = [0]

        def _raise_nf(*a, **kw):  # noqa: ARG001
            attempts[0] += 1
            raise RuntimeError("session 'kore-gone' not found")

        nf_client._open_stream_once = _raise_nf  # type: ignore[method-assign]
        tap_nf = NativePtyTap("kore-gone", client=nf_client)
        t0 = time.monotonic()
        res_nf = tap_nf._reconnect_stream(max_wait_s=5.0)
        elapsed = time.monotonic() - t0
        self.assertIsNone(res_nf)
        self.assertEqual(attempts[0], 1)
        self.assertLess(elapsed, 0.5)

        # P1-8: Concurrent close() during _open_stream_once closes new_stream immediately
        race_stream = _FakeStream(ready={"ok": True, "status": "running", "seq": 5}, events=[])
        tap_race = NativePtyTap("kore-race", client=nf_client)

        def _open_and_close(*a, **kw):  # noqa: ARG001
            tap_race._closed_by_user = True
            return race_stream

        nf_client._open_stream_once = _open_and_close  # type: ignore[method-assign]
        self.assertIsNone(tap_race._reconnect_stream(max_wait_s=1.0))
        self.assertTrue(race_stream.closed)

        # P1-12: Stale reloading marker unlinked on cleanup without respawn & on failed respawn
        d_rel = PtyDaemon(
            runtime_dir=os.path.join(self._td, "rel_rt"),
            state_dir=os.path.join(self._td, "rel_st"),
            use_shim=False,
        )
        d_rel._acquire_daemon_lock()
        with open(d_rel.reloading_marker_path, "w", encoding="utf-8") as fh:
            fh.write("123\n")
        self.assertTrue(os.path.exists(d_rel.reloading_marker_path))
        d_rel.cleanup()
        self.assertFalse(os.path.exists(d_rel.reloading_marker_path))

        # P1-12: _wake_session cleans up transport and restores dormant on post-spawn error
        d_wake = PtyDaemon(
            runtime_dir=os.path.join(self._td, "wk_rt"),
            state_dir=os.path.join(self._td, "wk_st"),
            use_shim=False,
        )
        try:
            d_wake._ensure_state_loaded()
            killed_flag = [False]

            class _BoomTransport:
                io_fd = None
                pid = 4242
                pgid = 4242
                pid_start_ticks = 1
                shim_sock = ""
                shim_pid = 0
                byte_seq = 0
                proc = None

                def kill_and_close(self, grace_ms: int = 200) -> None:  # noqa: ARG002
                    killed_flag[0] = True

            dorm = _PtySession(
                name="kore-wkfail",
                entity_id="session:wk",
                block_id="block:wk",
                block_type="terminal",
                provider="shell",
                cwd=self._td,
                resolved_cwd=self._td,
                cols=80,
                rows=24,
                pixel_w=0,
                pixel_h=0,
                role="",
                default_view="terminal",
                node_ip="127.0.0.1",
                command=[],
                transport=None,
                status="dormant",
                ring_max_bytes=65536,
                resize_lease_ttl=30.0,
                osc7577_token="tok",
            )
            d_wake._sessions[dorm.name] = dorm
            orig_save = d_wake._save_session_checkpoint
            d_wake._spawn_pty_transport = lambda **kw: (_BoomTransport(), [], {"alive": True}, False)  # type: ignore[method-assign]
            d_wake._save_session_checkpoint = lambda *a, **kw: (_ for _ in ()).throw(OSError("disk full"))  # type: ignore[method-assign]
            try:
                with self.assertRaises(OSError):
                    d_wake._wake_session("kore-wkfail", {"command": ["/bin/sh"]})
            finally:
                d_wake._save_session_checkpoint = orig_save  # type: ignore[method-assign]
            self.assertTrue(killed_flag[0])
            self.assertEqual(dorm.status, "dormant")
            self.assertIsNone(dorm.transport)
        finally:
            d_wake.cleanup()

        # P1-9: _recover_immortal_sessions discovers external shim_sock (e.g. /tmp/ks-<uid>)
        # and replays from 0 when .ghostsnp is corrupt/missing.
        ext_shims_dir = os.path.join(self._td, "ext_s")
        os.makedirs(ext_shims_dir, mode=0o700, exist_ok=True)
        d_rec = PtyDaemon(
            runtime_dir=os.path.join(self._td, "rec_rt"),
            state_dir=os.path.join(self._td, "rec_st"),
            use_shim=True,
        )
        ext_sock = ""
        ext_child_pid = 0
        ext_shim_pid = 0
        try:
            d_rec._prepare_runtime_dir()
            d_rec._ensure_state_loaded()
            tr, _rep, ack = spawn_shim(
                shims_dir=ext_shims_dir,
                session_name="kore-ext1",
                argv=["/bin/bash", "--noprofile", "--norc", "-c", "echo EXT_SHIM_REPLAY_OK; sleep 30"],
                cwd=self._td,
                env=dict(os.environ),
                cols=80,
                rows=24,
                meta={"name": "kore-ext1", "cwd": self._td, "provider": "shell"},
            )
            ext_sock = tr.shim_sock
            ext_child_pid = tr.pid
            ext_shim_pid = tr.shim_pid
            self._tracked_pids.add(ext_child_pid)
            self._tracked_pids.add(ext_shim_pid)
            # Wait briefly for echo output to land in shim ring, then detach
            time.sleep(0.25)
            tr.detach()

            # Write checkpoint pointing to ext_sock with NON-ZERO checkpoint_byte_seq,
            # then corrupt its .ghostsnp file so viewport/scrollback are empty -> MUST replay from 0!
            from kore.protocols.vt_store import VtCheckpoint

            d_rec.vt_store.save(
                VtCheckpoint(
                    name="kore-ext1",
                    cwd=self._td,
                    live_cwd=self._td,
                    cols=80,
                    rows=24,
                    checkpoint_byte_seq=999999,
                    ring_seq=5,
                    shim_sock=ext_sock,
                    shim_pid=ext_shim_pid,
                    child_pid=ext_child_pid,
                    child_start_ticks=int(ack.get("child_start_ticks") or 0),
                    viewport=b"OLD",
                )
            )
            # Corrupt the .ghostsnp file on disk
            for fn in os.listdir(d_rec.vt_dir):
                if fn.endswith(".ghostsnp"):
                    with open(os.path.join(d_rec.vt_dir, fn), "wb") as fh:
                        fh.write(b"CORRUPT_HEADER")

            d_rec._recover_immortal_sessions()
            self.assertIn("kore-ext1", d_rec._sessions)
            rec_sess = d_rec._sessions["kore-ext1"]
            self.assertEqual(rec_sess.status, "running")
            vp_all = "\n".join(rec_sess.vt.get_scrollback_lines() + rec_sess.vt.get_viewport_lines())
            self.assertIn("EXT_SHIM_REPLAY_OK", vp_all)
        finally:
            d_rec.cleanup()
            if ext_sock:
                kill_shim_socket(ext_sock, grace_ms=100, timeout=0.5)
            if ext_child_pid > 1:
                _kill_pid_force(ext_child_pid)
            if ext_shim_pid > 1:
                _kill_pid_force(ext_shim_pid)

    def test_10_resolve_wake_argv_preserves_provider_binary_aliases(self) -> None:
        """Round-2c P1-2: dormant wake preserves ducx/opencode/pi/crush/kiro when resume_binary is empty."""
        fake_bin = os.path.join(self._td, "alias_bins")
        os.makedirs(fake_bin, mode=0o755, exist_ok=True)
        for name in ("ducx", "ducxmax", "opencode", "pi", "crush", "kiro", "antigravity"):
            p = os.path.join(fake_bin, name)
            with open(p, "w", encoding="utf-8") as fh:
                fh.write("#!/bin/sh\nexit 0\n")
            os.chmod(p, 0o755)

        d_alias = PtyDaemon(
            runtime_dir=os.path.join(self._td, "alias_rt"),
            state_dir=os.path.join(self._td, "alias_st"),
            use_shim=False,
        )
        try:
            cases = [
                ("ducx", "", ["ducx", "resume", "sid-ducx"]),
                ("ducxmax", "", ["ducxmax", "resume", "sid-ducxmax"]),
                ("opencode", "", ["opencode", "--session", "sid-oc"]),
                ("pi", "", ["pi", "--session", "sid-pi"]),
                ("crush", "", ["crush", "--session", "sid-cr"]),
                ("kiro", "", ["kiro", "--resume", "sid-kr"]),
                ("acp", "opencode", ["opencode", "--session", "sid-acp-oc"]),
                ("acp", "crush", ["crush", "--session", "sid-acp-cr"]),
            ]
            for prov, fg_proc, expected in cases:
                with self.subTest(provider=prov, fg_process=fg_proc):
                    sess = _PtySession(
                        name=f"kore-alias-{prov}-{fg_proc or 'none'}",
                        entity_id="session:al",
                        block_id="block:al",
                        block_type="terminal",
                        provider=prov,
                        cwd=self._td,
                        resolved_cwd=self._td,
                        cols=80,
                        rows=24,
                        pixel_w=0,
                        pixel_h=0,
                        role="",
                        default_view="terminal",
                        node_ip="127.0.0.1",
                        command=[],
                        transport=None,
                        status="dormant",
                        ring_max_bytes=65536,
                        resize_lease_ttl=30.0,
                        osc7577_token="tok",
                    )
                    sess.provider_session_id = expected[-1]
                    sess.fg_process = fg_proc
                    sess.resume_binary = ""
                    sess.resume_argv = []
                    argv, _p, resumed = d_alias._resolve_wake_argv(
                        sess, {}, {"PATH": fake_bin}
                    )
                    self.assertTrue(resumed, f"Expected resumed=True for {prov}/{fg_proc}, got {argv}")
                    self.assertEqual(argv, expected)
        finally:
            d_alias.cleanup()


if __name__ == "__main__":
    unittest.main()
