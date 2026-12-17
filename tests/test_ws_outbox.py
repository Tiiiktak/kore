"""Unit tests for Kore's Non-Blocking Priority WebSocket Outbox (`ws_outbox.py`).

Pure Python stdlib (`unittest.TestCase`). Verifies:
- Strict 4-tier priority (`P0 pong` preempts `P1`, `P2` stdout floods, and `P3` events)
- Fast vectorized `ws_xor_mask` byte-for-byte parity across edge & multi-slab lengths
- Atomic `ws_closed` guard guaranteeing ZERO frames emitted after RFC 6455 `CLOSE` (0x8)
- Slow terminal backpressure coalescing into `needs_recovery` WITHOUT killing WS (`4008`)
- `term_pause` / `term_resume` credit flow control without tearing down subscriptions
- Socket hardening (`TCP_NODELAY = 1`, `SO_KEEPALIVE = 1`)
"""
from __future__ import annotations

import json
import os
import secrets
import socket
import struct
import sys
import threading
import time
import unittest

_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
_SRC = os.path.join(_ROOT, "src")
if _SRC not in sys.path:
    sys.path.insert(0, _SRC)

from kore.workbench.ws_outbox import (  # noqa: E402
    PRIO_BACKGROUND_TERM,
    PRIO_CONTROL_EVENTS,
    PRIO_CRITICAL,
    PRIO_FOCUSED_TERM,
    WsOutbox,
    _force_close_ws_socket,
    classify_json_priority,
    configure_ws_socket,
    ws_xor_mask,
)


def _decode_wire_frame(wire: bytes) -> tuple[int, bytes]:
    """Decode one unmasked server->client RFC 6455 frame."""
    opcode = wire[0] & 0x0F
    ln = wire[1] & 0x7F
    off = 2
    if ln == 126:
        ln = int.from_bytes(wire[2:4], "big")
        off = 4
    elif ln == 127:
        ln = int.from_bytes(wire[2:10], "big")
        off = 10
    return opcode, wire[off:off + ln]


