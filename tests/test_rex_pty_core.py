"""Unit & integration tests for REX-04 .. REX-11 PTY core and router wiring.

Uses stdlib unittest.TestCase only (zero third-party dependencies).
"""

from __future__ import annotations

import base64
import os
import re
import stat
import sys
import tempfile
import threading
import time
import unittest
import zlib
from contextlib import nullcontext
from typing import Any

SRC_DIR = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src")
if SRC_DIR not in sys.path:
    sys.path.insert(0, SRC_DIR)

from kore.backends.base import SessionSpec
from kore.backends.native_pty import (
    BlobStore,
    BlockOwnershipQueue,
    BoundedVtReplyQueue,
    EventRing,
    KittyGraphicsRewriter,
    MetaEventCoalescer,
    NativePtyBackend,
    NativePtyClient,
    PtyDaemon,
    build_systemd_scope_command,
    in_process_tap,
    is_same_process,
)
from kore.backends.router import BackendRouter, RuntimeRouteCache
from kore.protocols.binary_wire import decode_ghostsnp, decode_snapshot
from kore.protocols.osc7577 import build_osc7577_payload, read_pid_start_ticks


def _read_until(stream, needle: bytes, timeout: float = 5.0) -> bytes:
    buf = bytearray()
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        rem = max(0.05, deadline - time.monotonic())
        ev = stream.read_event(timeout=min(0.25, rem))
        if ev is None:
            continue
        if ev.get("type") == "output" and ev.get("data_b64"):
            buf += base64.b64decode(ev["data_b64"])
            if needle in buf:
                return bytes(buf)
        elif ev.get("type") in ("exit", "eof"):
            break
    return bytes(buf)


def _pid_alive(pid: int) -> bool:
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


class TestEventRingAndBlobRex04(unittest.TestCase):
    def test_14000_lines_zlib_compression_and_viewport_first_snapshot(self) -> None:
        ring = EventRing(max_bytes=2 * 1024 * 1024, initial_cols=120, initial_rows=36, page_size=32768)
        for i in range(14000):
            line = f"row-{i:05d} payload=abcdef0123456789 status=OK msg=hello-world-{i % 97}\n".encode("utf-8")
            ring.append_output(line)

        self.assertGreater(ring.page_count, 0)
        self.assertLessEqual(ring.buffered_bytes, ring.max_bytes)
        self.assertGreaterEqual(ring.compression_ratio, 0.50)

        # Lossless incremental replay from cold + hot pages
        evs, truncated = ring.events_since(13990)
        self.assertFalse(truncated)
        self.assertEqual(len(evs), 10)
        combined = b"".join(base64.b64decode(e["data_b64"]) for e in evs)
        self.assertIn(b"row-13999", combined)

        # Viewport-first snapshot (wire & GHOSTSNP)
        snap_wire = ring.build_viewport_first_snapshot(120, 24, compress=True, fmt="wire")
        dec = decode_snapshot(snap_wire)
        self.assertIn(b"row-13999", dec["viewport"])
        self.assertNotIn(b"row-00001", dec["viewport"])
        self.assertIn(b"row-00001", dec["scrollback"])

        snap_gs = ring.build_viewport_first_snapshot(120, 24, compress=True, fmt="ghostsnp")
        dec_gs = decode_ghostsnp(snap_gs)
        self.assertIn(b"row-13999", dec_gs["viewport"])
        self.assertIn(b"row-00001", dec_gs["scrollback"])

        # Local viewport format slice returns live lines fast
        vp_txt = ring.format_slice("viewport", rows=10)
        self.assertIn("row-13999", vp_txt)
        self.assertNotIn("row-00001", vp_txt)

    def test_blob_store_utf8_boundary_safe_and_ttl(self) -> None:
        store = BlobStore(default_ttl_s=300.0)
        # Multi-byte UTF-8 CJK (3B) + Emoji (4B) string
        text = ("你好世界🚀" * 100)
        raw = text.encode("utf-8")
        bid = store.put(raw, ttl_s=60.0, now=1000.0)

        # Page through using awkward odd max_bytes (11 bytes) that hits mid-codepoint every time!
        reconstructed = []
        offset = 0
        while True:
            page = store.read(bid, offset=offset, max_bytes=11, now=1010.0)
            self.assertTrue(page["ok"])
            chunk = base64.b64decode(page["data_b64"])
            # MUST decode strictly with zero replacement characters!
            reconstructed.append(chunk.decode("utf-8"))
            offset = page["next_offset"]
            if page["eof"]:
                break
        self.assertEqual("".join(reconstructed), text)

        # After TTL expiry, blob read returns ok=False
        expired = store.read(bid, offset=0, max_bytes=64, now=1061.0)
        self.assertFalse(expired["ok"])


