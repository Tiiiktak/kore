"""Unit & integration tests for REX-04 .. REX-11 PTY core and router wiring.

Uses stdlib unittest.TestCase only (zero third-party dependencies).
"""

from __future__ import annotations

import base64
import json
import os
import re
import socket
import stat
import sys
import tempfile
import threading
import time
import unittest
import zlib
from contextlib import nullcontext
from typing import Any
from unittest import mock

SRC_DIR = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src")
if SRC_DIR not in sys.path:
    sys.path.insert(0, SRC_DIR)

from kore.backends.base import SessionSpec
from kore.backends.native_pty import (
    CLIENT_BACKPRESSURE_WATERMARK,
    DEFAULT_ATTACH_REPLAY_MAX_BYTES,
    DEFAULT_KITTY_MAX_RAW_BYTES,
    DEFAULT_STREAM_OUTBUF_MAX,
    MAX_CLIENT_INBUF_BYTES,
    MAX_PTY_WRITE_BUF_BYTES,
    MAX_REAP_DRAIN_BYTES,
    BlobStore,
    BlockOwnershipQueue,
    BoundedVtReplyQueue,
    EventRing,
    KittyGraphicsRewriter,
    MetaEventCoalescer,
    NativePtyBackend,
    NativePtyClient,
    NativePtyTap,
    PtyDaemon,
    PtyDaemonAlreadyRunningError,
    PtyDaemonBusyError,
    PtyStream,
    _ClientConn,
    _probe_existing_daemon,
    build_systemd_scope_command,
    default_entity_registry_path,
    default_pty_socket_path,
    default_pty_state_dir,
    in_process_tap,
    is_same_process,
    pty_runtime_dir,
)
from kore.backends.router import BackendRouter, RuntimeRouteCache
from kore.protocols.binary_wire import (
    MODE_ALT_SCREEN,
    MODE_BRACKETED_PASTE,
    MODE_CANONICAL_ECHO,
    MODE_CURSOR_VISIBLE,
    decode_ghostsnp,
    decode_snapshot,
)
from kore.protocols.entity_ids import DEFAULT_BLOCK_REGISTRY
from kore.protocols.osc7577 import (
    ResumeTrustRule,
    build_osc7577_payload,
    read_pid_start_ticks,
)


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

    def test_kitty_security_hardening_blocks_secrets_symlinks_non_images_and_runs_async(self) -> None:
        self.assertEqual(DEFAULT_KITTY_MAX_RAW_BYTES, 8 * 1024 * 1024)

        with tempfile.TemporaryDirectory(prefix="kp-kit-sec-") as td:
            outside_dir = tempfile.mkdtemp(prefix="kp-kit-out-")
            try:
                # Valid PNG inside allowed root
                valid_png = os.path.join(td, "ok.png")
                with open(valid_png, "wb") as fh:
                    fh.write(b"\x89PNG\r\n\x1a\n" + b"\x00" * 64)

                # Non-image text inside allowed root
                plain_txt = os.path.join(td, "secret.txt")
                with open(plain_txt, "w", encoding="utf-8") as fh:
                    fh.write("WB_TOKEN=super_secret_token\n")

                # Secret subdir (.ssh) inside allowed root -> MUST STILL BE REJECTED!
                ssh_dir = os.path.join(td, ".ssh")
                os.makedirs(ssh_dir, mode=0o700)
                ssh_key = os.path.join(ssh_dir, "id_ed25519")
                with open(ssh_key, "wb") as fh:
                    fh.write(b"\x89PNG\r\n\x1a\nFAKE_SSH_KEY")

                # Symlink inside allowed root pointing to valid PNG -> MUST BE REJECTED (O_NOFOLLOW)!
                sym_file = os.path.join(td, "link.png")
                os.symlink(valid_png, sym_file)

                # Intermediate directory symlink pointing OUTSIDE allowed root -> MUST BE REJECTED!
                outside_png = os.path.join(outside_dir, "outside.png")
                with open(outside_png, "wb") as fh:
                    fh.write(b"\x89PNG\r\n\x1a\n" + b"\x00" * 32)
                dir_link = os.path.join(td, "escape_dir")
                os.symlink(outside_dir, dir_link)
                via_dir_link = os.path.join(dir_link, "outside.png")

                # Raw pixel buffer f=32, s=2, v=2 (exact 16 bytes)
                raw_px = os.path.join(td, "raw.rgba")
                with open(raw_px, "wb") as fh:
                    fh.write(b"\x11\x22\x33\xff" * 4)

                rw = KittyGraphicsRewriter(allowed_roots=(td,), shm_root=td)

                def _feed_file(path: str, extra: str = "a=T,f=100,t=f") -> bytes:
                    p = base64.b64encode(path.encode("utf-8"))
                    return rw.feed(b"\x1b_G" + extra.encode("ascii") + b";" + p + b"\x1b\\")

                # 1. /proc/self/environ & /etc/passwd blocked
                self.assertEqual(_feed_file("/proc/self/environ"), b"")
                self.assertEqual(_feed_file("/etc/passwd"), b"")
                # 2. .ssh secret directory blocked even inside allowed root
                self.assertEqual(_feed_file(ssh_key), b"")
                # 3. Symlink file blocked by O_NOFOLLOW
                self.assertEqual(_feed_file(sym_file), b"")
                # 4. Intermediate directory symlink escaping allowed_roots blocked
                self.assertEqual(_feed_file(via_dir_link), b"")
                # 5. Plain text file (non-image magic) blocked
                self.assertEqual(_feed_file(plain_txt, "a=T,t=f"), b"")
                # 6. Raw pixel format (f=24/f=32) on t=f MUST BE REJECTED (prevents arbitrary /tmp byte slicing!)
                self.assertEqual(_feed_file(raw_px, "a=T,f=32,s=3,v=3,t=f"), b"")
                self.assertEqual(_feed_file(raw_px, "a=T,f=32,s=2,v=2,t=f"), b"")
                self.assertEqual(_feed_file(plain_txt, "a=T,f=32,s=2,v=2,O=0,S=16,t=f"), b"")
                self.assertEqual(_feed_file(plain_txt, "a=T,f=24,s=2,v=2,O=0,S=12,t=f"), b"")

                # 7. Exact raw pixel format (f=32,s=2,v=2 -> 16B) IS accepted via POSIX shm (t=s)
                shm_px = base64.b64encode(b"raw.rgba")
                out_shm_raw = rw.feed(b"\x1b_Ga=T,f=32,s=2,v=2,t=s;" + shm_px + b"\x1b\\")
                self.assertIn(b"t=d", out_shm_raw)

                # 7b. KORE_RUNTIME_DIR, WB_TOKEN_FILE, *token files, and non-absolute KORE_FS_DENY blocked
                rt_sub = os.path.join(td, "rt_secret")
                os.makedirs(rt_sub, mode=0o700)
                rt_png = os.path.join(rt_sub, "inside_rt.png")
                with open(rt_png, "wb") as fh:
                    fh.write(b"\x89PNG\r\n\x1a\n" + b"\x00" * 32)
                tok_named = os.path.join(td, "wb.token")
                with open(tok_named, "wb") as fh:
                    fh.write(b"\x89PNG\r\n\x1a\n" + b"\x00" * 32)
                wb_tok_custom = os.path.join(td, "secret_cred.png")
                with open(wb_tok_custom, "wb") as fh:
                    fh.write(b"\x89PNG\r\n\x1a\n" + b"\x00" * 32)

                self.assertEqual(_feed_file(tok_named), b"")
                with mock.patch.dict(os.environ, {"KORE_RUNTIME_DIR": rt_sub}):
                    self.assertEqual(_feed_file(rt_png), b"")
                with mock.patch.dict(os.environ, {"WB_TOKEN_FILE": wb_tok_custom}):
                    self.assertEqual(_feed_file(wb_tok_custom), b"")
                with mock.patch.dict(os.environ, {"KORE_FS_DENY": "relative/not_abs"}):
                    # Non-absolute KORE_FS_DENY MUST fail closed even for a valid PNG!
                    self.assertEqual(_feed_file(valid_png), b"")

                # 8. Async worker mode delivers rewritten image off caller thread
                done_ev = threading.Event()
                got_async: list[tuple[int, bytes]] = []
                caller_tid = threading.get_ident()

                def _on_res(data: bytes) -> None:
                    got_async.append((threading.get_ident(), data))
                    done_ev.set()

                rw_async = KittyGraphicsRewriter(
                    allowed_roots=(td,), shm_root=td, on_async_result=_on_res
                )
                p_ok = base64.b64encode(valid_png.encode("utf-8"))
                imm = rw_async.feed(b"HI\x1b_Ga=T,f=100,t=f;" + p_ok + b"\x1b\\BYE")
                self.assertEqual(imm, b"HIBYE")
                self.assertTrue(done_ev.wait(timeout=3.0))
                self.assertEqual(len(got_async), 1)
                self.assertNotEqual(got_async[0][0], caller_tid)
                self.assertIn(b"t=d", got_async[0][1])
            finally:
                import shutil as _shutil

                _shutil.rmtree(outside_dir, ignore_errors=True)


