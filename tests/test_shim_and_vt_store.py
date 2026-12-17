"""Unit & live process tests for C99 kore-pty-shim, ShimTransport, VtStore, and VtEngine hydration."""
from __future__ import annotations

import json
import os
import select
import shutil
import socket
import stat
import tempfile
import time
import unittest

from kore.backends.shim_client import (
    C2S_INPUT,
    ShimTransport,
    _ensure_safe_dir,
    _is_safe_executable,
    _is_safe_private_dir,
    attach_shim,
    discover_live_shims,
    ensure_shim_binary,
    pack_frame,
    probe_shim_meta,
    shim_socket_path,
    spawn_shim,
)
from kore.protocols.binary_wire import MODE_CURSOR_VISIBLE, encode_ghostsnp
from kore.protocols.vt_engine import StdlibVtEngine
from kore.protocols.vt_store import VtCheckpoint, VtStore, _session_key_hash


def _drain_transport(tr, wait_s: float = 0.6) -> bytes:
    out = bytearray()
    deadline = time.monotonic() + wait_s
    while time.monotonic() < deadline:
        fd = tr.io_fd
        if fd is None:
            break
        r, _, _ = select.select([fd], [], [], 0.05)
        if r:
            chunks, eof, _ec = tr.read_chunks()
            for _seq, data in chunks:
                out += data
            if eof:
                break
    return bytes(out)