class TestRex05And06UnitGuards(unittest.TestCase):
    def test_meta_event_coalescer_10_hz_cap(self) -> None:
        coal = MetaEventCoalescer(max_rate_hz=10.0)
        emitted: list[dict[str, Any]] = []
        # Flood 1,000 bell + 1,000 title events over 0.5 seconds -> at most 6 per kind (<=10/s)
        t = 100.0
        for i in range(1000):
            ev_b = coal.push("bell", {"kind": "bell", "i": i}, now=t)
            if ev_b:
                emitted.append(ev_b)
            ev_t = coal.push("title", {"kind": "title", "t": f"t-{i}"}, now=t)
            if ev_t:
                emitted.append(ev_t)
            t += 0.0005  # total 0.5s
        emitted.extend(coal.flush_due(now=t + 0.15))

        bells = [e for e in emitted if e["kind"] == "bell"]
        titles = [e for e in emitted if e["kind"] == "title"]
        self.assertLessEqual(len(bells), 7)
        self.assertLessEqual(len(titles), 7)
        self.assertEqual(titles[-1]["t"], "t-999")
        self.assertGreater(coal.coalesced_count, 1800)

    def test_bounded_vt_reply_queue_prevents_oom(self) -> None:
        q = BoundedVtReplyQueue(max_bytes=4096)
        for _ in range(1000):
            q.enqueue(b"\x1b[?62;c" * 10)
        self.assertLessEqual(q.buffered_bytes, 4096)
        self.assertGreater(q.dropped_count, 900)
        drained = q.drain()
        self.assertLessEqual(len(drained), 4096)
        self.assertEqual(q.buffered_bytes, 0)

    def test_systemd_scope_command_builder_rex06(self) -> None:
        argv = ["/bin/bash", "-l"]
        # Disabled -> unchanged
        self.assertEqual(build_systemd_scope_command("kore-a", argv, enabled=False), argv)
        # Missing systemd-run -> graceful fallback
        self.assertEqual(
            build_systemd_scope_command("kore-a", argv, enabled=True, which_fn=lambda _: None, check_bus=False),
            argv,
        )
        # Available -> wraps in transient per-session scope
        wrapped = build_systemd_scope_command(
            "kore-dev_1", argv, enabled=True, which_fn=lambda _: "/usr/bin/systemd-run", check_bus=False
        )
        self.assertEqual(wrapped[:4], ["/usr/bin/systemd-run", "--user", "--scope", "--quiet"])
        self.assertEqual(wrapped[4], "--unit")
        self.assertTrue(wrapped[5].startswith("kore-pty-kore-dev_1-"))
        self.assertTrue(wrapped[5].endswith(".scope"))
        self.assertEqual(wrapped[6:], ["--", "/bin/bash", "-l"])