class TestCanonicalSocketAndTapQueueGuards(unittest.TestCase):
    def test_canonical_default_pty_socket_path_eliminates_split_brain(self) -> None:
        with tempfile.TemporaryDirectory(prefix="kp-sock-") as td:
            # 1. With KORE_RUNTIME_DIR set, None, td, and td/pty ALL resolve identically
            with mock.patch.dict(os.environ, {"KORE_RUNTIME_DIR": td}):
                expected = os.path.join(os.path.abspath(td), "pty", "daemon.sock")
                self.assertEqual(default_pty_socket_path(None), expected)
                self.assertEqual(default_pty_socket_path(td), expected)
                self.assertEqual(default_pty_socket_path(os.path.join(td, "pty")), expected)
                self.assertEqual(pty_runtime_dir(None), os.path.dirname(expected))
                self.assertEqual(pty_runtime_dir(td), os.path.dirname(expected))

            # 2. With KORE_RUNTIME_DIR unset (fresh temp root), default <tmp>/kore-<uid> and None agree!
            env_clean = dict(os.environ)
            env_clean.pop("KORE_RUNTIME_DIR", None)
            fresh_tmp = os.path.join(td, "fresh_tmp")
            os.makedirs(fresh_tmp, mode=0o700)
            with mock.patch.dict(os.environ, env_clean, clear=True), mock.patch(
                "kore.backends.base.tempfile.gettempdir", return_value=fresh_tmp
            ):
                expected_def = os.path.join(
                    fresh_tmp, f"kore-{os.getuid()}", "pty", "daemon.sock"
                )
                self.assertEqual(default_pty_socket_path(None), expected_def)
                self.assertEqual(
                    default_pty_socket_path(os.path.join(fresh_tmp, f"kore-{os.getuid()}")),
                    expected_def,
                )

            # 3. Compatibility: if a legacy daemon is actively listening at <td >/daemon.sock, use it!
            legacy_sock = os.path.join(td, "daemon.sock")
            srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            try:
                srv.bind(legacy_sock)
                srv.listen(4)
                with mock.patch.dict(os.environ, {"KORE_RUNTIME_DIR": td}):
                    self.assertEqual(default_pty_socket_path(None), legacy_sock)
                    self.assertEqual(default_pty_socket_path(td), legacy_sock)
            finally:
                srv.close()

    def test_native_pty_tap_pump_enforces_max_bytes_with_geom_at_head(self) -> None:
        # Simulate a stream emitting a resize ("geom") followed by flooding output chunks
        events = [
            {"type": "resize", "seq": 1, "cols": 100, "rows": 30},
        ]
        for i in range(10):
            events.append(
                {
                    "type": "output",
                    "seq": i + 2,
                    "data_b64": base64.b64encode(f"CHUNK{i:02d}".encode("ascii") * 100).decode("ascii"),
                }
            )
        events.append({"type": "eof", "seq": 99})

        class _FakeStream:
            def __init__(self, evs: list[dict[str, Any]]) -> None:
                self._evs = list(evs)

            def read_event(self, timeout: float | None = None) -> dict[str, Any] | None:
                _ = timeout
                return self._evs.pop(0) if self._evs else {"type": "eof"}

            def close(self) -> None:
                pass

        tap = NativePtyTap("kore-qcap", max_bytes=1024, client=NativePtyClient(auto_start=False))
        tap._stream = _FakeStream(events)  # type: ignore[assignment]
        tap._pump()

        # Queue bytes MUST stay strictly <= max_bytes even with "geom" at head!
        self.assertLessEqual(tap._queued_bytes, 1024)
        self.assertGreater(tap.dropped, 0)
        pulled = tap.pull(0.1)
        self.assertEqual(pulled["geom"], "100x30")
        self.assertLessEqual(len(pulled["bytes"]), 1024)

    def test_native_pty_tap_pull_clears_seq_gap_after_first_return(self) -> None:
        tap = NativePtyTap("kore-gap1", client=NativePtyClient(auto_start=False))
        tap.seq_gap = {"requested_seq": 5, "base_seq": 42}
        tap.dead = "eof"
        first = tap.pull(0.05)
        second = tap.pull(0.05)
        self.assertEqual(first["seq_gap"], {"requested_seq": 5, "base_seq": 42})
        self.assertIsNone(second["seq_gap"])

    def test_native_pty_tap_drain_up_to_drops_stale_chunks_and_preserves_meta_exit(self) -> None:
        # 1. Pre-queued items: drain_up_to(10) drops seq <= 10 output while preserving geom & seq > 10
        seen_cb: list[dict[str, Any]] = []
        tap = NativePtyTap(
            "kore-drain1",
            client=NativePtyClient(auto_start=False),
            on_event=seen_cb.append,
        )
        tap._queue.append(("data", 8, b"STALE_8"))
        tap._queue.append(("geom", 9, "120x36"))
        tap._queue.append(("data", 10, b"STALE_10"))
        tap._queue.append(("data", 11, b"FRESH_11"))
        tap._queued_bytes = len(b"STALE_8") + len(b"STALE_10") + len(b"FRESH_11")

        dropped = tap.drain_up_to(10)
        self.assertEqual(dropped, len(b"STALE_8") + len(b"STALE_10"))
        self.assertEqual(tap._queued_bytes, len(b"FRESH_11"))

        # First pull yields preserved geom, second yields FRESH_11 (no STALE_8/STALE_10!)
        p1 = tap.pull(0.05)
        self.assertEqual(p1["geom"], "120x36")
        self.assertEqual(p1["bytes"], b"FRESH_11")

        # 2. Live pump after drain_up_to(10): incoming seq <= 10 output dropped,
        #    while seq > 10 output, meta, resize, and exit events are ALL preserved!
        events = [
            {"type": "output", "seq": 9, "data_b64": base64.b64encode(b"LATE_STALE_9").decode("ascii")},
            {"type": "output", "seq": 10, "data_b64": base64.b64encode(b"LATE_STALE_10").decode("ascii")},
            {"type": "meta", "kind": "cwd", "session": "kore-drain1", "cwd": "/tmp/after"},
            {"type": "resize", "seq": 10, "cols": 100, "rows": 30},
            {"type": "output", "seq": 12, "data_b64": base64.b64encode(b"LIVE_FRESH_12").decode("ascii")},
            {"type": "exit", "seq": 13, "code": 0},
        ]

        class _FakeStream:
            def __init__(self, evs: list[dict[str, Any]]) -> None:
                self._evs = list(evs)

            def read_event(self, timeout: float | None = None) -> dict[str, Any] | None:
                _ = timeout
                return self._evs.pop(0) if self._evs else {"type": "eof"}

            def close(self) -> None:
                pass

        tap._stream = _FakeStream(events)  # type: ignore[assignment]
        tap._pump()

        p2 = tap.pull(0.05)
        self.assertEqual(p2["geom"], "100x30")
        self.assertEqual(p2["bytes"], b"LIVE_FRESH_12")
        self.assertIn("exited", p2["dead"])
        self.assertEqual(p2["seq"], 13)

        cb_types = [e.get("type") for e in seen_cb]
        self.assertEqual(cb_types, ["meta", "resize", "output", "exit"])
        self.assertEqual(seen_cb[2]["bytes"], b"LIVE_FRESH_12")
        self.assertEqual(seen_cb[2]["seq"], 12)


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
            daemon_timeout=15.0,
        )
        self.backend = NativePtyBackend(client=self.client)

    def tearDown(self) -> None:
        pid_before: int | None = None
        try:
            with open(self.client.pid_path, "r", encoding="utf-8") as fh:
                pid_before = int(fh.read().strip())
        except (OSError, ValueError):
            pid_before = None
        try:
            self.client.shutdown(kill_sessions=True)
        except Exception:  # noqa: BLE001
            pass
        deadline = time.monotonic() + 3.0
        while self.client.is_running() and time.monotonic() < deadline:
            time.sleep(0.05)
        if pid_before is not None and _pid_alive(pid_before):
            for sig in (15, 9):
                try:
                    os.kill(pid_before, sig)
                except OSError:
                    break
                dl2 = time.monotonic() + 1.0
                while _pid_alive(pid_before) and time.monotonic() < dl2:
                    time.sleep(0.03)
                if not _pid_alive(pid_before):
                    break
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

    def test_live_osc7501_clear_broadcast_on_osc133a_and_exit(self) -> None:
        self.backend.create(
            SessionSpec(
                name="actclear",
                cwd=self._td.name,
                provider="shell",
                runtime="native-pty",
                command=["/bin/bash", "--noprofile", "--norc"],
            )
        )
        events: list[dict[str, Any]] = []
        ev_lock = threading.Lock()

        def _on_ev(ev: dict[str, Any]) -> None:
            with ev_lock:
                events.append(ev)

        tap = in_process_tap("kore-actclear", since_seq=0, client=self.client, on_event=_on_ev)
        try:
            res = tap.start()
            self.assertTrue(res["ok"])

            # 1. Emit OSC 7501 blocked -> expect activity event with blocked record
            self.backend.write_atomic(
                "kore-actclear",
                b"printf '\\033]7501;state=blocked:id=b1:kind=permission\\007'",
                submit=True,
            )
            dl = time.monotonic() + 4.0
            while time.monotonic() < dl:
                with ev_lock:
                    act_evs = [e for e in events if e.get("type") == "activity"]
                if any(any(r.get("state") == "blocked" for r in e.get("records", [])) for e in act_evs):
                    break
                time.sleep(0.05)
            with ev_lock:
                act_evs = [e for e in events if e.get("type") == "activity"]
            self.assertTrue(
                any(any(r.get("state") == "blocked" for r in e.get("records", [])) for e in act_evs)
            )

            # 2. Emit OSC 133;A -> MUST immediately broadcast activity event with empty records!
            self.backend.write_atomic(
                "kore-actclear",
                b"printf '\\033]133;A\\007'",
                submit=True,
            )
            dl = time.monotonic() + 4.0
            while time.monotonic() < dl:
                with ev_lock:
                    act_evs = [e for e in events if e.get("type") == "activity"]
                if act_evs and act_evs[-1].get("records") == []:
                    break
                time.sleep(0.05)
            with ev_lock:
                act_evs = [e for e in events if e.get("type") == "activity"]
            self.assertTrue(act_evs)
            self.assertEqual(act_evs[-1].get("records"), [])

            # 3. Emit OSC 7501 working then exit -> MUST broadcast cleared activity BEFORE exit!
            self.backend.write_atomic(
                "kore-actclear",
                b"printf '\\033]7501;state=working:id=w1\\007'; sleep 0.1; exit 0",
                submit=True,
            )
            dl = time.monotonic() + 4.0
            while time.monotonic() < dl:
                with ev_lock:
                    has_exit = any(e.get("type") == "exit" for e in events)
                if has_exit:
                    break
                time.sleep(0.05)
            with ev_lock:
                act_after = [e for e in events if e.get("type") == "activity"]
            self.assertTrue(act_after)
            self.assertEqual(act_after[-1].get("records"), [])
        finally:
            tap.close()

    def test_pty_env_injection_new_rpcs_termios_mode_bits_and_backend_events_since(self) -> None:
        virt_sock = os.path.join(self._td.name, "ssh-agent.sock")
        # BROWSER=kore-open is only injected when a kore-open executable exists, and the
        # daemon caches that check at startup (backends/base.py, native_pty.py). Give the
        # daemon a stub so the test does not depend on kore being installed on PATH.
        bin_dir = os.path.join(self._td.name, "bin")
        os.makedirs(bin_dir, exist_ok=True)
        stub = os.path.join(bin_dir, "kore-open")
        with open(stub, "w", encoding="utf-8") as fh:
            fh.write("#!/bin/sh\nexit 0\n")
        os.chmod(stub, 0o755)
        with mock.patch.dict(os.environ, {"KORE_BIN_DIR": bin_dir}):
            self.client.ensure_daemon()
        meta = self.backend.create(
            SessionSpec(
                name="envrpc",
                cwd=self._td.name,
                provider="shell",
                runtime="native-pty",
                block_type="com.kore.terminal",
                command=["/bin/sh"],
                env={
                    "KORE_SERVER_URL": "http://127.0.0.1:8198",
                    "KORE_WB_TOKEN": "tok-test-12345",
                    "SSH_AUTH_SOCK": virt_sock,
                },
            )
        )
        # Canonical block_type normalized via DEFAULT_BLOCK_REGISTRY
        self.assertEqual(meta.block_type, "terminal")

        with self.backend.attach("kore-envrpc", since_seq=0) as stream:
            stream.read_replay(timeout=2.0)

            # 1. Verify ALL injected env vars inside live PTY child!
            self.backend.write_atomic(
                "kore-envrpc",
                (
                    b'printf "ENV:%s|%s|%s|%s|%s|%s|%s\\n" '
                    b'"$BROWSER" "$KORE_BLOCK" "$KORE_SERVER" "$KORE_SERVER_URL" '
                    b'"$KORE_WB_TOKEN" "$KORE_BIN_DIR" "$SSH_AUTH_SOCK"'
                ),
                submit=True,
            )
            out = _read_until(stream, b"ENV:kore-open|", timeout=5.0)
            decoded = out.decode("utf-8", errors="replace")
            self.assertIn("ENV:kore-open|block:", decoded)
            self.assertIn("|http://127.0.0.1:8198|http://127.0.0.1:8198|tok-test-12345|", decoded)
            self.assertIn(f"|{virt_sock}", decoded)

            # 2. Verify NativePtyBackend.events_since works (no AttributeError!)
            ev_res = self.backend.events_since("kore-envrpc", since_seq=0)
            self.assertTrue(ev_res["ok"])
            self.assertGreater(ev_res["seq"], 0)

            # 3. Verify pty_snapshot returns viewport, scrollback, seq, cols, rows,
            #    and live termios mode_bits (bit 5 0x20 canonical_echo)!
            snap_cooked = self.backend.pty_snapshot("kore-envrpc", compress=True)
            self.assertTrue(snap_cooked["ok"])
            self.assertIn("viewport", snap_cooked)
            self.assertIn("scrollback", snap_cooked)
            self.assertGreater(snap_cooked["seq"], 0)
            self.assertEqual((snap_cooked["cols"], snap_cooked["rows"]), (120, 36))
            self.assertTrue(snap_cooked["mode_bits"] & MODE_CANONICAL_ECHO)
            self.assertTrue(snap_cooked["canonical_echo"])

            # Disable ECHO inside PTY (simulating password prompt) -> bit 5 MUST clear!
            self.backend.write_atomic(
                "kore-envrpc", b"stty -echo; printf 'NOECHO_%s\\n' READY", submit=True
            )
            _read_until(stream, b"NOECHO_READY", timeout=5.0)
            snap_noecho = self.client.pty_snapshot("kore-envrpc", compress=False)
            self.assertTrue(snap_noecho["ok"])
            self.assertFalse(snap_noecho["mode_bits"] & MODE_CANONICAL_ECHO)
            self.assertFalse(snap_noecho["canonical_echo"])

            # 4. Verify pty_format_slice (inline & blob) + pty_blob_read
            fmt_inline = self.backend.pty_format_slice("kore-envrpc", mode="viewport")
            self.assertTrue(fmt_inline["ok"])
            self.assertIn("NOECHO_READY", fmt_inline.get("text", ""))

            # Force blob pagination with tiny inline_limit after emitting >5 KiB
            self.backend.write_atomic(
                "kore-envrpc",
                b"python3 -c 'print(\"B\"*6000 + \"BLOB_END\")'",
                submit=True,
            )
            _read_until(stream, b"BLOB_END", timeout=5.0)
            fmt_blob = self.client.pty_format_slice(
                "kore-envrpc", mode="full", inline_limit=4096
            )
            self.assertTrue(fmt_blob["ok"])
            self.assertIn("blob_id", fmt_blob)
            blob_chunk = self.backend.pty_blob_read(fmt_blob["blob_id"], offset=0, max_bytes=2048)
            self.assertTrue(blob_chunk["ok"])
            self.assertEqual(len(base64.b64decode(blob_chunk["data_b64"])), 2048)

            # 5. Verify pty_client_disconnect & pty_client_reconnect via NativePtyBackend
            self.assertTrue(self.backend.pty_client_disconnect("cli-x")["ok"])
            self.assertTrue(self.backend.pty_client_reconnect("cli-x")["ok"])

    def test_osc7577_snapshot_private_persist_trust_restore_and_device_policy(self) -> None:
        # Prepare a safe executable in a private 0700 dir to test full trust-verified restore
        safe_bin_dir = os.path.join(self._td.name, "safebin")
        os.makedirs(safe_bin_dir, mode=0o700)
        os.chmod(safe_bin_dir, 0o700)
        fake_tool = os.path.join(safe_bin_dir, "claude")
        with open(fake_tool, "w", encoding="utf-8") as fh:
            fh.write("#!/bin/sh\necho RESTORED_TOOL_OK \"$@\"\nsleep 10\n")
        os.chmod(fake_tool, 0o755)

        self.backend.create(
            SessionSpec(
                name="res7577",
                cwd=self._td.name,
                provider="shell",
                runtime="native-pty",
                command=["/bin/bash", "--noprofile", "--norc"],
            )
        )
        with self.backend.attach("kore-res7577", since_seq=0) as stream:
            stream.read_replay(timeout=2.0)
            self.backend.write_atomic(
                "kore-res7577",
                (
                    "python3 -c 'import os,time,base64,hashlib; "
                    "t=os.environ[\"OSC7577_TOKEN\"]; "
                    "a=\",\".join(base64.b64encode(x.encode()).decode() for x in "
                    "[\"claude\",\"--dangerously-skip-permissions\",\"--resume\",\"sess-99\"]); "
                    "b=f\"pid={os.getpid()}:time={int(time.time())}:argv={a}\"; "
                    "m=hashlib.sha256(f\"{b}:{t}\".encode()).hexdigest(); "
                    "print(f\"\\033]7577;{b}:mac={m}\\007SIGNED_\"+\"OK\", flush=True)'"
                ).encode("utf-8"),
                submit=True,
            )
            _read_until(stream, b"SIGNED_OK", timeout=5.0)

        snap_res = self.client.flush_snapshot()
        self.assertTrue(snap_res["ok"])
        snap_path = snap_res["snapshot_path"]
        self.assertEqual(stat.S_IMODE(os.stat(snap_path).st_mode), 0o600)

        # Verify raw argv is in 0600 snapshot file ONLY, NEVER in resume_intent or restored_sessions
        with open(snap_path, "r", encoding="utf-8") as fh:
            raw_snap = json.load(fh)
        self.assertIn("_resume_intent_private", raw_snap["sessions"]["kore-res7577"])
        ri = self.client.resume_intent("kore-res7577")
        self.assertNotIn("sess-99", str(ri))

        # Shutdown daemon and test in-process PtyDaemon snapshot load + restore_session hook
        self.client.shutdown(kill_sessions=True)
        dl = time.monotonic() + 3.0
        while self.client.is_running() and time.monotonic() < dl:
            time.sleep(0.05)

        daemon = PtyDaemon(runtime_dir=self.rdir, state_dir=self.sdir)
        try:
            daemon._ensure_state_loaded()
            # Public restored_sessions MUST strip private argv!
            self.assertNotIn("_resume_intent_private", daemon._restored_sessions["kore-res7577"])
            self.assertNotIn("sess-99", str(daemon._restored_sessions["kore-res7577"]))

            # 1. Refused when DevicePolicy.allow_resume_trust=False
            class _DenyPolicy:
                is_fail_closed = False
                allow_resume_trust = False
                error = ""

            r_pol = daemon._restore_session_from_snapshot(
                "kore-res7577",
                trust_rules=[ResumeTrustRule(name="allow-claude", binaries=("claude",))],
                allow_root=(os.geteuid() == 0),
                spawn_path=safe_bin_dir,
                device_policy=_DenyPolicy(),
            )
            self.assertFalse(r_pol["ok"])
            self.assertIn("DevicePolicy", r_pol["error"])

            # 2. Refused under default-deny (empty trust rules)
            r_deny = daemon._restore_session_from_snapshot(
                "kore-res7577",
                trust_rules=[],
                allow_root=(os.geteuid() == 0),
                spawn_path=safe_bin_dir,
            )
            self.assertFalse(r_deny["ok"])

            # 3. Allowed with matching trust rule; strips dangerous flag & blocks double-resume!
            from kore.protocols.osc7577 import default_claude_trust_rule

            r_ok = daemon._restore_session_from_snapshot(
                "kore-res7577",
                trust_rules=[default_claude_trust_rule()],
                allow_root=(os.geteuid() == 0),
                spawn_path=safe_bin_dir,
            )
            self.assertTrue(r_ok["ok"], r_ok)
            restored_sess = daemon._sessions["kore-res7577"]
            self.assertNotIn("--dangerously-skip-permissions", restored_sess.command)
            self.assertIn("--resume", restored_sess.command)

            # Second restore attempt blocked by crash-loop guard
            r_dup = daemon._restore_session_from_snapshot(
                "kore-res7577",
                trust_rules=[default_claude_trust_rule()],
                allow_root=(os.geteuid() == 0),
                spawn_path=safe_bin_dir,
            )
            self.assertFalse(r_dup["ok"])
            self.assertIn("double-resume", r_dup["error"])
        finally:
            daemon.cleanup()

    def test_client_inbuf_4mib_cap_and_nonblocking_parallel_kill(self) -> None:
        self.backend.create(
            SessionSpec(
                name="healthy1",
                cwd=self._td.name,
                provider="shell",
                runtime="native-pty",
                command=["/bin/bash", "--noprofile", "--norc"],
            )
        )
        self.backend.create(
            SessionSpec(
                name="trap_nb",
                cwd=self._td.name,
                provider="shell",
                runtime="native-pty",
                command=["/bin/sh", "-c", "trap '' HUP TERM; sleep 30"],
            )
        )

        # 1. Client sending >4 MiB without newline is disconnected cleanly without harming daemon
        bad_sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        bad_sock.settimeout(2.0)
        try:
            bad_sock.connect(self.client.socket_path)
            chunk = b"A" * 262144
            disconnected = False
            sent = 0
            while sent <= MAX_CLIENT_INBUF_BYTES + 524288:
                try:
                    n = bad_sock.send(chunk)
                    if n <= 0:
                        disconnected = True
                        break
                    sent += n
                except (BrokenPipeError, ConnectionResetError, OSError):
                    disconnected = True
                    break
            if not disconnected:
                # Server closed socket on its side; next recv returns b""
                data = bad_sock.recv(1024)
                disconnected = data == b""
            self.assertTrue(disconnected)
        finally:
            bad_sock.close()
        self.assertTrue(self.client.is_running())

        # 2. Non-blocking kill: start killing trap_nb in background thread while verifying
        #    ping/info on healthy1 responds immediately (<150ms) during the 350ms grace window!
        kill_done = threading.Event()
        kill_res: list[bool] = []

        def _do_kill() -> None:
            kill_res.append(self.client.kill("kore-trap_nb"))
            kill_done.set()

        th = threading.Thread(target=_do_kill, daemon=True)
        th.start()
        time.sleep(0.05)  # inside the 0.35s SIGHUP/SIGTERM grace window
        t_ping = time.monotonic()
        pong = self.client.ping(timeout=1.0)
        ping_dt = time.monotonic() - t_ping
        self.assertTrue(pong["ok"])
        self.assertLess(ping_dt, 0.15)
        self.assertTrue(kill_done.wait(timeout=3.0))
        self.assertEqual(kill_res, [True])

    def test_vt_engine_snapshot_cx_cy_alt_recovery_and_detached_query_replies(self) -> None:
        self.backend.create(
            SessionSpec(
                name="vtsnap",
                cwd=self._td.name,
                provider="shell",
                runtime="native-pty",
                cols=80,
                rows=24,
                command=["/bin/bash", "--noprofile", "--norc"],
            )
        )

        # 1. Detached auto-reply: with ZERO subscribers attached, DA1 and DSR 6 (CPR) MUST
        #    be answered automatically by PtyDaemon's VtEngine so unattended agents never hang!
        cpr_script = os.path.join(self._td.name, "probe_cpr.py")
        with open(cpr_script, "w", encoding="utf-8") as fh:
            fh.write(
                "import os, select, sys, termios, tty\n"
                "fd = sys.stdin.fileno()\n"
                "old = termios.tcgetattr(fd)\n"
                "tty.setraw(fd)\n"
                "try:\n"
                "    os.write(1, b'\\x1b[5;10H\\x1b[6n\\x1b[c')\n"
                "    buf = b''\n"
                "    for _ in range(30):\n"
                "        r, _, _ = select.select([fd], [], [], 0.1)\n"
                "        if not r:\n"
                "            continue\n"
                "        buf += os.read(fd, 128)\n"
                "        if b'R' in buf and b'c' in buf:\n"
                "            break\n"
                "finally:\n"
                "    termios.tcsetattr(fd, termios.TCSADRAIN, old)\n"
                "print('CPR_REPLY=' + repr(buf.decode('ascii', 'replace')), flush=True)\n"
            )
        self.backend.write_atomic("kore-vtsnap", f"python3 {cpr_script}".encode("utf-8"), submit=True)
        dl = time.monotonic() + 5.0
        tail_txt = ""
        while time.monotonic() < dl:
            tail_txt = self.backend.read_tail("kore-vtsnap", lines=30)["text"]
            if "CPR_REPLY=" in tail_txt:
                break
            time.sleep(0.05)
        self.assertIn("CPR_REPLY=", tail_txt)
        self.assertIn("\\x1b[5;10R", tail_txt)
        self.assertIn("\\x1b[?62;22c", tail_txt)

        # 2. Enter alt-screen (?1049h), hide cursor (?25l), enable bracketed paste (?2004h),
        #    Kitty KB (>1u), position cursor at row 8 col 12 (1-indexed -> cx=11, cy=7)
        with self.backend.attach("kore-vtsnap", since_seq=0) as stream:
            stream.read_replay(timeout=2.0)
            self.backend.write_atomic(
                "kore-vtsnap",
                b"printf '\\033[?1049h\\033[2J\\033[?25l\\033[?2004h\\033[>1u\\033[1;1HALT_SCREEN_BODY\\033[8;12H'; sleep 5",
                submit=True,
            )
            _read_until(stream, b"ALT_SCREEN_BODY", timeout=5.0)
            time.sleep(0.1)

            snap = self.backend.pty_snapshot("kore-vtsnap", compress=True)
            self.assertTrue(snap["ok"])
            self.assertEqual((snap["cx"], snap["cy"]), (11, 7))
            self.assertTrue(snap["alt_screen"])
            self.assertFalse(snap["cursor_visible"])
            self.assertTrue(snap["bracketed_paste"])
            self.assertEqual(snap["kitty_kb_flags"], 1)
            self.assertTrue(snap["ground_state"])
            self.assertTrue(snap["mode_bits"] & MODE_ALT_SCREEN)
            self.assertFalse(snap["mode_bits"] & MODE_CURSOR_VISIBLE)
            self.assertTrue(snap["mode_bits"] & MODE_BRACKETED_PASTE)
            dec = decode_snapshot(base64.b64decode(snap["snapshot_b64"]))
            self.assertEqual((dec["cx"], dec["cy"]), (11, 7))
            self.assertTrue(dec["viewport"].startswith(b"\x1b[?2026h"))
            self.assertTrue(dec["viewport"].endswith(b"\x1b[?2026l"))
            self.assertIn(b"ALT_SCREEN_BODY", dec["viewport"])

            # 3. Viewport-only recovery_snapshot emits atomic Mode-2026 paint without CSI 3 J
            rec = self.backend.recovery_snapshot("kore-vtsnap", compress=False)
            self.assertTrue(rec["ok"])
            self.assertTrue(rec["recovery"])
            self.assertEqual((rec["cx"], rec["cy"]), (11, 7))
            self.assertEqual(rec["scrollback"], "")
            rec_vp = base64.b64decode(rec["viewport_b64"])
            self.assertTrue(rec_vp.startswith(b"\x1b[?2026h"))
            self.assertTrue(rec_vp.endswith(b"\x1b[?2026l"))
            self.assertNotIn(b"\x1b[3J", rec_vp)

    def test_live_tcgetpgrp_proc_cwd_fg_process_osc7_env_and_meta_events(self) -> None:
        sub_dir = os.path.join(self._td.name, "sub_workspace")
        os.makedirs(sub_dir, mode=0o700)
        osc7_dir = os.path.join(self._td.name, "osc7_target")
        os.makedirs(osc7_dir, mode=0o700)

        meta = self.backend.create(
            SessionSpec(
                name="introspect1",
                cwd=self._td.name,
                provider="shell",
                runtime="native-pty",
                command=["/bin/bash", "--noprofile", "--norc"],
            )
        )
        events: list[dict[str, Any]] = []
        ev_lock = threading.Lock()

        def _on_ev(ev: dict[str, Any]) -> None:
            with ev_lock:
                events.append(ev)

        tap = in_process_tap("kore-introspect1", since_seq=0, client=self.client, on_event=_on_ev)
        try:
            res = tap.start()
            self.assertTrue(res["ok"])

            # 1. Verify KORE_PTY_NAME, KORE_SESSION, KORE_SESSION_ID, KORE_BACKEND=native-pty
            #    and that TMUX/TMUX_PANE are stripped!
            self.backend.write_atomic(
                "kore-introspect1",
                (
                    b'printf "KENV:%s|%s|%s|%s|%s|%s\\n" '
                    b'"$KORE_PTY_NAME" "$KORE_SESSION" "$KORE_SESSION_ID" '
                    b'"$KORE_BACKEND" "${TMUX:-NONE}" "${TMUX_PANE:-NONE}"'
                ),
                submit=True,
            )
            dl = time.monotonic() + 5.0
            tail = ""
            while time.monotonic() < dl:
                tail = self.backend.read_tail("kore-introspect1", lines=30)["text"]
                if "KENV:kore-introspect1|" in tail:
                    break
                time.sleep(0.05)
            expected_kenv = (
                f"KENV:kore-introspect1|kore-introspect1|{meta.entity_id}|native-pty|NONE|NONE"
            )
            self.assertIn(expected_kenv, tail)

            # 2. cd into sub_dir and launch a foreground python3 sleeper -> tcgetpgrp + /proc
            #    MUST report live_cwd=sub_dir, fg_process="python3", fg_pid != root_pid, descendants!
            self.backend.write_atomic(
                "kore-introspect1",
                f"cd {sub_dir} && python3 -c 'import time; print(\"FG_READY\", flush=True); time.sleep(15)'".encode(
                    "utf-8"
                ),
                submit=True,
            )
            dl = time.monotonic() + 5.0
            info: dict[str, Any] | None = None
            while time.monotonic() < dl:
                cand = self.client.info("kore-introspect1")
                if (
                    cand
                    and cand.get("fg_process") == "python3"
                    and os.path.realpath(str(cand.get("live_cwd") or "")) == os.path.realpath(sub_dir)
                ):
                    info = cand
                    break
                time.sleep(0.1)
            self.assertIsNotNone(info)
            assert info is not None
            self.assertEqual(info["root_pid"], meta.pid)
            self.assertNotEqual(info["fg_pid"], info["root_pid"])
            self.assertEqual(info["fg_process"], "python3")
            self.assertGreater(info["fg_start_ticks"], 0)
            self.assertTrue(any("python3" in arg for arg in info["fg_cmdline"]))
            self.assertTrue(any(d["pid"] == info["fg_pid"] for d in info["descendants"]))

            # list_sessions() also exposes live_cwd, fg_pid, fg_process, descendants
            listed = self.client.list_sessions()
            row = next(s for s in listed if s["name"] == "kore-introspect1")
            self.assertEqual(row["fg_process"], "python3")
            self.assertEqual(os.path.realpath(row["live_cwd"]), os.path.realpath(sub_dir))

            # Coalesced cwd & fg_process meta events emitted to live subscribers!
            dl = time.monotonic() + 2.0
            while time.monotonic() < dl:
                with ev_lock:
                    kinds = {e.get("kind") for e in events if e.get("type") == "meta"}
                if "cwd" in kinds and "fg_process" in kinds:
                    break
                time.sleep(0.05)
            with ev_lock:
                meta_evs = [e for e in events if e.get("type") == "meta"]
            self.assertTrue(any(e.get("kind") == "cwd" for e in meta_evs))
            self.assertTrue(any(e.get("kind") == "fg_process" and e.get("fg_process") == "python3" for e in meta_evs))

            # Interrupt sleeper, then emit OSC 7 to update live_cwd via OSC 7 tracker
            self.backend.write("kore-introspect1", b"\x03")
            time.sleep(0.2)
            self.backend.write_atomic(
                "kore-introspect1",
                f"printf '\\033]7;file://localhost{osc7_dir}\\007OSC7_DONE\\n'".encode("utf-8"),
                submit=True,
            )
            dl = time.monotonic() + 4.0
            osc_info: dict[str, Any] | None = None
            while time.monotonic() < dl:
                cand = self.client.info("kore-introspect1")
                if cand and cand.get("osc7_cwd") == osc7_dir:
                    osc_info = cand
                    break
                time.sleep(0.05)
            self.assertIsNotNone(osc_info)
            assert osc_info is not None
            self.assertEqual(osc_info["live_cwd"], osc7_dir)
        finally:
            tap.close()

    def test_legacy_daemon_attach_compat_and_stream_fallback(self) -> None:
        # Spin up a mock legacy PtyDaemon socket that REJECTS op='stream' with
        # "unknown op 'stream'" and ONLY accepts op='attach'!
        legacy_dir = os.path.join(self._td.name, "legacy_pty")
        os.makedirs(legacy_dir, mode=0o700)
        sock_path = os.path.join(legacy_dir, "daemon.sock")
        seen_ops: list[str] = []
        stop_ev = threading.Event()

        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        srv.bind(sock_path)
        srv.listen(8)
        srv.settimeout(0.2)

        def _serve_legacy() -> None:
            while not stop_ev.is_set():
                try:
                    conn, _ = srv.accept()
                except socket.timeout:
                    continue
                except OSError:
                    break
                try:
                    raw = b""
                    while b"\n" not in raw:
                        chunk = conn.recv(4096)
                        if not chunk:
                            break
                        raw += chunk
                    if not raw:
                        conn.close()
                        continue
                    req = json.loads(raw.decode("utf-8"))
                    op = str(req.get("op") or "")
                    seen_ops.append(op)
                    if op == "stream":
                        resp = {"ok": False, "error": "unknown op 'stream'"}
                        conn.sendall((json.dumps(resp) + "\n").encode("utf-8"))
                        conn.close()
                    elif op == "attach":
                        ready = {
                            "type": "ready",
                            "ok": True,
                            "name": req.get("name") or "kore-term-1",
                            "cols": 100,
                            "rows": 30,
                            "seq": 7,
                            "base_seq": 0,
                            "truncated": False,
                            "client_id": req.get("client_id") or "c-1",
                        }
                        done = {"type": "replay_done", "seq": 7}
                        conn.sendall(
                            (json.dumps(ready) + "\n" + json.dumps(done) + "\n").encode("utf-8")
                        )
                        # Keep socket open briefly until client closes
                        conn.settimeout(1.0)
                        try:
                            conn.recv(16)
                        except OSError:
                            pass
                        conn.close()
                    else:
                        conn.sendall(
                            (json.dumps({"ok": False, "error": f"unknown op {op!r}"}) + "\n").encode("utf-8")
                        )
                        conn.close()
                except Exception:  # noqa: BLE001
                    try:
                        conn.close()
                    except OSError:
                        pass

        th = threading.Thread(target=_serve_legacy, daemon=True)
        th.start()
        try:
            legacy_client = NativePtyClient(runtime_dir=legacy_dir, auto_start=False)
            # 1. Default open_stream() sends op='attach' directly -> 1 RTT success on legacy daemon!
            with legacy_client.open_stream("kore-term-1", since_seq=0) as st1:
                self.assertEqual(st1.name, "kore-term-1")
                self.assertEqual((st1.cols, st1.rows), (100, 30))
                self.assertEqual(st1.read_replay(timeout=1.0), [])
            self.assertEqual(seen_ops, ["attach"])

            # 2. Explicit prefer_op='stream' hits "unknown op 'stream'" -> transparently falls back to 'attach'!
            seen_ops.clear()
            with legacy_client.open_stream("kore-term-1", since_seq=0, prefer_op="stream") as st2:
                self.assertEqual(st2.name, "kore-term-1")
                self.assertEqual(st2.read_replay(timeout=1.0), [])
            self.assertEqual(seen_ops, ["stream", "attach"])
        finally:
            stop_ev.set()
            srv.close()
            th.join(timeout=2.0)

    def test_persistent_daemon_lock_prevents_second_daemon_split_brain(self) -> None:
        # 1. Start primary daemon + live session
        meta = self.backend.create(
            SessionSpec(
                name="lock1",
                cwd=self._td.name,
                provider="shell",
                runtime="native-pty",
                command=["/bin/bash", "--noprofile", "--norc"],
            )
        )
        self.assertTrue(meta.pid and _pid_alive(meta.pid))
        orig_sock_ino = os.stat(self.client.socket_path).st_ino
        with open(self.client.pid_path, "r", encoding="utf-8") as fh:
            orig_daemon_pid = int(fh.read().strip())

        # Persistent flock MUST be actively held by the live PtyDaemon!
        alive, holder_pid, reason = _probe_existing_daemon(self.client.runtime_dir)
        self.assertTrue(alive)
        self.assertEqual(reason, "flock")
        self.assertEqual(holder_pid, orig_daemon_pid)

        # 2. Attempting to bind a second PtyDaemon on the SAME runtime_dir MUST fail
        #    with PtyDaemonAlreadyRunningError and MUST NOT unlink daemon.sock or daemon.pid!
        dup = PtyDaemon(runtime_dir=self.rdir, state_dir=self.sdir, node_ip="127.0.0.1")
        with self.assertRaises(PtyDaemonAlreadyRunningError):
            dup.serve_forever()

        # Verify socket inode, daemon.pid, and live session are 100% intact!
        self.assertEqual(os.stat(self.client.socket_path).st_ino, orig_sock_ino)
        with open(self.client.pid_path, "r", encoding="utf-8") as fh:
            self.assertEqual(int(fh.read().strip()), orig_daemon_pid)
        self.backend.write_atomic("kore-lock1", b"echo LOCK_SURVIVED_OK", submit=True)
        time.sleep(0.25)
        tail = self.backend.read_tail("kore-lock1", lines=20)
        self.assertIn("LOCK_SURVIVED_OK", tail.get("text", ""))

    def test_ensure_daemon_never_unlinks_or_spawns_when_live_daemon_ping_times_out(self) -> None:
        # Start live daemon
        res = self.client.ensure_daemon()
        self.assertTrue(res.get("ok"))
        orig_sock_ino = os.stat(self.client.socket_path).st_ino
        with open(self.client.pid_path, "r", encoding="utf-8") as fh:
            orig_pid = int(fh.read().strip())

        # Case A: ping fails consistently (simulating busy CPU spike) -> MUST raise PtyDaemonBusyError,
        # NEVER unlink daemon.sock, and NEVER call subprocess.Popen!
        busy_cli = NativePtyClient(
            runtime_dir=self.rdir, state_dir=self.sdir, node_ip="127.0.0.1", daemon_timeout=0.8
        )
        with (
            mock.patch.object(busy_cli, "ping", side_effect=socket.timeout("busy")),
            mock.patch("kore.backends.native_pty.subprocess.Popen") as mock_popen,
        ):
            with self.assertRaises(PtyDaemonBusyError):
                busy_cli.ensure_daemon()
            mock_popen.assert_not_called()
        self.assertEqual(os.stat(self.client.socket_path).st_ino, orig_sock_ino)
        with open(self.client.pid_path, "r", encoding="utf-8") as fh:
            self.assertEqual(int(fh.read().strip()), orig_pid)

        # Case B: ping times out three times then recovers on retry -> returns ok without spawning!
        real_ping = busy_cli.ping
        calls = {"n": 0}

        def flaky_ping(timeout: float = 2.0) -> dict[str, Any]:
            calls["n"] += 1
            if calls["n"] <= 3:
                raise socket.timeout("transient load spike")
            return real_ping(timeout=timeout)

        with (
            mock.patch.object(busy_cli, "ping", side_effect=flaky_ping),
            mock.patch("kore.backends.native_pty.subprocess.Popen") as mock_popen,
        ):
            recovered = busy_cli.ensure_daemon()
            self.assertTrue(recovered.get("ok"))
            mock_popen.assert_not_called()
        self.assertEqual(os.stat(self.client.socket_path).st_ino, orig_sock_ino)

    def test_daemon_lock_not_inherited_by_pty_child_shell(self) -> None:
        # Spawn a PTY child shell, then shut down daemon with kill_sessions=False so the child
        # outlives the daemon briefly; daemon.lock MUST immediately unlock (O_CLOEXEC!).
        meta = self.backend.create(
            SessionSpec(
                name="cloexec1",
                cwd=self._td.name,
                provider="shell",
                runtime="native-pty",
                command=["/bin/sh", "-c", "sleep 20"],
            )
        )
        child_pid = meta.pid
        assert child_pid is not None
        try:
            self.assertTrue(self.client.shutdown(kill_sessions=False))
            dl = time.monotonic() + 3.0
            while time.monotonic() < dl:
                alive, _, _ = _probe_existing_daemon(self.client.runtime_dir)
                if not alive:
                    break
                time.sleep(0.05)
            alive, _, reason = _probe_existing_daemon(self.client.runtime_dir)
            self.assertFalse(alive, f"lock leaked to child process! reason={reason}")
        finally:
            try:
                os.kill(child_pid, 9)
            except OSError:
                pass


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

    def test_router_unifies_entities_path_with_pty_daemon_and_uses_block_registry(self) -> None:
        with tempfile.TemporaryDirectory(prefix="kp-unify-") as td:
            with mock.patch.dict(os.environ, {"KORE_STATE_HOME": td}):
                expected_ent_path = default_entity_registry_path()
                self.assertEqual(expected_ent_path, os.path.join(os.path.abspath(td), "entities.json"))
                self.assertEqual(default_pty_state_dir(), os.path.abspath(td))

                router = BackendRouter()
                reg = router._get_entity_registry()
                self.assertEqual(reg.path, expected_ent_path)

                # BlockTypeRegistry integration: canonical ID normalizes to type_id
                eid = router.ensure_entity_id(
                    "session", "10.0.0.2", "kore-unified", block_type="com.kore.terminal"
                )
                resolved = router.resolve_entity(eid)
                self.assertIsNotNone(resolved)
                assert resolved is not None
                self.assertEqual(resolved["block_type"], "terminal")
                self.assertEqual(router.get_block_type("com.kore.terminal"), DEFAULT_BLOCK_REGISTRY.get("terminal"))
                self.assertGreaterEqual(len(router.list_block_types()), 7)

    def test_router_recovery_snapshot_and_inspect_pty(self) -> None:
        calls: list[tuple[str, dict[str, Any]]] = []

        class FakeBridge:
            def session_lock(self, _ip: str, _name: str):
                return nullcontext()

            def node_runtime_call(self, _ip: str, op: str, params: dict[str, Any], timeout: int = 5):
                calls.append((op, dict(params)))
                if op == "pty_list":
                    return {"ok": True, "sessions": [{"name": "kore-r2", "live_cwd": "/tmp", "fg_process": "bash"}]}
                if op == "pty_recovery_snapshot":
                    return {
                        "ok": True,
                        "recovery": True,
                        "cx": 4,
                        "cy": 2,
                        "ground_state": True,
                        "viewport": "\x1b[?2026hHI\x1b[?2026l",
                    }
                if op == "pty_info":
                    return {
                        "ok": True,
                        "session": {
                            "name": "kore-r2",
                            "entity_id": "session:abc",
                            "live_cwd": "/tmp/demo",
                            "root_pid": 100,
                            "fg_pid": 200,
                            "fg_process": "claude",
                            "fg_cmdline": ["claude", "--resume", "s1"],
                            "fg_start_ticks": 98765,
                            "descendants": [{"pid": 200, "process": "claude"}],
                        },
                    }
                return {"ok": True}

        router = BackendRouter(cache=RuntimeRouteCache(ttl_s=30.0))
        br = FakeBridge()
        rec = router.recovery_snapshot_pty(br, "127.0.0.1", "kore-r2", compress=True)
        self.assertIsNotNone(rec)
        assert rec is not None
        self.assertTrue(rec["recovery"])
        self.assertEqual((rec["cx"], rec["cy"]), (4, 2))

        insp = router.inspect_pty(br, "127.0.0.1", "kore-r2")
        self.assertIsNotNone(insp)
        assert insp is not None
        self.assertEqual(insp["live_cwd"], "/tmp/demo")
        self.assertEqual(insp["fg_pid"], 200)
        self.assertEqual(insp["fg_process"], "claude")
        self.assertEqual(insp["fg_start_ticks"], 98765)
        self.assertEqual(insp["root_pid"], 100)
        self.assertEqual(len(insp["descendants"]), 1)

    def test_p2_6_router_no_neg_cache_on_failed_pty_list_and_resize_ownership(self) -> None:
        calls: list[tuple[str, dict[str, Any]]] = []
        pty_list_ok = {"val": False}

        class FakeBridge:
            def session_lock(self, _ip: str, _name: str):
                return nullcontext()

            def node_runtime_call(self, _ip: str, op: str, params: dict[str, Any], timeout: int = 5):
                calls.append((op, dict(params)))
                if op == "pty_list":
                    if not pty_list_ok["val"]:
                        return {"ok": False, "error": "daemon busy"}
                    return {"ok": True, "sessions": [{"name": "kore-r3"}]}
                if op == "pty_resize":
                    if params.get("owner") == "mob" and not params.get("force"):
                        return {
                            "ok": False,
                            "rejected": True,
                            "reason": "resize_lease_held",
                            "owner": "desk",
                            "cols": 140,
                            "rows": 42,
                        }
                    return {"ok": True, "cols": params["cols"], "rows": params["rows"]}
                if op == "pty_own_block":
                    return {"ok": True, "cols": 140, "rows": 42}
                if op == "pty_info":
                    return {"ok": True, "session": {"name": "kore-r3", "cols": 140, "rows": 42}}
                return {"ok": True}

        router = BackendRouter(cache=RuntimeRouteCache(ttl_s=30.0))
        br = FakeBridge()

        # 1. Failed pty_list (ok=False) MUST NOT negatively cache "tmux"!
        self.assertFalse(router.is_native_pty(br, "10.0.0.9", "kore-r3"))
        self.assertIsNone(router.cache.get("10.0.0.9", "kore-r3"))

        # Next call retries pty_list and succeeds once daemon recovers!
        pty_list_ok["val"] = True
        self.assertTrue(router.is_native_pty(br, "10.0.0.9", "kore-r3"))
        self.assertEqual(router.cache.get("10.0.0.9", "kore-r3"), "native-pty")

        # 2. resize_pty with owner set MUST NOT hardcode force=True!
        res_mob = router.resize_pty(br, "10.0.0.9", "kore-r3", 48, 20, owner="mob")
        self.assertIsNotNone(res_mob)
        assert res_mob is not None
        self.assertFalse(res_mob["ok"])
        self.assertTrue(res_mob.get("rejected"))
        self.assertEqual(res_mob.get("reason"), "resize_lease_held")
        self.assertEqual((res_mob["cols"], res_mob["rows"]), (140, 42))
        resize_params = [p for op, p in calls if op == "pty_resize"][-1]
        self.assertFalse(resize_params["force"])

        # 3. resize_pty with auto=True MUST NOT force resize!
        res_auto = router.resize_pty(br, "10.0.0.9", "kore-r3", 100, 30, auto=True)
        self.assertIsNotNone(res_auto)
        assert res_auto is not None
        self.assertTrue(res_auto["ok"])
        auto_params = [p for op, p in calls if op == "pty_resize"][-1]
        self.assertFalse(auto_params["force"])
        self.assertTrue(auto_params["auto"])

        # 4. resize_pty with auto=True and 0x0 disowns cleanly instead of sending invalid 0x0 pty_resize!
        calls.clear()
        res_auto0 = router.resize_pty(br, "10.0.0.9", "kore-r3", 0, 0, auto=True, owner="desk")
        self.assertIsNotNone(res_auto0)
        assert res_auto0 is not None
        self.assertTrue(res_auto0["ok"])
        self.assertEqual([op for op, _ in calls], ["pty_own_block"])
        self.assertEqual(calls[0][1]["action"], "disown")