class TestVtHydrationAndStore(unittest.TestCase):
    def test_hydrate_roundtrip_all_scrollback_sizes_and_alt_screen(self) -> None:
        rows = 6
        cols = 40
        for sb_count in (0, 1, 3, 5, 6, 15):
            vt1 = StdlibVtEngine(cols=cols, rows=rows, max_scrollback=100)
            total_lines = sb_count + rows
            for i in range(total_lines):
                line = f"LINE-{sb_count}-{i:03d}"
                vt1.feed(line.encode("utf-8"))
                if i < total_lines - 1:
                    vt1.feed(b"\r\n")
            self.assertEqual(len(vt1.get_scrollback_lines()), sb_count, f"setup sb_count={sb_count}")
            vp, sb = vt1.serialize_viewport_and_scrollback()

            vt2 = StdlibVtEngine(cols=80, rows=24, max_scrollback=100)
            vt2.hydrate_from_snapshot(cols=cols, rows=rows, viewport=vp, scrollback=sb)
            self.assertEqual(vt2.cols, cols)
            self.assertEqual(vt2.rows, rows)
            self.assertEqual(vt2.get_scrollback_lines(), vt1.get_scrollback_lines(), f"sb_count={sb_count}")
            self.assertEqual(vt2.get_viewport_lines(), vt1.get_viewport_lines(), f"sb_count={sb_count}")
            self.assertEqual(vt2.cursor, vt1.cursor)
            self.assertEqual(vt2.pending_device_replies(), [])

        # Alt-screen active with primary scrollback preserved
        vt_alt = StdlibVtEngine(cols=40, rows=6, max_scrollback=100)
        for i in range(12):
            vt_alt.feed(f"PRIM-{i:02d}\r\n".encode("utf-8"))
        vt_alt.feed(b"\x1b[?1049h\x1b[2J\x1b[HALT-TOP\r\nALT-ROW-2")
        vp_a, sb_a = vt_alt.serialize_viewport_and_scrollback()
        vt_alt2 = StdlibVtEngine(cols=40, rows=6, max_scrollback=100)
        vt_alt2.hydrate_from_snapshot(cols=40, rows=6, viewport=vp_a, scrollback=sb_a)
        self.assertTrue(vt_alt2.in_alt_screen)
        self.assertEqual(vt_alt2.get_scrollback_lines(), vt_alt.get_scrollback_lines())
        self.assertEqual(vt_alt2.get_viewport_lines(), vt_alt.get_viewport_lines())

    def test_vt_store_roundtrip_and_corrupt_tolerance(self) -> None:
        tmp = tempfile.mkdtemp(prefix="kore-vtstore-")
        try:
            store = VtStore(os.path.join(tmp, "vt"))
            vt = StdlibVtEngine(cols=60, rows=8, max_scrollback=1000)
            for i in range(25):
                vt.feed(f"HIST-{i:03d}\r\n".encode("utf-8"))
            vp, sb = vt.serialize_viewport_and_scrollback()
            ckpt = VtCheckpoint(
                name="kore-test-s1",
                entity_id="session:abc123",
                block_id="block:xyz789",
                provider="claude",
                detected_provider="claude",
                bound_session_id="claude-sess-42",
                cwd="/tmp",
                live_cwd="/tmp",
                cols=60,
                rows=8,
                checkpoint_byte_seq=98765,
                ring_seq=432,
                viewport=vp,
                scrollback=sb,
                cx=vt.cursor[0],
                cy=vt.cursor[1],
                mode_bits=vt.mode_bits(),
            )
            store.save(ckpt)
            loaded = store.load("kore-test-s1")
            self.assertIsNotNone(loaded)
            assert loaded is not None
            self.assertEqual(loaded.bound_session_id, "claude-sess-42")
            self.assertEqual(loaded.checkpoint_byte_seq, 98765)
            self.assertEqual(loaded.ring_seq, 432)

            vt2 = StdlibVtEngine(cols=60, rows=8, max_scrollback=1000)
            vt2.hydrate_from_snapshot(
                cols=loaded.cols,
                rows=loaded.rows,
                viewport=loaded.viewport,
                scrollback=loaded.scrollback,
            )
            self.assertEqual(vt2.get_scrollback_lines(), vt.get_scrollback_lines())
            self.assertEqual(vt2.get_viewport_lines(), vt.get_viewport_lines())

            all_ckpts = store.load_all()
            self.assertEqual(len(all_ckpts), 1)

            # Corrupt the ghostsnp file -> metadata still loads cleanly with empty screen
            _, snap_path = store._paths("kore-test-s1")
            with open(snap_path, "wb") as fh:
                fh.write(b"CORRUPT-DATA")
            degraded = store.load("kore-test-s1")
            self.assertIsNotNone(degraded)
            assert degraded is not None
            self.assertEqual(degraded.name, "kore-test-s1")
            self.assertEqual(degraded.viewport, b"")

            store.remove("kore-test-s1")
            self.assertIsNone(store.load("kore-test-s1"))
        finally:
            shutil.rmtree(tmp, ignore_errors=True)

    def test_vt_store_generation_pinned_atomic_checkpoint_and_legacy_fallback(self) -> None:
        tmp = tempfile.mkdtemp(prefix="kore-vtstore-gen-")
        try:
            vt_dir = os.path.join(tmp, "vt")
            store = VtStore(vt_dir)
            sname = "kore-gen-test"
            h = _session_key_hash(sname)

            vt1 = StdlibVtEngine(cols=40, rows=4, max_scrollback=50)
            vt1.feed(b"GEN-ONE-LINE\r\n")
            vp1, sb1 = vt1.serialize_viewport_and_scrollback()
            store.save(VtCheckpoint(name=sname, cols=40, rows=4, checkpoint_byte_seq=100, viewport=vp1, scrollback=sb1))

            meta_path = os.path.join(vt_dir, f"{h}.meta.json")
            with open(meta_path, "r", encoding="utf-8") as fh:
                meta1 = json.load(fh)
            snap1 = meta1.get("snap_file")
            self.assertIsInstance(snap1, str)
            assert isinstance(snap1, str)
            self.assertTrue(snap1.startswith(f"{h}.") and snap1.endswith(".ghostsnp"))
            self.assertTrue(os.path.isfile(os.path.join(vt_dir, snap1)))

            # Simulate a crashed mid-save: uncommitted newer .ghostsnp exists while meta.json still pins snap1
            orphan_snap = f"{h}.uncommitted.ghostsnp"
            with open(os.path.join(vt_dir, orphan_snap), "wb") as fh:
                fh.write(b"UNCOMMITTED-ORPHAN")
            loaded1 = store.load(sname)
            self.assertIsNotNone(loaded1)
            assert loaded1 is not None
            self.assertEqual(loaded1.checkpoint_byte_seq, 100)
            self.assertEqual(loaded1.viewport, vp1)

            # Save generation 2 -> atomically commits meta.json and cleans up snap1 + orphan_snap
            vt2 = StdlibVtEngine(cols=40, rows=4, max_scrollback=50)
            vt2.feed(b"GEN-TWO-LINE\r\n")
            vp2, sb2 = vt2.serialize_viewport_and_scrollback()
            store.save(VtCheckpoint(name=sname, cols=40, rows=4, checkpoint_byte_seq=200, viewport=vp2, scrollback=sb2))

            with open(meta_path, "r", encoding="utf-8") as fh:
                meta2 = json.load(fh)
            snap2 = meta2.get("snap_file")
            self.assertNotEqual(snap1, snap2)
            snaps_on_disk = [fn for fn in os.listdir(vt_dir) if fn.endswith(".ghostsnp")]
            self.assertEqual(snaps_on_disk, [snap2])

            loaded2 = store.load(sname)
            self.assertIsNotNone(loaded2)
            assert loaded2 is not None
            self.assertEqual(loaded2.checkpoint_byte_seq, 200)
            self.assertEqual(loaded2.viewport, vp2)

            # Backward-compat fallback: legacy meta.json without "snap_file" reads "<h>.ghostsnp"
            legacy_name = "kore-legacy-ckpt"
            lh = _session_key_hash(legacy_name)
            legacy_snap_bytes = encode_ghostsnp(40, 4, 0, 0, MODE_CURSOR_VISIBLE, vp1, b"")
            with open(os.path.join(vt_dir, f"{lh}.ghostsnp"), "wb") as fh:
                fh.write(legacy_snap_bytes)
            with open(os.path.join(vt_dir, f"{lh}.meta.json"), "w", encoding="utf-8") as fh:
                json.dump({"version": 1, "name": legacy_name, "cols": 40, "rows": 4}, fh)
            loaded_legacy = store.load(legacy_name)
            self.assertIsNotNone(loaded_legacy)
            assert loaded_legacy is not None
            self.assertEqual(loaded_legacy.viewport, vp1)
        finally:
            shutil.rmtree(tmp, ignore_errors=True)

    def test_hydrate_reuse_clears_scrollback_title_and_empty_viewport_defaults(self) -> None:
        vt = StdlibVtEngine(cols=20, rows=4, max_scrollback=100)
        vt.feed(b"\x1b]2;PRIOR-TITLE\x07")
        for i in range(10):
            vt.feed(f"OLD-{i:02d}\r\n".encode("utf-8"))
        self.assertGreater(len(vt.get_scrollback_lines()), 0)
        self.assertEqual(vt.title, "PRIOR-TITLE")

        # Hydrating a reused engine with empty viewport + empty scrollback clears prior scrollback & title
        vt.hydrate_from_snapshot(cols=20, rows=4, viewport=b"", scrollback=b"")
        self.assertEqual(vt.get_scrollback_lines(), [])
        self.assertEqual(vt.title, "")
        self.assertTrue(vt.cursor_visible)

        # Hydrating with non-empty scrollback and empty viewport restores auto_wrap=True and cursor_visible=True
        vt.hydrate_from_snapshot(cols=10, rows=4, viewport=b"", scrollback=b"SB-1\r\nSB-2\r\n")
        self.assertTrue(vt.cursor_visible)
        self.assertEqual(vt.get_scrollback_lines(), ["SB-1", "SB-2"])
        vt.feed(b"\x1b[H0123456789XY")
        lines = vt.get_viewport_lines()
        self.assertEqual(lines[0], "0123456789")
        self.assertEqual(lines[1], "XY")

        # Empty viewport with explicit mode_bits clearing cursor visibility honors mode_bits
        vt.hydrate_from_snapshot(cols=10, rows=4, viewport=b"", scrollback=b"SB-1\r\n", mode_bits=0)
        self.assertFalse(vt.cursor_visible)