class TestOwnershipQueueRex08Unit(unittest.TestCase):
    def test_desktop_take_mobile_request_handoff_and_60s_reclaim(self) -> None:
        q = BlockOwnershipQueue(grace_s=60.0)
        # 1. Desktop takes ownership at 140x42
        s1 = q.take("desktop", 140, 42, pixel_w=1120, pixel_h=672, now=1000.0)
        self.assertEqual(s1["owner_client_id"], "desktop")
        self.assertTrue(s1["geometry_applied"])
        self.assertEqual((s1["cols"], s1["rows"]), (140, 42))

        # 2. Mobile calls request at 40x20 -> MUST NOT shrink desktop!
        s2 = q.request("mobile", 40, 20, now=1005.0)
        self.assertEqual(s2["owner_client_id"], "desktop")
        self.assertFalse(s2["geometry_applied"])
        self.assertEqual(s2["queue"], ["desktop", "mobile"])

        # 3. Desktop disconnects -> hands off to mobile (40x20) while holding 60s reclaim slot
        s3 = q.on_disconnect("desktop", grace_s=60.0, now=1010.0)
        self.assertEqual(s3["owner_client_id"], "mobile")
        self.assertTrue(s3["geometry_applied"])
        self.assertEqual((s3["cols"], s3["rows"]), (40, 20))
        self.assertEqual(s3["reclaim_pending"], "desktop")

        # 4. Desktop reconnects 30s later (within 60s grace, nobody called take) -> auto-reclaims 140x42!
        s4 = q.on_reconnect("desktop", now=1040.0)
        self.assertTrue(s4["reclaimed"])
        self.assertTrue(s4["geometry_applied"])
        self.assertEqual(s4["owner_client_id"], "desktop")
        self.assertEqual((s4["cols"], s4["rows"]), (140, 42))

        # 5. Desktop disconnects again, then tablet calls explicit take -> preempts reclaim!
        q.on_disconnect("desktop", grace_s=60.0, now=1050.0)
        s5 = q.take("tablet", 100, 32, now=1055.0)
        self.assertEqual(s5["owner_client_id"], "tablet")
        self.assertEqual(s5["reclaim_pending"], "")
        s6 = q.on_reconnect("desktop", now=1060.0)
        self.assertFalse(s6["reclaimed"])
        self.assertEqual(q.owner_client_id, "tablet")


class TestKittyRewriterRex11Unit(unittest.TestCase):
    def test_kitty_t_f_and_t_s_inline_zlib_rewrite_and_bomb_guard(self) -> None:
        with tempfile.TemporaryDirectory(prefix="kp-kit-") as td:
            img_path = os.path.join(td, "sample.rgba")
            raw_img = b"\x89PNG\r\n\x1a\n" + (b"ABCD1234" * 1024)
            with open(img_path, "wb") as fh:
                fh.write(raw_img)

            # 1. t=f local file rewritten to inline zlib t=d,o=z
            rw = KittyGraphicsRewriter(max_raw_bytes=1024 * 1024, shm_root=td, chunk_b64_size=512)
            p_b64 = base64.b64encode(img_path.encode("utf-8"))
            seq = b"BEFORE\x1b_Ga=T,f=100,t=f;" + p_b64 + b"\x1b\\AFTER"
            out = rw.feed(seq)
            self.assertEqual(rw.rewritten_count, 1)
            self.assertTrue(out.startswith(b"BEFORE\x1b_G"))
            self.assertTrue(out.endswith(b"AFTER"))
            self.assertIn(b"t=d", out)
            self.assertIn(b"o=z", out)
            self.assertNotIn(b"t=f", out)

            # Reassemble chunked payload and verify exact round-trip after zlib.decompress
            b64_parts = re.findall(rb"\x1b_G[^;]*;([^\x1b]*)\x1b\\", out)
            self.assertTrue(b64_parts)
            decompressed = zlib.decompress(base64.b64decode(b"".join(b64_parts)))
            self.assertEqual(decompressed, raw_img)

            # 2. t=s shm object rewritten cleanly, traversal rejected
            shm_b64 = base64.b64encode(b"sample.rgba")
            out_s = rw.feed(b"\x1b_Ga=T,t=s;" + shm_b64 + b"\x1b\\")
            self.assertEqual(rw.rewritten_count, 2)
            self.assertIn(b"t=d", out_s)

            trav_b64 = base64.b64encode(b"../etc/passwd")
            out_bad = rw.feed(b"\x1b_Ga=T,t=s;" + trav_b64 + b"\x1b\\")
            self.assertEqual(out_bad, b"")
            self.assertGreaterEqual(rw.rejected_count, 1)

            # 3. Oversized file bomb rejected cleanly
            tiny_rw = KittyGraphicsRewriter(max_raw_bytes=1024)
            out_bomb = tiny_rw.feed(b"\x1b_Ga=T,t=f;" + p_b64 + b"\x1b\\")
            self.assertEqual(out_bomb, b"")
            self.assertEqual(tiny_rw.rejected_count, 1)


