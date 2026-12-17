"""Unit & live process tests for C99 kore-pty-shim, ShimTransport, VtStore, and VtEngine hydration."""
from __future__ import annotations

import os
import select
import shutil
import tempfile
import time
import unittest

from kore.backends.shim_client import (
    attach_shim,
    discover_live_shims,
    ensure_shim_binary,
    probe_shim_meta,
    shim_socket_path,
    spawn_shim,
)
from kore.protocols.vt_engine import StdlibVtEngine
from kore.protocols.vt_store import VtCheckpoint, VtStore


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


if __name__ == "__main__":
    unittest.main()