class TestKorePtyShim(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.mkdtemp(prefix="kore-shim-test-")
        self.shims_dir = os.path.join(self.tmp, "s")
        os.makedirs(self.shims_dir, mode=0o700, exist_ok=True)
        self.transports = []

    def tearDown(self) -> None:
        for tr in self.transports:
            try:
                tr.kill_and_close(grace_ms=200)
            except Exception:
                pass
        time.sleep(0.1)
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_c99_shim_compiles_cleanly(self) -> None:
        bin_path = ensure_shim_binary(force_rebuild=True)
        self.assertIsNotNone(bin_path, "gcc should compile kore_pty_shim.c cleanly")
        assert bin_path is not None
        self.assertTrue(os.access(bin_path, os.X_OK))

    def _run_detach_reattach_zero_loss(self, force_python: bool) -> None:
        prev = os.environ.get("KORE_PTY_SHIM_FORCE_PYTHON")
        if force_python:
            os.environ["KORE_PTY_SHIM_FORCE_PYTHON"] = "1"
        else:
            os.environ.pop("KORE_PTY_SHIM_FORCE_PYTHON", None)
        try:
            sname = f"kore-shim-{'py' if force_python else 'c99'}"
            tr, replay, ack = spawn_shim(
                shims_dir=self.shims_dir,
                session_name=sname,
                argv=["/bin/bash", "--norc", "--noprofile"],
                cwd=self.tmp,
                env=os.environ.copy(),
                cols=80,
                rows=24,
                meta={"name": sname, "entity_id": "session:test1"},
            )
            self.transports.append(tr)
            orig_pid = tr.pid
            self.assertGreater(orig_pid, 1)
            self.assertTrue(ack["alive"])

            # Verify short socket path <= 104 bytes
            self.assertLessEqual(len(tr.shim_sock.encode("utf-8")), 104)

            # Verify non-disruptive GET_META probe does not kill attached transport
            meta = probe_shim_meta(tr.shim_sock)
            self.assertIsNotNone(meta)
            assert meta is not None
            self.assertEqual(meta["child_pid"], orig_pid)
            self.assertTrue(meta["alive"])
            self.assertEqual(meta["meta"]["name"], sname)

            # Emit pre-detach output
            tr.write_bytes(b"echo BEFORE_DETACH\n")
            before = b"".join(c for _, c in replay) + _drain_transport(tr, wait_s=0.6)
            self.assertIn(b"BEFORE_DETACH", before)
            ckpt_seq = tr.byte_seq

            # Trigger output that arrives WHILE daemon is detached!
            tr.write_bytes(
                b"(sleep 0.15; for i in $(seq 1 80); do printf 'OFFLINE_LINE_%03d\\n' $i; done; echo AFTER_REATTACH_READY) &\n"
            )
            time.sleep(0.05)
            # Detach transport (simulates PtyDaemon reload/crash)
            sock_path = tr.shim_sock
            tr.detach()

            # Wait while completely detached for child to emit all 80 lines
            time.sleep(0.55)

            # Discover live shims & reattach from exact ckpt_seq
            discovered = discover_live_shims(self.shims_dir)
            self.assertEqual(len(discovered), 1)
            self.assertEqual(discovered[0]["child_pid"], orig_pid)

            tr2, replay2, ack2 = attach_shim(sock_path, since_byte_seq=ckpt_seq)
            self.transports.append(tr2)
            self.assertEqual(tr2.pid, orig_pid)
            self.assertFalse(ack2["gap"])
            replayed_bytes = b"".join(c for _, c in replay2) + _drain_transport(tr2, wait_s=0.4)
            self.assertIn(b"OFFLINE_LINE_001", replayed_bytes)
            self.assertIn(b"OFFLINE_LINE_080", replayed_bytes)
            self.assertIn(b"AFTER_REATTACH_READY", replayed_bytes)

            # Verify live resize & post-reattach interactive command work
            tr2.set_winsize(100, 30)
            tr2.write_bytes(b"echo STILL_ALIVE_$$\n")
            live_out = _drain_transport(tr2, wait_s=0.5)
            self.assertIn(f"STILL_ALIVE_{orig_pid}".encode("ascii"), live_out)

            # Clean kill
            tr2.kill_and_close(grace_ms=200)
            time.sleep(0.25)
            self.assertEqual(discover_live_shims(self.shims_dir), [])
        finally:
            if prev is None:
                os.environ.pop("KORE_PTY_SHIM_FORCE_PYTHON", None)
            else:
                os.environ["KORE_PTY_SHIM_FORCE_PYTHON"] = prev

    def test_c99_shim_detach_reattach_zero_byte_loss(self) -> None:
        self._run_detach_reattach_zero_loss(force_python=False)

    def test_python_fallback_shim_detach_reattach_zero_byte_loss(self) -> None:
        self._run_detach_reattach_zero_loss(force_python=True)

    def _run_large_streaming_replay_over_8mib(self, force_python: bool) -> None:
        prev = os.environ.get("KORE_PTY_SHIM_FORCE_PYTHON")
        if force_python:
            os.environ["KORE_PTY_SHIM_FORCE_PYTHON"] = "1"
        else:
            os.environ.pop("KORE_PTY_SHIM_FORCE_PYTHON", None)
        try:
            sname = f"kore-shim-big-{'py' if force_python else 'c99'}"
            tr, replay, _ack = spawn_shim(
                shims_dir=self.shims_dir,
                session_name=sname,
                argv=["/bin/bash", "--norc", "--noprofile"],
                cwd=self.tmp,
                env=os.environ.copy(),
                cols=80,
                rows=24,
                ring_bytes=12 * 1024 * 1024,
                meta={"name": sname},
            )
            self.transports.append(tr)
            orig_pid = tr.pid

            tr.write_bytes(b"echo READY_BIG\n")
            before = b"".join(c for _, c in replay) + _drain_transport(tr, wait_s=0.6)
            self.assertIn(b"READY_BIG", before)
            ckpt_seq = tr.byte_seq
            sock_path = tr.shim_sock

            # Emit ~9.2 MiB (> 8 MiB MAX_CLIENT_OUTBUF) while completely detached!
            tr.write_bytes(
                b"python3 -c 'import sys, time; time.sleep(0.15); "
                b"b = sys.stdout.buffer; b.write(b\"START_BIG_9M\\n\"); "
                b"blk = b\"X\" * 65535 + b\"\\n\"; "
                b"[b.write(blk) for _ in range(145)]; "
                b"b.write(b\"END_BIG_9M\\n\"); b.flush()' &\n"
            )
            tr.detach()

            # Wait until shim ring has accumulated > 9 MiB past ckpt_seq
            deadline = time.monotonic() + 10.0
            meta = None
            while time.monotonic() < deadline:
                meta = probe_shim_meta(sock_path, timeout=0.5)
                if meta is not None and (meta["head_byte_seq"] - ckpt_seq) >= 9_400_000:
                    break
                time.sleep(0.05)
            self.assertIsNotNone(meta)
            assert meta is not None
            self.assertGreaterEqual(meta["head_byte_seq"] - ckpt_seq, 9_400_000)

            tr2, replay2, ack2 = attach_shim(sock_path, since_byte_seq=ckpt_seq, timeout=10.0)
            self.transports.append(tr2)
            self.assertEqual(tr2.pid, orig_pid)
            self.assertFalse(ack2["gap"])

            # Verify strictly monotonic byte_seq and complete >9 MiB payload
            prev_seq = ckpt_seq
            for seq, chunk in replay2:
                self.assertGreater(seq, prev_seq)
                self.assertEqual(seq - prev_seq, len(chunk))
                prev_seq = seq
            replayed = b"".join(c for _, c in replay2)
            self.assertGreaterEqual(len(replayed), 9_400_000)
            self.assertIn(b"START_BIG_9M", replayed[:16384])
            self.assertIn(b"END_BIG_9M", replayed[-16384:])

            # Post-replay live I/O still works
            tr2.write_bytes(b"echo AFTER_9M_OK\n")
            live = _drain_transport(tr2, wait_s=0.6)
            self.assertIn(b"AFTER_9M_OK", live)
            tr2.kill_and_close(grace_ms=200)
        finally:
            if prev is None:
                os.environ.pop("KORE_PTY_SHIM_FORCE_PYTHON", None)
            else:
                os.environ["KORE_PTY_SHIM_FORCE_PYTHON"] = prev

    def test_c99_shim_streaming_replay_over_8mib(self) -> None:
        self._run_large_streaming_replay_over_8mib(force_python=False)

    def test_python_fallback_shim_streaming_replay_over_8mib(self) -> None:
        self._run_large_streaming_replay_over_8mib(force_python=True)

    def _run_inode_checked_socket_unlink_on_immediate_recreate(self, force_python: bool) -> None:
        prev = os.environ.get("KORE_PTY_SHIM_FORCE_PYTHON")
        if force_python:
            os.environ["KORE_PTY_SHIM_FORCE_PYTHON"] = "1"
        else:
            os.environ.pop("KORE_PTY_SHIM_FORCE_PYTHON", None)
        try:
            sname = f"kore-recreate-{'py' if force_python else 'c99'}"
            tr1, r1, a1 = spawn_shim(
                shims_dir=self.shims_dir,
                session_name=sname,
                argv=["/bin/bash", "--norc", "--noprofile", "-c", 'trap "" HUP TERM; echo TRAP_READY; sleep 10'],
                cwd=self.tmp,
                env=os.environ.copy(),
                cols=80,
                rows=24,
                meta={"name": sname},
            )
            self.transports.append(tr1)
            pid1 = tr1.pid
            shim1_pid = int(a1.get("shim_pid") or tr1.shim_pid)
            sock_path = tr1.shim_sock
            # Wait until child has actually installed its HUP/TERM trap
            ready_out = b"".join(c for _, c in r1) + _drain_transport(tr1, wait_s=0.8)
            self.assertIn(b"TRAP_READY", ready_out)
            ino1 = os.lstat(sock_path).st_ino

            # Kick off kill with 350ms grace (child ignores HUP/TERM, so shim 1 exits ~350ms later)
            tr1.kill_and_close(grace_ms=350)
            time.sleep(0.03)
            # Confirm shim 1 is still alive while we recreate the session
            if shim1_pid > 1:
                os.kill(shim1_pid, 0)

            # Immediately recreate same session name -> binds NEW inode at same sock_path
            tr2, _r2, _a2 = spawn_shim(
                shims_dir=self.shims_dir,
                session_name=sname,
                argv=["/bin/bash", "--norc", "--noprofile"],
                cwd=self.tmp,
                env=os.environ.copy(),
                cols=80,
                rows=24,
                meta={"name": sname},
            )
            self.transports.append(tr2)
            pid2 = tr2.pid
            self.assertNotEqual(pid1, pid2)
            ino2 = os.lstat(sock_path).st_ino
            self.assertNotEqual(ino1, ino2)

            # Wait past shim 1's kill deadline so shim 1 has definitely exited and run unlink_owned_socket
            deadline = time.monotonic() + 2.0
            while shim1_pid > 1 and time.monotonic() < deadline:
                try:
                    os.kill(shim1_pid, 0)
                    time.sleep(0.05)
                except ProcessLookupError:
                    break
            time.sleep(0.1)

            self.assertTrue(os.path.exists(sock_path), "old shim must not unlink new shim's socket")
            self.assertEqual(os.lstat(sock_path).st_ino, ino2)
            meta = probe_shim_meta(sock_path)
            self.assertIsNotNone(meta)
            assert meta is not None
            self.assertEqual(meta["child_pid"], pid2)
            self.assertTrue(meta["alive"])
            tr2.kill_and_close(grace_ms=200)
        finally:
            if prev is None:
                os.environ.pop("KORE_PTY_SHIM_FORCE_PYTHON", None)
            else:
                os.environ["KORE_PTY_SHIM_FORCE_PYTHON"] = prev

    def test_c99_shim_inode_checked_unlink_on_recreate(self) -> None:
        self._run_inode_checked_socket_unlink_on_immediate_recreate(force_python=False)

    def test_python_fallback_shim_inode_checked_unlink_on_recreate(self) -> None:
        self._run_inode_checked_socket_unlink_on_immediate_recreate(force_python=True)

    def test_untrusted_dir_and_binary_validation_helpers(self) -> None:
        safe_dir = os.path.join(self.tmp, "safe0700")
        os.makedirs(safe_dir, mode=0o700)
        os.chmod(safe_dir, 0o700)
        self.assertTrue(_is_safe_private_dir(safe_dir))

        # World/group-readable dir must fail validation and fall back to private 0700 mkdtemp
        loose_dir = os.path.join(self.tmp, "loose0755")
        os.makedirs(loose_dir, mode=0o755)
        os.chmod(loose_dir, 0o755)
        self.assertFalse(_is_safe_private_dir(loose_dir))
        chosen = _ensure_safe_dir(loose_dir, fallback_prefix="kore-safe-test-")
        try:
            self.assertNotEqual(chosen, loose_dir)
            self.assertTrue(_is_safe_private_dir(chosen))
        finally:
            shutil.rmtree(chosen, ignore_errors=True)

        # Symlink to a 0700 dir must still fail validation
        link_dir = os.path.join(self.tmp, "symlink_dir")
        os.symlink(safe_dir, link_dir)
        self.assertFalse(_is_safe_private_dir(link_dir))
        chosen2 = _ensure_safe_dir(link_dir, fallback_prefix="kore-safe-link-")
        try:
            self.assertNotEqual(chosen2, link_dir)
            self.assertTrue(_is_safe_private_dir(chosen2))
        finally:
            shutil.rmtree(chosen2, ignore_errors=True)

        # Executable checks: 0700 regular file passes, 0777 or symlink fails
        good_bin = os.path.join(safe_dir, "shim_ok")
        with open(good_bin, "wb") as fh:
            fh.write(b"#!/bin/sh\n")
        os.chmod(good_bin, 0o700)
        self.assertTrue(_is_safe_executable(good_bin))

        bad_mode_bin = os.path.join(safe_dir, "shim_0777")
        with open(bad_mode_bin, "wb") as fh:
            fh.write(b"#!/bin/sh\n")
        os.chmod(bad_mode_bin, 0o777)
        self.assertFalse(_is_safe_executable(bad_mode_bin))

        link_bin = os.path.join(safe_dir, "shim_link")
        os.symlink(good_bin, link_bin)
        self.assertFalse(_is_safe_executable(link_bin))

    def test_shim_transport_flush_writes_fatal_error_and_partial_frame_kill(self) -> None:
        # 1. Verify fatal OSError in flush_writes clears _out_buf, resets has_pending_write, and raises
        s_a, s_b = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            tr = ShimTransport(
                s_a,
                sock_path=os.path.join(self.tmp, "nonexistent.sock"),
                shim_pid=0,
                child_pid=12345,
                pgid=12345,
                child_start_ticks=1,
            )
            s_b.close()
            tr._out_buf += pack_frame(C2S_INPUT, b"hello")
            self.assertTrue(tr.has_pending_write())
            with self.assertRaises(OSError):
                tr.flush_writes()
            self.assertFalse(tr.has_pending_write())
            chunks, eof, _ec = tr.read_chunks()
            self.assertEqual(chunks, [])
            self.assertTrue(eof)
        finally:
            try:
                s_a.close()
            except OSError:
                pass
            try:
                s_b.close()
            except OSError:
                pass

        # 2. Verify oversized --meta-json falls back cleanly without corrupting GET_META JSON
        big_meta = {"name": "kore-big-meta", "blob": "Z" * 5000}
        tr_m, _rm, _am = spawn_shim(
            shims_dir=self.shims_dir,
            session_name="kore-big-meta",
            argv=["/bin/bash", "--norc", "--noprofile"],
            cwd=self.tmp,
            env=os.environ.copy(),
            cols=80,
            rows=24,
            meta=big_meta,
        )
        self.transports.append(tr_m)
        info = probe_shim_meta(tr_m.shim_sock)
        self.assertIsNotNone(info)
        assert info is not None
        self.assertGreater(info.get("shim_pid", 0), 1)
        self.assertEqual(info["child_pid"], tr_m.pid)
        # Simulate partial frame in _out_buf before kill_and_close -> must flush cleanly and kill shim
        full_frame = pack_frame(C2S_INPUT, b"echo FLUSH_BEFORE_KILL\n")
        tr_m._out_buf += full_frame
        tr_m.kill_and_close(grace_ms=200)
        time.sleep(0.3)
        self.assertIsNone(probe_shim_meta(tr_m.shim_sock, timeout=0.3))


if __name__ == "__main__":
    unittest.main()