class TestLivePtyDaemonRexFeatures(unittest.TestCase):
    def setUp(self) -> None:
        self._td = tempfile.TemporaryDirectory(prefix="kp-live-")
        self.rdir = os.path.join(self._td.name, "r")
        self.sdir = os.path.join(self._td.name, "s")
        os.makedirs(self.rdir, mode=0o700, exist_ok=True)
        os.makedirs(self.sdir, mode=0o700, exist_ok=True)
        self.client = NativePtyClient(
            runtime_dir=self.rdir,
            state_dir=self.sdir,
            node_ip="127.0.0.1",
            ring_max_bytes=65536,
        )
        self.backend = NativePtyBackend(client=self.client)

    def tearDown(self) -> None:
        try:
            self.client.shutdown(kill_sessions=True)
        except Exception:  # noqa: BLE001
            pass
        deadline = time.monotonic() + 3.0
        while self.client.is_running() and time.monotonic() < deadline:
            time.sleep(0.05)
        self._td.cleanup()

    def test_in_process_tap_64_streams_and_seq_gap_rex07(self) -> None:
        self.backend.create(
            SessionSpec(
                name="fanout",
                cwd=self._td.name,
                provider="shell",
                runtime="native-pty",
                command=["/bin/bash", "--noprofile", "--norc"],
            )
        )

        # Open 64 concurrent in_process_tap streams (breaks MAX_STREAMS=32 with zero subprocesses!)
        taps = [
            in_process_tap("kore-fanout", since_seq=0, client=self.client, client_id=f"c-{i}")
            for i in range(64)
        ]
        try:
            for t in taps:
                res = t.start()
                self.assertTrue(res["ok"])
            self.backend.write("kore-fanout", b"echo FANOUT_64_OK\n")
            # Spot-check first, middle, last taps all receive the live output
            for idx in (0, 31, 63):
                got = bytearray()
                dl = time.monotonic() + 5.0
                while b"FANOUT_64_OK" not in got and time.monotonic() < dl:
                    p = taps[idx].pull(0.25)
                    got += p["bytes"]
                self.assertIn(b"FANOUT_64_OK", got)
        finally:
            for t in taps:
                t.close()

        # Overflow the 64 KiB ring so base_seq advances, then verify seq_gap on since_seq=1
        self.backend.write(
            "kore-fanout",
            b"python3 -c 'import sys; [sys.stdout.write(\"X\"*2048+\"\\n\") for _ in range(90)]; sys.stdout.flush()'; echo GAP_DONE\n",
        )
        dl = time.monotonic() + 6.0
        while time.monotonic() < dl:
            info = self.client.info("kore-fanout")
            if info and int(info.get("base_seq") or 0) > 1:
                break
            time.sleep(0.05)
        info = self.client.info("kore-fanout")
        assert info is not None
        self.assertGreater(int(info.get("base_seq") or 0), 1)

        gap_tap = in_process_tap("kore-fanout", since_seq=1, client=self.client)
        try:
            res = gap_tap.start()
            self.assertTrue(res["ok"])
            self.assertTrue(res["truncated"])
            self.assertIsNotNone(res["seq_gap"])
            self.assertEqual(res["seq_gap"]["requested_seq"], 1)
            self.assertGreater(res["seq_gap"]["base_seq"], 1)
        finally:
            gap_tap.close()

        # Verify pty_events_since RPC op (both truncated and in-window delta)
        ev_trunc = self.client.events_since("kore-fanout", since_seq=1)
        self.assertTrue(ev_trunc["ok"])
        self.assertTrue(ev_trunc["truncated"])
        self.assertGreater(ev_trunc["base_seq"], 1)
        self.assertGreaterEqual(ev_trunc["seq"], ev_trunc["base_seq"])

        ev_delta = self.client.events_since("kore-fanout", since_seq=ev_trunc["seq"])
        self.assertTrue(ev_delta["ok"])
        self.assertFalse(ev_delta["truncated"])
        self.assertEqual(ev_delta["events"], [])

    def test_undo_close_live_hold_buffer_and_clamp_rex09(self) -> None:
        meta = self.backend.create(
            SessionSpec(
                name="undo1",
                cwd=self._td.name,
                provider="shell",
                runtime="native-pty",
                command=["/bin/bash", "--noprofile", "--norc"],
            )
        )
        assert meta.pid is not None
        pid = meta.pid

        # Soft-close with excessive 9999s -> clamped to 600s, process stays alive!
        closed = self.backend.close_session("kore-undo1", undoable_for_secs=9999)
        self.assertTrue(closed["ok"])
        self.assertTrue(closed["undoable"])
        self.assertEqual(closed["undoable_for_secs"], 600)
        undo_id = closed["undo_id"]
        self.assertTrue(_pid_alive(pid))

        # Hidden from normal list_sessions, visible in list_undoable
        self.assertFalse(any(s.name == "kore-undo1" for s in self.backend.list_sessions()))
        entries = self.backend.list_undoable()
        self.assertEqual(len(entries), 1)
        self.assertEqual(entries[0]["undo_id"], undo_id)

        # Process continues buffering output while in hold buffer
        self.backend.write("kore-undo1", b"echo ALIVE_DURING_HOLD\n")
        time.sleep(0.25)

        # Undo close restores live session with output intact!
        restored = self.backend.undo_close(undo_id)
        self.assertTrue(restored["ok"])
        self.assertEqual(restored["session"]["status"], "running")
        self.assertTrue(_pid_alive(pid))
        tail = self.backend.read_tail("kore-undo1", lines=30)
        self.assertIn("ALIVE_DURING_HOLD", tail["text"])

        # undoable_for_secs=0 kills immediately
        imm = self.backend.close_session("kore-undo1", undoable_for_secs=0)
        self.assertTrue(imm["ok"])
        self.assertFalse(imm["undoable"])
        self.assertEqual(self.backend.list_undoable(), [])
        dl = time.monotonic() + 2.0
        while _pid_alive(pid) and time.monotonic() < dl:
            time.sleep(0.05)
        self.assertFalse(_pid_alive(pid))

    def test_parallel_sighup_close_10_trapping_procs_rex05(self) -> None:
        names: list[str] = []
        pids: list[int] = []
        for i in range(10):
            m = self.backend.create(
                SessionSpec(
                    name=f"trap{i}",
                    cwd=self._td.name,
                    provider="shell",
                    runtime="native-pty",
                    command=["/bin/sh", "-c", "trap '' HUP TERM; sleep 30"],
                )
            )
            names.append(m.name)
            assert m.pid is not None
            pids.append(m.pid)

        t0 = time.monotonic()
        res = self.client.kill_many(names)
        elapsed = time.monotonic() - t0
        self.assertTrue(all(res.values()))
        # Parallel close must finish well under 2.0s (vs sequential 10 * 0.35s = 3.5s+)
        self.assertLess(elapsed, 2.0)
        for pid in pids:
            self.assertFalse(_pid_alive(pid))

    def test_pixel_winsize_atomic_submit_osc7501_osc7577_and_snapshot_restart_rex10_11(self) -> None:
        meta = self.backend.create(
            SessionSpec(
                name="edge1",
                cwd=self._td.name,
                provider="shell",
                runtime="native-pty",
                cols=110,
                rows=34,
                pixel_w=990,
                pixel_h=612,
                command=["/bin/bash", "--noprofile", "--norc"],
            )
        )
        self.assertTrue(meta.entity_id.startswith("session:"))
        self.assertEqual((meta.pixel_w, meta.pixel_h), (990, 612))
        self.assertTrue(is_same_process(meta.pid or 0, meta.pid_start_ticks))
        if meta.pid and read_pid_start_ticks(meta.pid) > 0:
            self.assertGreater(meta.pid_start_ticks, 0)

        with self.backend.attach("kore-edge1", since_seq=0) as stream:
            stream.read_replay(timeout=2.0)

            # 1. Verify TIOCGWINSZ pixel dimensions inside child PTY
            self.backend.write_atomic(
                "kore-edge1",
                b"python3 -c 'import fcntl,termios,struct; r,c,x,y=struct.unpack(\"HHHH\",fcntl.ioctl(0,termios.TIOCGWINSZ,b\"\\0\"*8)); print(f\"PX={c}x{r}:{x}x{y}\")'",
                submit=True,
            )
            out = _read_until(stream, b"PX=110x34:990x612", timeout=5.0)
            self.assertIn(b"PX=110x34:990x612", out)

            # 2. Emit OSC 7501 blocked status from inside PTY -> tracked by daemon!
            self.backend.write_atomic(
                "kore-edge1",
                b"printf '\\033]7501;state=blocked:id=task/1:kind=permission:progress=75:app=claude\\007ACT_%s\\n' DONE",
                submit=True,
            )
            _read_until(stream, b"ACT_DONE", timeout=5.0)
            act = self.client.activity("kore-edge1")
            self.assertTrue(act["ok"])
            self.assertTrue(any(r["state"] == "blocked" and r["progress"] == 75 for r in act["records"]))

            # 3. Emit signed OSC 7577 using injected OSC7577_TOKEN -> verified & redacted!
            self.backend.write_atomic(
                "kore-edge1",
                (
                    "python3 -c 'import os,time,base64,hashlib; "
                    "t=os.environ[\"OSC7577_TOKEN\"]; "
                    "a=\",\".join(base64.b64encode(x.encode()).decode() for x in [\"claude\",\"--secret-token\",\"TOPSECRET\"]); "
                    "b=f\"pid={os.getpid()}:time={int(time.time())}:argv={a}\"; "
                    "m=hashlib.sha256(f\"{b}:{t}\".encode()).hexdigest(); "
                    "print(f\"\\033]7577;{b}:mac={m}\\007RES_\"+\"EMITTED\", flush=True)'"
                ).encode("utf-8"),
                submit=True,
            )
            _read_until(stream, b"RES_EMITTED", timeout=5.0)
            ri = self.client.resume_intent("kore-edge1")
            self.assertTrue(ri["ok"])
            self.assertTrue(ri["resume"]["has_intent"])
            self.assertEqual(ri["resume"]["binary"], "claude")
            self.assertTrue(ri["resume"]["command_redacted"])
            self.assertNotIn("TOPSECRET", str(ri))

            # 4. Concurrent write_atomic(..., submit=True) never tears payload and CR
            def sender(n: int) -> None:
                self.backend.write_atomic(
                    "kore-edge1", f"printf 'ATOMIC_%s_{n}\\n' OK".encode("utf-8"), submit=True
                )

            threads = [threading.Thread(target=sender, args=(i,)) for i in range(6)]
            for th in threads:
                th.start()
            for th in threads:
                th.join(timeout=5.0)
            dl = time.monotonic() + 5.0
            tail_txt = ""
            while time.monotonic() < dl:
                tail_txt = self.backend.read_tail("kore-edge1", lines=60)["text"]
                if all(f"ATOMIC_OK_{i}" in tail_txt for i in range(6)):
                    break
                time.sleep(0.05)
            for i in range(6):
                self.assertIn(f"ATOMIC_OK_{i}", tail_txt)

        # 5. REX-10: Verify 0600 snapshot exists and survives PtyDaemon restart!
        snap_res = self.client.flush_snapshot()
        self.assertTrue(snap_res["ok"])
        snap_path = snap_res["snapshot_path"]
        self.assertEqual(stat.S_IMODE(os.stat(snap_path).st_mode), 0o600)

        saved_entity_id = meta.entity_id
        self.client.shutdown(kill_sessions=True)
        dl = time.monotonic() + 3.0
        while self.client.is_running() and time.monotonic() < dl:
            time.sleep(0.05)

        # Restart daemon pointing at same state_dir -> restores metadata & entity UUID!
        client2 = NativePtyClient(runtime_dir=self.rdir, state_dir=self.sdir, node_ip="127.0.0.1")
        client2.ensure_daemon()
        restored = client2.restored_sessions()
        self.assertIn("kore-edge1", restored)
        self.assertEqual(restored["kore-edge1"]["entity_id"], saved_entity_id)
        self.assertEqual(os.path.realpath(restored["kore-edge1"]["cwd"]), os.path.realpath(self._td.name))

    def test_slow_client_isolation_does_not_block_healthy_client_rex05(self) -> None:
        self.backend.create(
            SessionSpec(
                name="iso1",
                cwd=self._td.name,
                provider="shell",
                runtime="native-pty",
                command=["/bin/bash", "--noprofile", "--norc"],
            )
        )
        # Slow client attaches and NEVER reads from its socket
        slow_stream = self.backend.attach("kore-iso1", since_seq=0, client_id="slow-laptop")
        fast_stream = self.backend.attach("kore-iso1", since_seq=0, client_id="fast-desktop")
        try:
            fast_stream.read_replay(timeout=2.0)
            # Flood ~1 MiB of output (well past 512 KiB watermark for slow client)
            self.backend.write(
                "kore-iso1",
                b"python3 -c 'import sys; [sys.stdout.write(\"Z\"*1024+\"\\n\") for _ in range(900)]; print(\"FAST_DONE\", flush=True)'\n",
            )
            out = _read_until(fast_stream, b"FAST_DONE", timeout=6.0)
            self.assertIn(b"FAST_DONE", out)
        finally:
            slow_stream.close()
            fast_stream.close()

    def test_live_daemon_own_block_take_request_and_reclaim_rex08(self) -> None:
        self.backend.create(
            SessionSpec(
                name="own1",
                cwd=self._td.name,
                provider="shell",
                runtime="native-pty",
                cols=100,
                rows=30,
                command=["/bin/bash", "--noprofile", "--norc"],
            )
        )
        r1 = self.backend.own_block("kore-own1", client_id="desk", action="take", cols=140, rows=42)
        self.assertTrue(r1["ok"])
        self.assertEqual(r1["owner_client_id"], "desk")
        self.assertEqual((r1["cols"], r1["rows"]), (140, 42))

        # Mobile request does NOT shrink desktop!
        r2 = self.backend.own_block("kore-own1", client_id="mob", action="request", cols=48, rows=20)
        self.assertTrue(r2["ok"])
        self.assertEqual(r2["owner_client_id"], "desk")
        self.assertEqual((r2["cols"], r2["rows"]), (140, 42))

        # Desktop disconnects -> hands off to mobile (48x20)
        dc = self.client.client_disconnect("desk", grace_s=60.0)
        self.assertTrue(dc["ok"])
        info_mid = self.client.info("kore-own1")
        assert info_mid is not None
        self.assertEqual(info_mid["resize_owner"], "mob")
        self.assertEqual((info_mid["cols"], info_mid["rows"]), (48, 20))

        # Desktop reconnects within 60s -> automatically reclaims 140x42!
        rc = self.client.client_reconnect("desk")
        self.assertTrue(rc["ok"])
        self.assertIn("kore-own1", rc["reclaimed"])
        info_end = self.client.info("kore-own1")
        assert info_end is not None
        self.assertEqual(info_end["resize_owner"], "desk")
        self.assertEqual((info_end["cols"], info_end["rows"]), (140, 42))