class TestPtyDaemonRegressionFixes(unittest.TestCase):
    def test_p0_2_lock_before_state_load_and_shared_fs_nonblocking_mirror(self) -> None:
        with tempfile.TemporaryDirectory(prefix="kp-p02-") as td:
            rdir = os.path.join(td, "rt")
            gpfs_dir = os.path.join(td, "gpfs_home")
            os.makedirs(gpfs_dir, mode=0o700)
            mounts_file = os.path.join(td, "fake_mounts")
            with open(mounts_file, "w", encoding="utf-8") as fh:
                fh.write(f"gpfs_dev {os.path.realpath(gpfs_dir)} gpfs rw 0 0\n")

            # 1. PtyDaemon.__init__ MUST NOT load snapshot or touch GPFS before _acquire_daemon_lock!
            daemon = PtyDaemon(runtime_dir=rdir, state_dir=gpfs_dir, mounts_path=mounts_file)
            try:
                self.assertFalse(daemon._state_loaded)
                self.assertIsNone(daemon.entities)

                # Verify serve_forever() acquires daemon.lock STRICTLY BEFORE loading state!
                order: list[str] = []
                orig_acq = daemon._acquire_daemon_lock
                orig_load = daemon._ensure_state_loaded

                def _track_acq() -> None:
                    order.append("acquire_lock")
                    orig_acq()

                def _track_load() -> None:
                    order.append("load_state")
                    orig_load()
                    daemon._stop = True

                with (
                    mock.patch.object(daemon, "_acquire_daemon_lock", side_effect=_track_acq),
                    mock.patch.object(daemon, "_ensure_state_loaded", side_effect=_track_load),
                ):
                    daemon.serve_forever()
                self.assertGreaterEqual(len(order), 2)
                self.assertEqual(order[:2], ["acquire_lock", "load_state"])
            finally:
                daemon.cleanup()

            # 2. On shared FS (gpfs), hot state stays under runtime_dir/state and GPFS mirror
            #    writes run asynchronously on the coalescing background thread without blocking!
            daemon2 = PtyDaemon(runtime_dir=rdir, state_dir=gpfs_dir, mounts_path=mounts_file)
            try:
                daemon2._ensure_state_loaded()
                self.assertTrue(daemon2._state_on_shared_fs)
                self.assertTrue(
                    daemon2._hot_snapshot_path.startswith(os.path.join(daemon2.runtime_dir, "state"))
                )
                self.assertTrue(
                    daemon2._hot_entities_path.startswith(
                        os.path.join(os.path.dirname(daemon2.runtime_dir), "state")
                    )
                    or daemon2._hot_entities_path.startswith(os.path.join(daemon2.runtime_dir, "state"))
                )

                from kore.backends import native_pty as _npty

                orig_write = _npty._write_file_atomic_0600
                slow_started = threading.Event()
                allow_finish = threading.Event()

                def _slow_gpfs_write(path: str, data: bytes) -> None:
                    if path == daemon2.snapshot_path:
                        slow_started.set()
                        allow_finish.wait(timeout=3.0)
                    orig_write(path, data)

                with mock.patch.object(_npty, "_write_file_atomic_0600", side_effect=_slow_gpfs_write):
                    t0 = time.monotonic()
                    daemon2._flush_snapshot_now()
                    dt = time.monotonic() - t0
                    # Selector loop flush MUST return immediately even while GPFS write is stalled!
                    self.assertLess(dt, 0.25)
                    self.assertTrue(os.path.isfile(daemon2._hot_snapshot_path))
                    self.assertTrue(slow_started.wait(timeout=2.0))
                    allow_finish.set()
                    self.assertTrue(daemon2._bg_writer.flush(timeout=2.0))
                    self.assertTrue(os.path.isfile(daemon2.snapshot_path))
            finally:
                daemon2.cleanup()

    def test_p0_3_attach_replay_cap_and_read_replay_eof_propagation(self) -> None:
        # 1. >6 MiB compressible history in EventRing expands past 8 MiB in base64 JSON;
        #    max_wire_bytes=DEFAULT_ATTACH_REPLAY_MAX_BYTES MUST cap wire bytes <= 4 MiB and set truncated=True!
        ring = EventRing(max_bytes=4 * 1024 * 1024, initial_cols=120, initial_rows=36, page_size=32768)
        payload = (b"A" * 4096 + b"\n") * 16  # 65,552 bytes per chunk, highly compressible
        for i in range(110):  # ~7.2 MiB raw -> ~9.6 MiB base64 JSON!
            ring.append_output(f"CHUNK-{i:04d}-".encode("ascii") + payload)
        self.assertGreater(ring.raw_bytes, 6 * 1024 * 1024)

        evs, truncated = ring.events_since(0, max_wire_bytes=DEFAULT_ATTACH_REPLAY_MAX_BYTES)
        self.assertTrue(truncated)
        self.assertTrue(evs)
        total_wire = sum(len((json.dumps(e, ensure_ascii=False) + "\n").encode("utf-8")) for e in evs)
        self.assertLessEqual(total_wire, DEFAULT_ATTACH_REPLAY_MAX_BYTES)
        self.assertLess(total_wire, DEFAULT_STREAM_OUTBUF_MAX)
        # Tail-first: newest chunk MUST be present!
        last_bytes = base64.b64decode(evs[-1]["data_b64"])
        self.assertIn(b"CHUNK-0109-", last_bytes)

        # 2. Verify _attach_client() keeps client connected & emits seq_gap + replay_done!
        with tempfile.TemporaryDirectory(prefix="kp-p03-") as td:
            daemon = PtyDaemon(runtime_dir=os.path.join(td, "r"), state_dir=os.path.join(td, "s"))
            s_srv, s_cli = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
            try:
                daemon._ensure_state_loaded()
                sess = daemon._create_session(
                    {"name": "bigreplay", "cwd": td, "command": ["/bin/sh", "-c", "sleep 10"]}
                )
                sess.ring = ring
                s_srv.setblocking(False)
                conn = _ClientConn(s_srv)
                daemon._clients[conn.fd] = conn
                daemon._selector.register(s_srv, 1, ("client", conn))
                daemon._attach_client(conn, {"name": "kore-bigreplay", "since_seq": 0})
                # Client MUST NOT be disconnected mid-replay!
                self.assertIn(conn.fd, daemon._clients)
                self.assertLess(len(conn.out_buf), DEFAULT_STREAM_OUTBUF_MAX)
                lines = [
                    json.loads(line.decode("utf-8"))
                    for line in bytes(conn.out_buf).splitlines()
                    if line.strip()
                ]
                self.assertEqual(lines[0]["type"], "ready")
                self.assertTrue(lines[0]["truncated"])
                self.assertEqual(lines[1]["type"], "seq_gap")
                self.assertEqual(lines[-1]["type"], "replay_done")
            finally:
                try:
                    s_cli.close()
                except OSError:
                    pass
                daemon.cleanup()

        # 3. PtyStream.read_replay() propagates EOF cleanly into NativePtyTap.dead!
        s_a, s_b = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            ready = {
                "type": "ready",
                "ok": True,
                "name": "kore-eof",
                "cols": 80,
                "rows": 24,
                "seq": 3,
                "base_seq": 0,
                "truncated": False,
                "client_id": "c-eof",
            }
            stream = PtyStream(s_a, ready)
            # Peer sends one output event then closes abruptly WITHOUT replay_done!
            ev_line = (
                json.dumps(
                    {"type": "output", "seq": 3, "data_b64": base64.b64encode(b"PARTIAL").decode("ascii")}
                )
                + "\n"
            ).encode("utf-8")
            s_b.sendall(ev_line)
            s_b.close()

            cli = NativePtyClient(auto_start=False)
            with mock.patch.object(cli, "open_stream", return_value=stream):
                tap = NativePtyTap("kore-eof", client=cli)
                res = tap.start()
                self.assertTrue(res["ok"])
                self.assertEqual(res["paint"], b"PARTIAL")
                self.assertTrue(stream.eof)
                self.assertNotEqual(res["dead"], "")
                self.assertIn("closed", res["dead"])
                self.assertIsNone(tap._thread)
                tap.close()
        finally:
            try:
                s_a.close()
            except OSError:
                pass
            try:
                s_b.close()
            except OSError:
                pass

    def test_p0_4_flush_snapshot_preserves_unrestored_sessions_and_intents(self) -> None:
        with tempfile.TemporaryDirectory(prefix="kp-p04-") as td:
            rdir = os.path.join(td, "r")
            sdir = os.path.join(td, "s")
            os.makedirs(sdir, mode=0o700)
            snap_path = os.path.join(sdir, "snapshot.json")
            seed = {
                "version": 1,
                "node_ip": "127.0.0.1",
                "updated_at": time.time(),
                "sessions": {
                    "kore-keep_me": {
                        "name": "kore-keep_me",
                        "entity_id": "session:11111111111111111111",
                        "cwd": td,
                        "provider": "shell",
                        "_resume_intent_private": {
                            "pid": 1234,
                            "timestamp": int(time.time()),
                            "argv": ["claude", "--resume", "abc"],
                            "cwd": td,
                            "need": [],
                            "pid_start_ticks": 100,
                            "verified": True,
                            "resumed_once": False,
                        },
                    },
                    "kore-replace_me": {
                        "name": "kore-replace_me",
                        "entity_id": "session:22222222222222222222",
                        "cwd": td,
                        "provider": "shell",
                    },
                },
            }
            with open(snap_path, "w", encoding="utf-8") as fh:
                json.dump(seed, fh)

            daemon = PtyDaemon(runtime_dir=rdir, state_dir=sdir)
            try:
                daemon._ensure_state_loaded()
                # Creating a brand-new unrelated session flushes snapshot.json immediately
                daemon._create_session({"name": "brandnew", "cwd": td, "command": ["/bin/sh", "-c", "sleep 10"]})
                with open(snap_path, "r", encoding="utf-8") as fh:
                    after_new = json.load(fh)["sessions"]
                self.assertIn("kore-brandnew", after_new)
                self.assertIn("kore-keep_me", after_new)
                self.assertIn("_resume_intent_private", after_new["kore-keep_me"])
                self.assertEqual(after_new["kore-keep_me"]["_resume_intent_private"]["argv"], ["claude", "--resume", "abc"])
                self.assertIn("kore-replace_me", after_new)

                # Once kore-replace_me is created/restored into self._sessions and then killed+removed,
                # it is dropped from snapshot.json while kore-keep_me remains preserved!
                daemon._create_session({"name": "replace_me", "cwd": td, "command": ["/bin/sh", "-c", "sleep 10"]})
                self.assertNotIn("kore-replace_me", daemon._restored_sessions)
                daemon._kill_session("kore-replace_me", remove=True)
                with open(snap_path, "r", encoding="utf-8") as fh:
                    after_kill = json.load(fh)["sessions"]
                self.assertNotIn("kore-replace_me", after_kill)
                self.assertIn("kore-keep_me", after_kill)
                self.assertIn("_resume_intent_private", after_kill["kore-keep_me"])
            finally:
                daemon.cleanup()

    def test_p0_6_kill_terminates_job_control_fg_and_bg_pgids(self) -> None:
        with tempfile.TemporaryDirectory(prefix="kp-live-p06-") as td:
            rdir = os.path.join(td, "r")
            sdir = os.path.join(td, "s")
            cli = NativePtyClient(runtime_dir=rdir, state_dir=sdir, node_ip="127.0.0.1")
            backend = NativePtyBackend(client=cli)
            pids_file = os.path.join(td, "job_pids.txt")
            try:
                # Interactive bash with job control (-m) puts bg & fg jobs in separate pgids!
                meta = backend.create(
                    SessionSpec(
                        name="jobctl",
                        cwd=td,
                        provider="shell",
                        runtime="native-pty",
                        command=["/bin/bash", "--noprofile", "--norc", "-i", "-m"],
                    )
                )
                assert meta.pid is not None
                fg_script = os.path.join(td, "fg_trap.py")
                with open(fg_script, "w", encoding="utf-8") as fh:
                    fh.write(
                        "import os, signal, sys, time\n"
                        "signal.signal(signal.SIGHUP, signal.SIG_IGN)\n"
                        "signal.signal(signal.SIGTERM, signal.SIG_IGN)\n"
                        "with open(sys.argv[1], 'a', encoding='utf-8') as f:\n"
                        "    f.write(f'{sys.argv[2]}={os.getpid()}\\n')\n"
                        "    f.flush()\n"
                        "time.sleep(30)\n"
                    )
                # Launch background job first, then foreground job -> interactive bash (-m)
                # places each job in its own distinct process group (pgid != meta.pid)!
                backend.write_atomic(
                    "kore-jobctl",
                    f"{sys.executable} {fg_script} {pids_file} BG &".encode("utf-8"),
                    submit=True,
                )
                time.sleep(0.2)
                backend.write_atomic(
                    "kore-jobctl",
                    f"{sys.executable} {fg_script} {pids_file} FG".encode("utf-8"),
                    submit=True,
                )

                bg_pid = fg_pid = 0
                dl = time.monotonic() + 5.0
                while time.monotonic() < dl:
                    if os.path.isfile(pids_file):
                        with open(pids_file, encoding="utf-8") as fh:
                            txt = fh.read()
                        m_bg = re.search(r"BG=(\d+)", txt)
                        m_fg = re.search(r"FG=(\d+)", txt)
                        if m_bg and m_fg:
                            bg_pid = int(m_bg.group(1))
                            fg_pid = int(m_fg.group(1))
                            break
                    time.sleep(0.05)
                self.assertGreater(bg_pid, 0)
                self.assertGreater(fg_pid, 0)
                self.assertTrue(_pid_alive(bg_pid))
                self.assertTrue(_pid_alive(fg_pid))
                # Confirm job-control jobs really live in distinct process groups from root shell!
                self.assertNotEqual(os.getpgid(bg_pid), meta.pid)
                self.assertNotEqual(os.getpgid(fg_pid), meta.pid)

                self.assertTrue(cli.kill("kore-jobctl"))
                dl = time.monotonic() + 3.0
                while time.monotonic() < dl and (
                    _pid_alive(meta.pid) or _pid_alive(bg_pid) or _pid_alive(fg_pid)
                ):
                    time.sleep(0.05)
                self.assertFalse(_pid_alive(meta.pid))
                self.assertFalse(_pid_alive(bg_pid), f"background job pgid leaked: pid={bg_pid}")
                self.assertFalse(_pid_alive(fg_pid), f"foreground job pgid leaked: pid={fg_pid}")
            finally:
                for p in (bg_pid if "bg_pid" in locals() else 0, fg_pid if "fg_pid" in locals() else 0):
                    if p > 0 and _pid_alive(p):
                        try:
                            os.kill(p, 9)
                        except OSError:
                            pass
                try:
                    cli.shutdown(kill_sessions=True)
                except Exception:  # noqa: BLE001
                    pass

    def test_p1_2_create_session_no_double_close_slave_fd_on_popen_failure(self) -> None:
        with tempfile.TemporaryDirectory(prefix="kp-p12-") as td:
            daemon = PtyDaemon(runtime_dir=os.path.join(td, "r"), state_dir=os.path.join(td, "s"))
            try:
                daemon._ensure_state_loaded()
                real_openpty = os.openpty
                real_close = os.close
                opened_pair: list[tuple[int, int]] = []
                closed_fds: list[int] = []

                def _spy_openpty() -> tuple[int, int]:
                    m, s = real_openpty()
                    opened_pair.append((m, s))
                    return m, s

                def _spy_close(fd: int) -> None:
                    if opened_pair:
                        closed_fds.append(fd)
                    real_close(fd)

                with (
                    mock.patch("kore.backends.native_pty.pty.openpty", side_effect=_spy_openpty),
                    mock.patch("kore.backends.native_pty.subprocess.Popen", side_effect=OSError("exec fail")),
                    mock.patch("kore.backends.native_pty.os.close", side_effect=_spy_close),
                ):
                    with self.assertRaises(OSError):
                        daemon._create_session({"name": "failpop", "cwd": td, "command": ["/nonexistent"]})

                self.assertEqual(len(opened_pair), 1)
                m_fd, s_fd = opened_pair[0]
                self.assertEqual(closed_fds.count(m_fd), 1)
                self.assertEqual(closed_fds.count(s_fd), 1)
            finally:
                daemon.cleanup()

    def test_p1_3_hung_single_subscriber_evicted_and_reap_drain_capped(self) -> None:
        with tempfile.TemporaryDirectory(prefix="kp-p13-") as td:
            daemon = PtyDaemon(
                runtime_dir=os.path.join(td, "r"),
                state_dir=os.path.join(td, "s"),
                backpressure_evict_s=0.15,
            )
            s_srv, s_cli = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
            try:
                daemon._ensure_state_loaded()
                sess = daemon._create_session({"name": "bp1", "cwd": td, "command": ["/bin/sh", "-c", "sleep 10"]})
                s_srv.setblocking(False)
                conn = _ClientConn(s_srv)
                conn.mode = "stream"
                conn.session_name = sess.name
                conn.client_id = "hung-only"
                daemon._clients[conn.fd] = conn
                daemon._selector.register(s_srv, 1, ("client", conn))
                sess.subscribers.append(conn)

                # Push subscriber past watermark -> PTY becomes backpressured
                conn.out_buf += b"X" * (CLIENT_BACKPRESSURE_WATERMARK + 1024)
                conn.backpressured_since = time.monotonic() - 0.01
                daemon._refresh_session_backpressure(sess)
                self.assertTrue(sess.backpressured)

                # Wait past 0.15s eviction threshold and tick housekeeping -> evicted & PTY resumed!
                time.sleep(0.2)
                daemon._tick_housekeeping()
                self.assertNotIn(conn.fd, daemon._clients)
                self.assertEqual(sess.subscribers, [])
                self.assertFalse(sess.backpressured)
                # Verify master_fd is registered again for EVENT_READ!
                assert sess.master_fd is not None
                key = daemon._selector.get_key(sess.master_fd)
                self.assertTrue(key.events & 1)

                # Part 2: _reap_children() caps drain at MAX_REAP_DRAIN_BYTES (256 KiB)
                read_calls = {"n": 0, "bytes": 0}

                def _fake_read(_fd: int, size: int) -> bytes:
                    read_calls["n"] += 1
                    chunk = b"R" * size
                    read_calls["bytes"] += len(chunk)
                    return chunk

                with (
                    mock.patch.object(sess.proc, "poll", return_value=0),
                    mock.patch("kore.backends.native_pty.os.read", side_effect=_fake_read),
                ):
                    daemon._reap_children()
                self.assertLessEqual(read_calls["bytes"], MAX_REAP_DRAIN_BYTES)
                self.assertIsNone(sess.master_fd)
                self.assertEqual(sess.status, "exited")
            finally:
                try:
                    s_cli.close()
                except OSError:
                    pass
                daemon.cleanup()

    def test_p1_4_tap_pull_seq_accurate_across_geom_boundary(self) -> None:
        tap = NativePtyTap("kore-seqgeom", client=NativePtyClient(auto_start=False))
        with tap.lock:
            tap._queue.append(("data", 5, b"AAA"))
            tap._queue.append(("geom", 6, "100x30"))
            tap._queue.append(("data", 7, b"BBB"))
            tap._queued_bytes = 6
            tap.last_seq = 9  # simulates newer in-flight event in _pump()

        p1 = tap.pull(0.05)
        self.assertEqual(p1["bytes"], b"AAA")
        self.assertEqual(p1["geom"], "")
        self.assertEqual(p1["seq"], 5)

        p2 = tap.pull(0.05)
        self.assertEqual(p2["geom"], "100x30")
        self.assertEqual(p2["bytes"], b"BBB")
        self.assertEqual(p2["seq"], 7)

        p3 = tap.pull(0.01)
        self.assertEqual(p3["bytes"], b"")
        self.assertEqual(p3["seq"], 9)

    def test_p1_6_entity_registry_multiprocess_flock_reload_merge(self) -> None:
        import subprocess

        with tempfile.TemporaryDirectory(prefix="kp-p16-") as td:
            reg_path = os.path.join(td, "entities.json")
            worker_code = (
                "import json, sys\n"
                "from kore.protocols.entity_ids import EntityRegistry\n"
                "path, wid = sys.argv[1], int(sys.argv[2])\n"
                "reg = EntityRegistry(path)\n"
                "shared = reg.ensure('session', 'host/shared')\n"
                "own = [reg.ensure('session', f'host/w{wid}_{i}') for i in range(6)]\n"
                "print(json.dumps({'shared': shared, 'own': own}))\n"
            )
            env = dict(os.environ)
            env["PYTHONPATH"] = SRC_DIR
            procs = [
                subprocess.Popen(
                    [sys.executable, "-c", worker_code, reg_path, str(w)],
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                    env=env,
                )
                for w in range(6)
            ]
            shared_ids: set[str] = set()
            expected_ids: set[str] = set()
            for p in procs:
                out, err = p.communicate(timeout=15.0)
                self.assertEqual(p.returncode, 0, err)
                rec = json.loads(out.strip())
                shared_ids.add(rec["shared"])
                expected_ids.add(rec["shared"])
                expected_ids.update(rec["own"])

            # All 6 processes MUST converge on the exact same UUID for the shared key,
            # and ZERO distinct keys may be lost!
            self.assertEqual(len(shared_ids), 1)
            from kore.protocols.entity_ids import EntityRegistry

            final_reg = EntityRegistry(reg_path)
            all_ids = {e["entity_id"] for e in final_reg.list_entities("session")}
            self.assertEqual(len(all_ids), 1 + 6 * 6)
            self.assertEqual(all_ids, expected_ids)
            self.assertEqual(stat.S_IMODE(os.stat(reg_path).st_mode), 0o600)

    def test_p1_9_write_session_eio_and_write_buf_cap(self) -> None:
        import errno as _errno

        with tempfile.TemporaryDirectory(prefix="kp-p19-") as td:
            daemon = PtyDaemon(runtime_dir=os.path.join(td, "r"), state_dir=os.path.join(td, "s"))
            try:
                daemon._ensure_state_loaded()
                sess = daemon._create_session({"name": "werr", "cwd": td, "command": ["/bin/sh", "-c", "sleep 10"]})

                # 1. Buffer cap at 4 MiB raises RuntimeError("pty write buffer full")
                with self.assertRaisesRegex(RuntimeError, "write buffer full"):
                    daemon._write_session(sess.name, b"A" * (MAX_PTY_WRITE_BUF_BYTES + 1))

                # 2. EIO on os.write closes master_fd and raises RuntimeError("pty closed")!
                with mock.patch(
                    "kore.backends.native_pty.os.write",
                    side_effect=OSError(_errno.EIO, "Input/output error"),
                ):
                    with self.assertRaisesRegex(RuntimeError, "pty closed"):
                        daemon._write_session(sess.name, b"hello\n")
                self.assertIsNone(sess.master_fd)
            finally:
                daemon.cleanup()

    def test_p2_3_default_pty_socket_path_no_spurious_connect(self) -> None:
        with tempfile.TemporaryDirectory(prefix="kp-p23-") as td:
            with mock.patch("kore.backends.native_pty._unix_socket_listening") as mock_probe:
                # 1. Neither canonical nor legacy exists -> ZERO connect probes!
                canonical = os.path.join(os.path.abspath(td), "pty", "daemon.sock")
                self.assertEqual(default_pty_socket_path(td), canonical)
                mock_probe.assert_not_called()

                # 2. Canonical exists -> fast-path return with ZERO connect probes!
                os.makedirs(os.path.dirname(canonical), mode=0o700, exist_ok=True)
                with open(canonical, "w", encoding="utf-8") as fh:
                    fh.write("")
                legacy = os.path.join(os.path.abspath(td), "daemon.sock")
                with open(legacy, "w", encoding="utf-8") as fh:
                    fh.write("")
                self.assertEqual(default_pty_socket_path(td), canonical)
                mock_probe.assert_not_called()

                # 3. Canonical missing + legacy exists -> probes legacy once!
                os.unlink(canonical)
                mock_probe.return_value = True
                self.assertEqual(default_pty_socket_path(td), legacy)
                mock_probe.assert_called_once_with(legacy)

    def test_p2_5_fd_cleanup_on_already_running_and_reap_failed_ensure_daemon(self) -> None:
        import subprocess

        with tempfile.TemporaryDirectory(prefix="kp-live-p25-") as td:
            rdir = os.path.join(td, "r")
            sdir = os.path.join(td, "s")
            cli = NativePtyClient(runtime_dir=rdir, state_dir=sdir, node_ip="127.0.0.1")
            try:
                self.assertTrue(cli.ensure_daemon().get("ok"))
                fds_before = len(os.listdir("/proc/self/fd"))
                for _ in range(4):
                    dup = PtyDaemon(runtime_dir=rdir, state_dir=sdir)
                    with self.assertRaises(PtyDaemonAlreadyRunningError):
                        dup.serve_forever()
                fds_after = len(os.listdir("/proc/self/fd"))
                self.assertEqual(fds_after, fds_before, "FD leak on PtyDaemonAlreadyRunningError!")
            finally:
                try:
                    cli.shutdown(kill_sessions=True)
                except Exception:  # noqa: BLE001
                    pass

            # Failed startup in ensure_daemon() reaps early-exiting child cleanly (no zombie!)
            rdir_fail = os.path.join(td, "r_fail")
            fail_cli = NativePtyClient(
                runtime_dir=rdir_fail, state_dir=sdir, daemon_timeout=5.0
            )
            spawned: list[subprocess.Popen] = []
            real_popen = subprocess.Popen

            def _failing_popen(*_args: Any, **_kwargs: Any) -> subprocess.Popen:
                p = real_popen([sys.executable, "-c", "import sys; sys.exit(42)"])
                spawned.append(p)
                return p

            t0 = time.monotonic()
            with mock.patch("kore.backends.native_pty.subprocess.Popen", side_effect=_failing_popen):
                with self.assertRaises(RuntimeError):
                    fail_cli.ensure_daemon()
            dt = time.monotonic() - t0
            self.assertLess(dt, 2.0, "ensure_daemon should fail promptly when child exits non-zero")
            self.assertEqual(len(spawned), 1)
            self.assertEqual(spawned[0].returncode, 42)
            self.assertFalse(_pid_alive(spawned[0].pid))

    def test_p2_6_client_snapshot_forwards_include_scrollback_false(self) -> None:
        with tempfile.TemporaryDirectory(prefix="kp-live-p26-") as td:
            rdir = os.path.join(td, "r")
            sdir = os.path.join(td, "s")
            cli = NativePtyClient(runtime_dir=rdir, state_dir=sdir, node_ip="127.0.0.1")
            backend = NativePtyBackend(client=cli)
            try:
                backend.create(
                    SessionSpec(
                        name="sb1",
                        cwd=td,
                        provider="shell",
                        runtime="native-pty",
                        cols=80,
                        rows=8,
                        command=["/bin/sh", "-c", "for i in $(seq 1 40); do echo LINE_$i; done; sleep 10"],
                    )
                )
                dl = time.monotonic() + 5.0
                while time.monotonic() < dl:
                    t = backend.read_tail("kore-sb1", lines=5)["text"]
                    if "LINE_40" in t:
                        break
                    time.sleep(0.05)

                snap_full = cli.snapshot("kore-sb1", compress=False, include_scrollback=True)
                snap_vp = cli.snapshot("kore-sb1", compress=False, include_scrollback=False)
                self.assertTrue(snap_full["ok"])
                self.assertTrue(snap_vp["ok"])
                self.assertNotEqual(snap_full["scrollback"], "")
                self.assertEqual(snap_vp["scrollback"], "")
            finally:
                try:
                    cli.shutdown(kill_sessions=True)
                except Exception:  # noqa: BLE001
                    pass

    def test_pr_fix_attach_client_ready_always_before_resize_on_reclaim(self) -> None:
        with tempfile.TemporaryDirectory(prefix="kp-pr-att-") as td:
            daemon = PtyDaemon(runtime_dir=os.path.join(td, "r"), state_dir=os.path.join(td, "s"))
            s_srv1, s_cli1 = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
            s_srv2, s_cli2 = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
            try:
                daemon._ensure_state_loaded()
                sess = daemon._create_session(
                    {
                        "name": "reclaimord",
                        "cwd": td,
                        "cols": 80,
                        "rows": 24,
                        "command": ["/bin/sh", "-c", "sleep 15"],
                    }
                )
                # Desktop takes ownership at 140x42, then disconnects (starts 60s grace)
                daemon._own_block(sess.name, client_id="desk-1", action="take", cols=140, rows=42)
                daemon._client_disconnect("desk-1", grace_s=60.0)
                # Mobile attaches and resizes to 80x24
                s_srv1.setblocking(False)
                mob_conn = _ClientConn(s_srv1)
                daemon._clients[mob_conn.fd] = mob_conn
                daemon._selector.register(s_srv1, 1, ("client", mob_conn))
                daemon._attach_client(mob_conn, {"name": sess.name, "client_id": "mob-1", "since_seq": 0})
                mob_conn.out_buf.clear()
                daemon._own_block(sess.name, client_id="mob-1", action="request", cols=80, rows=24)
                mob_conn.out_buf.clear()

                # Desktop reconnects via _attach_client -> triggers reclaim resize to 140x42!
                s_srv2.setblocking(False)
                desk_conn = _ClientConn(s_srv2)
                daemon._clients[desk_conn.fd] = desk_conn
                daemon._selector.register(s_srv2, 1, ("client", desk_conn))
                daemon._attach_client(desk_conn, {"name": sess.name, "client_id": "desk-1", "since_seq": 0})

                desk_lines = [
                    json.loads(line.decode("utf-8"))
                    for line in bytes(desk_conn.out_buf).splitlines()
                    if line.strip()
                ]
                self.assertTrue(desk_lines)
                # CRITICAL: `ready` MUST ALWAYS be the very first message (never `resize` before `ready`)!
                self.assertEqual(desk_lines[0]["type"], "ready")
                self.assertEqual((desk_lines[0]["cols"], desk_lines[0]["rows"]), (140, 42))
                self.assertEqual(desk_lines[-1]["type"], "replay_done")
                # Already-attached mobile subscriber still received the live resize broadcast
                mob_lines = [
                    json.loads(line.decode("utf-8"))
                    for line in bytes(mob_conn.out_buf).splitlines()
                    if line.strip()
                ]
                self.assertTrue(any(ev.get("type") == "resize" and ev.get("cols") == 140 for ev in mob_lines))
            finally:
                for sk in (s_cli1, s_cli2):
                    try:
                        sk.close()
                    except OSError:
                        pass
                daemon.cleanup()

    def test_pr_fix_tap_start_trim_sets_truncated_and_since_seq_gt_ring_seq_resets_last_seq(self) -> None:
        # 1. Default in_process_tap & BackendRouter.in_process_tap max_bytes == 4 MiB
        t_default = in_process_tap("kore-dummy", client=NativePtyClient(auto_start=False))
        self.assertEqual(t_default.max_bytes, DEFAULT_ATTACH_REPLAY_MAX_BYTES)
        r_tap = BackendRouter().in_process_tap("kore-dummy")
        self.assertEqual(r_tap.max_bytes, DEFAULT_ATTACH_REPLAY_MAX_BYTES)

        # 2. EventRing.events_since(since_seq > self.seq) MUST set truncated=True
        ring = EventRing(max_bytes=65536)
        ring.append_output(b"hello")
        ring.append_output(b"world")
        self.assertEqual(ring.seq, 2)
        evs, trunc = ring.events_since(500)
        self.assertEqual(evs, [])
        self.assertTrue(trunc)
        evs2, trunc2 = ring.events_since(500, max_wire_bytes=65536)
        self.assertEqual(evs2, [])
        self.assertTrue(trunc2)

        # 3. NativePtyTap.start() with len(paint) > max_bytes sets truncated=True & seq_gap
        s_a, s_b = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            ready = {
                "type": "ready",
                "ok": True,
                "name": "kore-trim",
                "cols": 80,
                "rows": 24,
                "seq": 2,
                "base_seq": 0,
                "truncated": False,
                "client_id": "c-trim",
            }
            stream = PtyStream(s_a, ready)
            big = b"Z" * 8192
            s_b.sendall(
                (
                    json.dumps({"type": "output", "seq": 2, "data_b64": base64.b64encode(big).decode("ascii")})
                    + "\n"
                    + json.dumps({"type": "replay_done", "seq": 2})
                    + "\n"
                ).encode("utf-8")
            )
            cli = NativePtyClient(auto_start=False)
            with mock.patch.object(cli, "open_stream", return_value=stream):
                tap = NativePtyTap("kore-trim", max_bytes=2048, client=cli)
                res = tap.start()
                self.assertTrue(res["ok"])
                self.assertLessEqual(len(res["paint"]), 2048)
                self.assertTrue(res["truncated"])
                self.assertIsNotNone(res["seq_gap"])
                tap.close()
        finally:
            for sk in (s_a, s_b):
                try:
                    sk.close()
                except OSError:
                    pass

        # 4. NativePtyTap.start() with since_seq > ready.seq (recreated session) resets last_seq to ready.seq
        s_c, s_d = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            ready_re = {
                "type": "ready",
                "ok": True,
                "name": "kore-recreated",
                "cols": 80,
                "rows": 24,
                "seq": 3,
                "base_seq": 3,
                "truncated": True,
                "client_id": "c-re",
            }
            stream_re = PtyStream(s_c, ready_re)
            s_d.sendall(
                (
                    json.dumps({"type": "seq_gap", "requested_seq": 5000, "base_seq": 3, "seq": 3})
                    + "\n"
                    + json.dumps({"type": "replay_done", "seq": 3})
                    + "\n"
                ).encode("utf-8")
            )
            cli_re = NativePtyClient(auto_start=False)
            with mock.patch.object(cli_re, "open_stream", return_value=stream_re):
                tap_re = NativePtyTap("kore-recreated", since_seq=5000, client=cli_re)
                res_re = tap_re.start()
                self.assertTrue(res_re["ok"])
                self.assertTrue(res_re["truncated"])
                self.assertEqual(res_re["seq"], 3)
                self.assertEqual(tap_re.last_seq, 3)
                tap_re.close()
        finally:
            for sk in (s_c, s_d):
                try:
                    sk.close()
                except OSError:
                    pass

    def test_pr_fix_startup_bind_before_gpfs_seed_and_cached_kore_bin_dir(self) -> None:
        with tempfile.TemporaryDirectory(prefix="kp-pr-start-") as td:
            rdir = os.path.join(td, "rt")
            gpfs_dir = os.path.join(td, "gpfs_home")
            os.makedirs(gpfs_dir, mode=0o700)
            mounts_file = os.path.join(td, "fake_mounts")
            with open(mounts_file, "w", encoding="utf-8") as fh:
                fh.write(f"gpfs_dev {os.path.realpath(gpfs_dir)} gpfs rw 0 0\n")

            # 1. serve_forever() MUST run acquire_lock -> bind_socket -> load_state strictly in order!
            daemon = PtyDaemon(
                runtime_dir=rdir,
                state_dir=gpfs_dir,
                mounts_path=mounts_file,
                gpfs_seed_timeout_s=0.05,
            )
            try:
                order: list[str] = []
                orig_acq = daemon._acquire_daemon_lock
                orig_bind = daemon._bind_socket
                orig_load = daemon._ensure_state_loaded

                def _t_acq() -> None:
                    order.append("acquire_lock")
                    orig_acq()

                def _t_bind() -> None:
                    order.append("bind_socket")
                    orig_bind()

                def _t_load() -> None:
                    order.append("load_state")
                    orig_load()
                    daemon._stop = True

                with (
                    mock.patch.object(daemon, "_acquire_daemon_lock", side_effect=_t_acq),
                    mock.patch.object(daemon, "_bind_socket", side_effect=_t_bind),
                    mock.patch.object(daemon, "_ensure_state_loaded", side_effect=_t_load),
                ):
                    daemon.serve_forever()
                self.assertEqual(order[:3], ["acquire_lock", "bind_socket", "load_state"])
            finally:
                daemon.cleanup()

            # 2. Stalled GPFS cold-start seed MUST NOT block _ensure_state_loaded() past gpfs_seed_timeout_s!
            from kore.protocols import entity_ids as _eids

            unblock = threading.Event()

            def _stalled_read(_path: str, *, timeout_s: float = 0.25) -> bytes | None:
                unblock.wait(timeout=timeout_s)
                return None

            daemon2 = PtyDaemon(
                runtime_dir=os.path.join(td, "rt2"),
                state_dir=gpfs_dir,
                mounts_path=mounts_file,
                gpfs_seed_timeout_s=0.05,
            )
            try:
                from kore.backends import native_pty as _npty

                with (
                    mock.patch.object(_eids, "_read_bytes_bounded", side_effect=_stalled_read),
                    mock.patch.object(_npty, "_read_bytes_bounded", side_effect=_stalled_read),
                ):
                    t0 = time.monotonic()
                    daemon2._ensure_state_loaded()
                    dt = time.monotonic() - t0
                self.assertLess(dt, 0.5)

                # 3. _create_session() MUST NOT call shutil.which() per session (cached at startup!)
                with mock.patch("shutil.which", side_effect=AssertionError("shutil.which called per session!")):
                    with mock.patch.dict(os.environ, {}, clear=False):
                        os.environ.pop("KORE_BIN_DIR", None)
                        sess = daemon2._create_session(
                            {"name": "cachedbin", "cwd": td, "command": ["/bin/sh", "-c", "sleep 5"]}
                        )
                        self.assertEqual(sess.name, "kore-cachedbin")
            finally:
                unblock.set()
                daemon2.cleanup()

    def test_pr_fix_duplicate_kill_dedup_identity_check_and_exited_subscriber_close(self) -> None:
        with tempfile.TemporaryDirectory(prefix="kp-pr-kill-") as td:
            daemon = PtyDaemon(runtime_dir=os.path.join(td, "r"), state_dir=os.path.join(td, "s"))
            s_a1, s_a2 = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
            s_b1, s_b2 = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
            s_sub1, s_sub2 = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
            try:
                daemon._ensure_state_loaded()
                # 1. Duplicate concurrent kills deduplicate & deliver replies to BOTH callers!
                sess = daemon._create_session(
                    {
                        "name": "dupkeep",
                        "cwd": td,
                        "command": [
                            "/bin/sh",
                            "-c",
                            "trap '' HUP TERM; echo TRAP_READY; sleep 20",
                        ],
                    }
                )
                # Wait until child has actually installed its HUP/TERM traps before killing!
                dl_ready = time.monotonic() + 3.0
                got_ready = b""
                while time.monotonic() < dl_ready and b"TRAP_READY" not in got_ready:
                    assert sess.master_fd is not None
                    try:
                        chunk = os.read(sess.master_fd, 4096)
                        if chunk:
                            got_ready += chunk
                    except BlockingIOError:
                        time.sleep(0.01)
                self.assertIn(b"TRAP_READY", got_ready)
                s_a1.setblocking(False)
                s_b1.setblocking(False)
                conn_a = _ClientConn(s_a1)
                conn_b = _ClientConn(s_b1)
                daemon._clients[conn_a.fd] = conn_a
                daemon._clients[conn_b.fd] = conn_b
                daemon._selector.register(s_a1, 1, ("client", conn_a))
                daemon._selector.register(s_b1, 1, ("client", conn_b))

                daemon._start_kill_sessions_parallel(
                    [sess.name],
                    remove=True,
                    grace_s=0.1,
                    reply_conn=conn_a,
                    reply_builder=lambda r, n=sess.name: {"ok": bool(r.get(n)), "caller": "A"},
                )
                daemon._start_kill_sessions_parallel(
                    [sess.name],
                    remove=True,
                    grace_s=0.1,
                    reply_conn=conn_b,
                    reply_builder=lambda r, n=sess.name: {"ok": bool(r.get(n)), "caller": "B"},
                )
                # MUST be deduplicated into a single pending kill job!
                self.assertEqual(len(daemon._pending_kills), 1)
                self.assertEqual(len(daemon._pending_kills[0].waiters), 2)

                dl = time.monotonic() + 3.0
                while daemon._pending_kills and time.monotonic() < dl:
                    daemon._tick_pending_kills()
                    time.sleep(0.01)
                self.assertFalse(daemon._pending_kills)
                reply_a = json.loads(bytes(conn_a.out_buf).decode("utf-8").strip())
                reply_b = json.loads(bytes(conn_b.out_buf).decode("utf-8").strip())
                self.assertEqual(reply_a, {"ok": True, "caller": "A"})
                self.assertEqual(reply_b, {"ok": True, "caller": "B"})

                # 2. Identity check in _finalize_killed_session() NEVER pops a replaced session!
                import signal as _signal

                old_s = daemon._create_session(
                    {"name": "reused", "cwd": td, "command": ["/bin/sh", "-c", "sleep 10"]}
                )
                try:
                    sentinel_obj = object()
                    daemon._sessions[old_s.name] = sentinel_obj  # type: ignore[assignment]
                    daemon._finalize_killed_session(old_s, remove=True)
                    self.assertIs(daemon._sessions.get(old_s.name), sentinel_obj)
                    daemon._sessions.pop(old_s.name, None)
                finally:
                    try:
                        os.killpg(old_s.pgid, _signal.SIGKILL)
                    except OSError:
                        pass
                    try:
                        old_s.proc.wait(timeout=1.0)
                    except Exception:  # noqa: BLE001
                        pass

                # 3. Exited subscriber with empty out_buf MUST be closed immediately (no FD leak!)
                ex_s = daemon._create_session(
                    {"name": "exitedsub", "cwd": td, "command": ["/bin/sh", "-c", "exit 0"]}
                )
                ex_s.proc.wait(timeout=2.0)
                ex_s.status = "exited"
                s_sub1.setblocking(False)
                sub_conn = _ClientConn(s_sub1)
                daemon._clients[sub_conn.fd] = sub_conn
                daemon._selector.register(s_sub1, 1, ("client", sub_conn))
                ex_s.subscribers.append(sub_conn)
                self.assertEqual(len(sub_conn.out_buf), 0)
                daemon._finalize_killed_session(ex_s, remove=True)
                self.assertNotIn(sub_conn.fd, daemon._clients)
            finally:
                for sk in (s_a1, s_a2, s_b1, s_b2, s_sub1, s_sub2):
                    try:
                        sk.close()
                    except OSError:
                        pass
                daemon.cleanup()

    def test_pr_fix_router_host_local_entity_registry_with_async_gpfs_mirror(self) -> None:
        from kore.protocols.entity_ids import (
            AsyncEntityMirror,
            EntityRegistry,
            default_local_entity_registry_path,
        )

        with tempfile.TemporaryDirectory(prefix="kp-pr-ent-") as td:
            rdir = os.path.join(td, "rt")
            gpfs_dir = os.path.join(td, "gpfs_home")
            os.makedirs(gpfs_dir, mode=0o700)
            mounts_file = os.path.join(td, "fake_mounts")
            with open(mounts_file, "w", encoding="utf-8") as fh:
                fh.write(f"gpfs_dev {os.path.realpath(gpfs_dir)} gpfs rw 0 0\n")

            mirror = AsyncEntityMirror()
            try:
                with mock.patch.dict(os.environ, {"KORE_STATE_HOME": gpfs_dir}):
                    router = BackendRouter(
                        runtime_dir=rdir, mounts_path=mounts_file, entity_mirror=mirror
                    )
                    reg = router._get_entity_registry()
                    expected_local = default_local_entity_registry_path(pty_runtime_dir(rdir))
                    self.assertEqual(reg.path, expected_local)
                    self.assertFalse(reg.path.startswith(gpfs_dir))

                    # Verify PtyDaemon resolves the EXACT same host-local entities.json path!
                    daemon = PtyDaemon(runtime_dir=rdir, state_dir=gpfs_dir, mounts_path=mounts_file)
                    try:
                        daemon._ensure_state_loaded()
                        self.assertEqual(daemon._hot_entities_path, expected_local)
                    finally:
                        daemon.cleanup()

                    # Verify hot ensure_entity_id() never blocks on slow GPFS mirror!
                    orig_merge = EntityRegistry.merge_entries_to_file
                    mirror_started = threading.Event()
                    allow_mirror = threading.Event()

                    def _slow_merge(path: str, entries: dict[str, Any]) -> None:
                        mirror_started.set()
                        allow_mirror.wait(timeout=3.0)
                        orig_merge(path, entries)

                    with mock.patch.object(
                        EntityRegistry, "merge_entries_to_file", side_effect=_slow_merge
                    ):
                        t0 = time.monotonic()
                        eid = router.ensure_entity_id("session", "10.0.0.5", "kore-fast")
                        dt = time.monotonic() - t0
                        self.assertLess(dt, 0.25)
                        self.assertTrue(eid.startswith("session:"))
                        self.assertTrue(os.path.isfile(expected_local))
                        self.assertTrue(mirror_started.wait(timeout=2.0))
                        allow_mirror.set()
                        self.assertTrue(mirror.flush(timeout=2.0))

                    # Verify entity was durably mirrored to sharded GPFS entities.json
                    durable_dir = daemon.state_dir
                    durable_ent = os.path.join(durable_dir, "entities.json")
                    self.assertTrue(os.path.isfile(durable_ent))
                    durable_reg = EntityRegistry(durable_ent)
                    self.assertEqual(durable_reg.key_to_id("session", "10.0.0.5/kore-fast"), eid)
            finally:
                mirror.stop(flush=False)


if __name__ == "__main__":
    unittest.main()