class TestWsOutbox(unittest.TestCase):
    def test_fast_xor_mask_parity_all_edge_lengths(self) -> None:
        lengths = (0, 1, 2, 3, 4, 5, 7, 15, 64, 1023, 65535, 65536, 65537, 131075)
        for ln in lengths:
            data = secrets.token_bytes(ln)
            mask = secrets.token_bytes(4)
            expected = bytes(data[i] ^ mask[i & 3] for i in range(ln))
            got = ws_xor_mask(data, mask)
            self.assertEqual(got, expected, f"XOR mismatch at length={ln}")
            # Round-trip unmasking must recover original bytes
            self.assertEqual(ws_xor_mask(got, mask), data)

        with self.assertRaises(ValueError):
            ws_xor_mask(b"abc", b"\x01\x02")

    def test_p0_pong_preempts_p2_stdout_flood_and_p3_events(self) -> None:
        gate = threading.Event()
        first_started = threading.Event()
        sent: list[tuple[int, bytes]] = []

        def gated_send(wire: bytes) -> None:
            op, payload = _decode_wire_frame(wire)
            if not first_started.is_set():
                first_started.set()
                gate.wait(5.0)
            sent.append((op, payload))

        ob = WsOutbox(send_fn=gated_send, term_sub_high_water=1024 * 1024, total_term_budget=4 * 1024 * 1024)
        try:
            # First frame parks inside gated_send so subsequent frames queue up deterministically
            ob.enqueue_json({"t": "hello", "seq": 0}, priority=PRIO_CRITICAL)
            self.assertTrue(first_started.wait(2.0))

            # Enqueue P3 control events and a 60-frame P2 background stdout flood BEFORE P0 pong
            for i in range(5):
                ob.enqueue_json({"t": "roster_update", "seq": i})
            ob.set_focused("bg-pane", False)
            for i in range(60):
                ob.enqueue_term("bg-pane", f"BG-{i}".encode("ascii"), opcode=0x2)
            ob.set_focused("fg-pane", True)
            ob.enqueue_term("fg-pane", b"FG-0", opcode=0x2)
            # Enqueue P0 pong LAST -> must jump ahead of P1, all 60 P2 frames, and all P3 frames!
            ob.enqueue_json({"t": "pong", "ts": 12345})

            gate.set()
            self.assertTrue(ob.flush(timeout=3.0))
        finally:
            ob.abort()

        # Index 0 is the initial hello that was in-flight; index 1 MUST be P0 pong!
        self.assertGreaterEqual(len(sent), 68)
        self.assertEqual(json.loads(sent[0][1].decode("utf-8"))["t"], "hello")
        self.assertEqual(json.loads(sent[1][1].decode("utf-8"))["t"], "pong")
        # Index 2 MUST be P1 focused terminal frame!
        self.assertEqual(sent[2], (0x2, b"FG-0"))
        # Next 60 frames MUST be P2 background terminal frames!
        for i in range(60):
            self.assertEqual(sent[3 + i], (0x2, f"BG-{i}".encode("ascii")))
        # Final 5 frames MUST be P3 control events!
        for i in range(5):
            ev = json.loads(sent[63 + i][1].decode("utf-8"))
            self.assertEqual(ev["t"], "roster_update")
            self.assertEqual(ev["seq"], i)

        st = ob.stats()
        self.assertEqual(st["p0_sent"], 2)
        self.assertEqual(st["p1_sent"], 1)
        self.assertEqual(st["p2_sent"], 60)
        self.assertEqual(st["p3_sent"], 5)

    def test_ws_closed_atomic_guard_zero_frames_after_close(self) -> None:
        sent: list[tuple[int, bytes]] = []
        sent_mu = threading.Lock()

        def record_send(wire: bytes) -> None:
            op, payload = _decode_wire_frame(wire)
            with sent_mu:
                sent.append((op, payload))
            time.sleep(0.0005)

        ob = WsOutbox(send_fn=record_send)
        stop_prod = threading.Event()

        def producer(tid: int) -> None:
            i = 0
            while not stop_prod.is_set() and i < 200:
                ob.enqueue_json({"t": "pong" if (i % 4 == 0) else "projection_update", "tid": tid, "i": i})
                ob.enqueue_term(f"sub-{tid}", f"chunk-{i}".encode("ascii"), opcode=0x2)
                i += 1

        threads = [threading.Thread(target=producer, args=(t,), daemon=True) for t in range(4)]
        for t in threads:
            t.start()
        time.sleep(0.02)
        ob.close(1000, "clean_shutdown", wait_s=2.0)
        stop_prod.set()
        for t in threads:
            t.join(timeout=2.0)

        # Post-close enqueue calls MUST all return False and emit nothing
        self.assertFalse(ob.enqueue_json({"t": "pong", "ts": 999}))
        self.assertFalse(ob.enqueue_term("sub-0", b"late", opcode=0x2))

        with sent_mu:
            close_indices = [idx for idx, (op, _pl) in enumerate(sent) if op == 0x8]
            self.assertEqual(len(close_indices), 1, f"expected exactly 1 CLOSE frame, got {close_indices}")
            close_idx = close_indices[0]
            self.assertEqual(close_idx, len(sent) - 1, "ZERO frames may follow RFC 6455 CLOSE")
            code = struct.unpack("!H", sent[close_idx][1][:2])[0]
            self.assertEqual(code, 1000)

    def test_slow_term_marks_needs_recovery_instead_of_killing_ws(self) -> None:
        gate = threading.Event()
        parked = threading.Event()
        recovery_notified: list[str] = []
        sent: list[tuple[int, bytes]] = []

        def slow_send(wire: bytes) -> None:
            op, payload = _decode_wire_frame(wire)
            if not parked.is_set():
                parked.set()
                gate.wait(5.0)
            sent.append((op, payload))

        ob = WsOutbox(
            send_fn=slow_send,
            term_sub_high_water=4096,
            term_sub_low_water=1024,
            total_term_budget=16384,
            on_needs_recovery=recovery_notified.append,
        )
        try:
            ob.enqueue_json({"t": "hello"}, priority=PRIO_CRITICAL)
            self.assertTrue(parked.wait(2.0))

            # Flood background terminal sub well past 4 KiB high-water mark
            ob.set_focused("slow-bg", False)
            for _ in range(20):
                ok = ob.enqueue_term("slow-bg", b"X" * 1024, opcode=0x2)
                self.assertTrue(ok, "slow terminal backpressure must NOT kill the WS")

            # WS MUST remain open and healthy; slow-bg MUST be flagged needs_recovery
            self.assertFalse(ob.closed)
            self.assertTrue(ob.needs_recovery("slow-bg"))
            self.assertIn("slow-bg", recovery_notified)
            self.assertGreater(ob.stats()["dropped_term_frames"], 0)

            # P0 pong MUST still enqueue and deliver immediately ahead of everything!
            self.assertTrue(ob.enqueue_json({"t": "pong", "ts": 777}))
            gate.set()
            self.assertTrue(ob.flush(timeout=3.0))

            # Verify pong was delivered & slow-bg is now ready for recovery_paint
            self.assertEqual(json.loads(sent[1][1].decode("utf-8"))["t"], "pong")
            self.assertTrue(ob.is_recovery_ready("slow-bg"))

            # Emitting a recovery snapshot clears needs_recovery cleanly
            self.assertTrue(ob.enqueue_term("slow-bg", b"SNAPSHOT", opcode=0x2, is_snapshot=True))
            self.assertFalse(ob.needs_recovery("slow-bg"))
            self.assertTrue(ob.flush(timeout=2.0))
        finally:
            ob.abort()

    def test_term_pause_and_resume_flow_control(self) -> None:
        sent: list[tuple[int, bytes]] = []
        ob = WsOutbox(send_fn=lambda w: sent.append(_decode_wire_frame(w)))
        try:
            ob.set_paused("s1", True)
            self.assertTrue(ob.is_paused("s1"))
            # Live data emitted while paused is dropped and records needs_recovery without closing WS
            self.assertTrue(ob.enqueue_term("s1", b"hidden-burst-1", opcode=0x2))
            self.assertTrue(ob.enqueue_term("s1", b"hidden-burst-2", opcode=0x2))
            self.assertFalse(ob.closed)
            self.assertTrue(ob.needs_recovery("s1"))
            self.assertFalse(ob.is_recovery_ready("s1"))  # still paused!

            # Resume -> reports needs_recovery=True and is_recovery_ready=True
            need_rec = ob.set_paused("s1", False)
            self.assertTrue(need_rec)
            self.assertTrue(ob.is_recovery_ready("s1"))
            self.assertEqual(len(sent), 0)  # none of the hidden bursts were transmitted
        finally:
            ob.abort()

    def test_classify_json_priority_and_socket_hardening(self) -> None:
        self.assertEqual(classify_json_priority({"t": "pong"}), PRIO_CRITICAL)
        self.assertEqual(classify_json_priority({"t": "hello"}), PRIO_CRITICAL)
        self.assertEqual(classify_json_priority({"t": "welcome"}), PRIO_CRITICAL)
        self.assertEqual(classify_json_priority({"t": "term_input_ack"}), PRIO_CRITICAL)
        self.assertEqual(classify_json_priority({"t": "own_block_update"}), PRIO_CRITICAL)
        self.assertEqual(classify_json_priority({"t": "roster_update"}), PRIO_CONTROL_EVENTS)
        self.assertEqual(classify_json_priority({"t": "projection_update"}), PRIO_CONTROL_EVENTS)
        self.assertEqual(classify_json_priority({"t": "chat_delta"}), PRIO_CONTROL_EVENTS)
        self.assertEqual(classify_json_priority({"t": "activity_update"}), PRIO_CONTROL_EVENTS)

        # Verify TCP_NODELAY & SO_KEEPALIVE on a real loopback TCP socket
        srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        srv.bind(("127.0.0.1", 0))
        srv.listen(1)
        port = srv.getsockname()[1]
        cli = socket.create_connection(("127.0.0.1", port), timeout=2.0)
        peer, _ = srv.accept()
        try:
            configure_ws_socket(peer, send_timeout_s=10.0, user_timeout_ms=20000)
            self.assertEqual(peer.getsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY), 1)
            self.assertNotEqual(peer.getsockopt(socket.SOL_SOCKET, socket.SO_KEEPALIVE), 0)
        finally:
            peer.close()
            cli.close()
            srv.close()

    def test_force_close_ws_socket_calls_shutdown_before_close(self) -> None:
        calls: list[str] = []

        class _FakeSock:
            def shutdown(self, how: int) -> None:
                calls.append(f"shutdown:{how}")

            def close(self) -> None:
                calls.append("close")

        _force_close_ws_socket(_FakeSock())
        self.assertEqual(calls, [f"shutdown:{socket.SHUT_RDWR}", "close"])

        # OSError from shutdown must be ignored and close() must still run
        calls2: list[str] = []

        class _ErrSock:
            def shutdown(self, _how: int) -> None:
                calls2.append("shutdown_err")
                raise OSError("already disconnected")

            def close(self) -> None:
                calls2.append("close")

        _force_close_ws_socket(_ErrSock())
        self.assertEqual(calls2, ["shutdown_err", "close"])

    def test_stalled_writer_defers_recovery_ready_until_drain_and_cooldown(self) -> None:
        gate = threading.Event()
        parked = threading.Event()
        sent: list[tuple[int, bytes]] = []

        def gated_send(wire: bytes) -> None:
            op, payload = _decode_wire_frame(wire)
            if not parked.is_set():
                parked.set()
                gate.wait(5.0)
            sent.append((op, payload))

        ob = WsOutbox(
            send_fn=gated_send,
            term_sub_high_water=4096,
            term_sub_low_water=1024,
            total_term_budget=16384,
            recovery_cooldown_s=0.25,
        )
        try:
            ob.enqueue_json({"t": "hello"}, priority=PRIO_CRITICAL)
            self.assertTrue(parked.wait(2.0))

            # Overflow while writer is stalled inside gated_send
            for _ in range(10):
                ob.enqueue_term("s-stall", b"A" * 1024, opcode=0x2)

            self.assertTrue(ob.needs_recovery("s-stall"))
            # MUST NOT be recovery-ready while writer has not drained!
            self.assertFalse(ob.is_recovery_ready("s-stall"))

            # Unblock writer -> _drain_gen advances -> recovery becomes ready
            gate.set()
            self.assertTrue(ob.flush(timeout=2.0))
            self.assertTrue(ob.is_recovery_ready("s-stall"))

            # Emit snapshot -> clears recovery & starts 0.25s cooldown
            self.assertTrue(ob.enqueue_term("s-stall", b"SNAP-1", opcode=0x2, is_snapshot=True))
            self.assertTrue(ob.flush(timeout=2.0))
            self.assertFalse(ob.needs_recovery("s-stall"))

            # Re-park and overflow immediately within cooldown
            parked.clear()
            gate.clear()
            ob.enqueue_json({"t": "hello"}, priority=PRIO_CRITICAL)
            self.assertTrue(parked.wait(2.0))
            for _ in range(10):
                ob.enqueue_term("s-stall", b"B" * 1024, opcode=0x2)
            gate.set()
            self.assertTrue(ob.flush(timeout=2.0))
            # Still within 0.25s cooldown -> NOT ready yet
            self.assertFalse(ob.is_recovery_ready("s-stall"))
            time.sleep(0.28)
            self.assertTrue(ob.is_recovery_ready("s-stall"))
        finally:
            ob.abort()

    def test_snapshot_purges_older_queued_snapshots(self) -> None:
        gate = threading.Event()
        parked = threading.Event()
        sent: list[tuple[int, bytes]] = []

        def gated_send(wire: bytes) -> None:
            op, payload = _decode_wire_frame(wire)
            if not parked.is_set():
                parked.set()
                gate.wait(5.0)
            sent.append((op, payload))

        ob = WsOutbox(send_fn=gated_send)
        try:
            ob.enqueue_json({"t": "hello"}, priority=PRIO_CRITICAL)
            self.assertTrue(parked.wait(2.0))

            ob.enqueue_term("sub-snap", b"SNAP-OLD-1", opcode=0x2, is_snapshot=True)
            ob.enqueue_term("sub-snap", b"SNAP-OLD-2", opcode=0x2, is_snapshot=True)
            ob.enqueue_term("sub-snap", b"SNAP-LATEST", opcode=0x2, is_snapshot=True)

            gate.set()
            self.assertTrue(ob.flush(timeout=2.0))
            bin_payloads = [pl for op, pl in sent if op == 0x2]
            self.assertEqual(bin_payloads, [b"SNAP-LATEST"])
        finally:
            ob.abort()

    def test_prio_critical_hard_cap_and_pong_coalescing(self) -> None:
        gate = threading.Event()
        parked = threading.Event()
        sent: list[tuple[int, bytes]] = []
        errors: list[BaseException] = []
        sock_events: list[str] = []

        class _FakeSock:
            def shutdown(self, how: int) -> None:
                sock_events.append(f"shutdown:{how}")

            def close(self) -> None:
                sock_events.append("close")

        def gated_send(wire: bytes) -> None:
            op, payload = _decode_wire_frame(wire)
            if not parked.is_set():
                parked.set()
                gate.wait(5.0)
            sent.append((op, payload))

        # 1) Duplicate pong frames coalesce to the newest pong
        ob = WsOutbox(send_fn=gated_send, critical_max_frames=8)
        try:
            ob.enqueue_json({"t": "hello"}, priority=PRIO_CRITICAL)
            self.assertTrue(parked.wait(2.0))
            for i in range(1, 6):
                self.assertTrue(ob.enqueue_json({"t": "pong", "ts": i}))
            gate.set()
            self.assertTrue(ob.flush(timeout=2.0))
            pongs = [
                json.loads(pl.decode("utf-8"))
                for op, pl in sent
                if op == 0x1 and json.loads(pl.decode("utf-8")).get("t") == "pong"
            ]
            self.assertEqual(len(pongs), 1)
            self.assertEqual(pongs[0]["ts"], 5)
        finally:
            ob.abort()

        # 2) Exceeding PRIO_CRITICAL hard cap aborts outbox & force-closes socket
        parked.clear()
        gate.clear()
        ob2 = WsOutbox(
            sock=_FakeSock(),  # type: ignore[arg-type]
            send_fn=gated_send,
            critical_max_frames=4,
            on_error=errors.append,
        )
        try:
            ob2.enqueue_json({"t": "hello"}, priority=PRIO_CRITICAL)
            self.assertTrue(parked.wait(2.0))
            for i in range(4):
                self.assertTrue(ob2.enqueue_json({"t": "term_input_ack", "seq": i}))
            # 5th queued P0 frame exceeds critical_max_frames=4 -> abort + force_close
            self.assertFalse(ob2.enqueue_json({"t": "term_input_ack", "seq": 99}))
            self.assertTrue(ob2.closed)
            self.assertEqual(len(errors), 1)
            self.assertIsInstance(errors[0], OverflowError)
            self.assertEqual(sock_events, [f"shutdown:{socket.SHUT_RDWR}", "close"])
        finally:
            gate.set()
            ob2.abort()

    def test_large_snapshot_does_not_trigger_false_backpressure_on_next_term_data(self) -> None:
        gate = threading.Event()
        parked = threading.Event()
        sent: list[tuple[int, bytes]] = []

        def gated_send(wire: bytes) -> None:
            op, payload = _decode_wire_frame(wire)
            if not parked.is_set():
                parked.set()
                gate.wait(5.0)
            sent.append((op, payload))

        ob = WsOutbox(
            send_fn=gated_send,
            term_sub_high_water=4096,
            term_sub_low_water=1024,
            total_term_budget=8192,
        )
        try:
            ob.enqueue_json({"t": "hello"}, priority=PRIO_CRITICAL)
            self.assertTrue(parked.wait(2.0))

            # Queue a 16 KiB scrollback snapshot (4x term_sub_high_water and 2x total_term_budget)
            self.assertTrue(ob.enqueue_term("sub-big", b"S" * 16384, opcode=0x2, is_snapshot=True))
            # Immediately queue a 1-byte live TERM_DATA -> MUST NOT falsely trigger needs_recovery!
            self.assertTrue(ob.enqueue_term("sub-big", b"x", opcode=0x2))
            self.assertFalse(ob.needs_recovery("sub-big"))
            self.assertEqual(ob.stats()["recovery_triggers"], 0)

            gate.set()
            self.assertTrue(ob.flush(timeout=2.0))
            bin_payloads = [pl for op, pl in sent if op == 0x2]
            self.assertEqual(bin_payloads, [b"S" * 16384, b"x"])
        finally:
            ob.abort()

    def test_prio_critical_allows_single_large_frame_when_empty_and_tracks_term_bytes(self) -> None:
        gate = threading.Event()
        parked = threading.Event()
        sent: list[tuple[int, bytes]] = []

        def gated_send(wire: bytes) -> None:
            op, payload = _decode_wire_frame(wire)
            if not parked.is_set():
                parked.set()
                gate.wait(5.0)
            sent.append((op, payload))

        # critical_max_bytes=1024, but a single >1024B frame (e.g. session.bootstrap_ok) when q0 is empty MUST succeed
        ob = WsOutbox(send_fn=gated_send, critical_max_frames=8, critical_max_bytes=1024)
        try:
            ob.enqueue_json({"t": "hello"}, priority=PRIO_CRITICAL)
            self.assertTrue(parked.wait(2.0))
            # q0 is currently empty because hello was already popped by writer
            self.assertTrue(ob.enqueue_json({"t": "session.bootstrap_ok", "pad": "Z" * 2048}, priority=PRIO_CRITICAL))
            self.assertFalse(ob.closed)

            # enqueue_frame with PRIO_FOCUSED_TERM tracks _term_bytes accurately
            self.assertTrue(ob.enqueue_frame(0x2, b"TERM-RAW", priority=PRIO_FOCUSED_TERM))
            self.assertGreater(ob._term_bytes, 0)

            # A SECOND queued P0 frame while q0 is non-empty and over critical_max_bytes MUST overflow
            self.assertFalse(ob.enqueue_json({"t": "term_input_ack", "seq": 1}, priority=PRIO_CRITICAL))
            self.assertTrue(ob.closed)
        finally:
            gate.set()
            ob.abort()


if __name__ == "__main__":
    unittest.main()