class TestBackendRouterWiring(unittest.TestCase):
    def test_router_own_block_undo_close_and_entity_ids(self) -> None:
        calls: list[tuple[str, dict[str, Any]]] = []

        class FakeBridge:
            def session_lock(self, _ip: str, _name: str):
                return nullcontext()

            def node_runtime_call(self, _ip: str, op: str, params: dict[str, Any], timeout: int = 5):
                calls.append((op, dict(params)))
                if op == "pty_list":
                    return {"ok": True, "sessions": [{"name": "kore-r1"}]}
                if op == "pty_own_block":
                    return {"ok": True, "owner_client_id": params["client_id"], "cols": params["cols"], "rows": params["rows"]}
                if op == "pty_close":
                    return {"ok": True, "undoable": True, "undo_id": "undo_abc"}
                if op == "pty_undo_close":
                    return {"ok": True, "session": {"name": "kore-r1", "status": "running"}}
                return {"ok": True}

        with tempfile.TemporaryDirectory(prefix="kp-rtr-") as td:
            from kore.protocols.entity_ids import EntityRegistry

            reg = EntityRegistry(os.path.join(td, "entities.json"))
            router = BackendRouter(cache=RuntimeRouteCache(ttl_s=30.0), entity_registry=reg)
            br = FakeBridge()

            eid = router.ensure_entity_id("session", "10.0.0.1", "kore-r1")
            self.assertTrue(eid.startswith("session:"))
            self.assertEqual(router.ensure_entity_id("session", "10.0.0.1", "kore-r1"), eid)

            ob = router.own_block(br, "10.0.0.1", "kore-r1", client_id="cli-1", action="take", cols=130, rows=40)
            self.assertIsNotNone(ob)
            assert ob is not None
            self.assertEqual(ob["owner_client_id"], "cli-1")

            cl = router.undo_close(br, "10.0.0.1", action="close", full_name="kore-r1", undoable_for_secs=60)
            self.assertTrue(cl["ok"])
            self.assertEqual(cl["undo_id"], "undo_abc")

            rs = router.undo_close(br, "10.0.0.1", action="restore", undo_id="undo_abc")
            self.assertTrue(rs["ok"])
            self.assertEqual(router.cache.get("10.0.0.1", "kore-r1"), "native-pty")


if __name__ == "__main__":
    unittest.main()
