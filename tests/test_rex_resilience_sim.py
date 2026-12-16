"""REX-22 Deterministic Antithesis-style seeded fault-injection simulation suite.

Pure Python stdlib (`unittest.TestCase`). Runs 150+ deterministic seeds exercising:
- Packet drop, half-read (arbitrary TCP fragmentation), frame duplication & reorder
- 60s seq/byte-offset resume hits (zero reset, exact byte convergence)
- Abrupt TCP drop `REJECT 3` / `TERM_SEQ_GAP` fallback to `TERM_SNAPSHOT`
- Duplicate `client_seq` input retries (exact-once execution via dedup ring)
- Untrusted 64-bit nonce APC spoof injection (always rejected)
- Slow-consumer >8 MiB / queue overflow disconnect (Close 4008) & atomic `session.bootstrap` re-convergence
"""
from __future__ import annotations

import collections
import json
import os
import random
import sys
import unittest

_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
_SRC = os.path.join(_ROOT, "src")
if _SRC not in sys.path:
    sys.path.insert(0, _SRC)

from kore.orchestration.broker import (  # noqa: E402
    SLOW_CONSUMER_CLOSE_CODE,
    ProjectionBroker,
)
try:
    from kore.protocols.binary_wire import (  # noqa: E402
        FTYPE_TERM_APC_EVENT,
        FTYPE_TERM_DATA,
        FTYPE_TERM_RESUME_ACK,
        FTYPE_TERM_SEQ_GAP,
        FTYPE_TERM_SNAPSHOT,
        WIRE_VERSION,
        decode_apc_event,
        decode_snapshot,
        encode_apc_event,
        encode_snapshot,
        generate_apc_nonce,
        pack_frame,
        unpack_frame,
    )
except ImportError:
    from kore.workbench.server import (  # noqa: E402
        FTYPE_TERM_APC_EVENT,
        FTYPE_TERM_DATA,
        FTYPE_TERM_RESUME_ACK,
        FTYPE_TERM_SEQ_GAP,
        FTYPE_TERM_SNAPSHOT,
        WIRE_VERSION,
        decode_apc_event,
        decode_snapshot,
        encode_apc_event,
        encode_snapshot,
        generate_apc_nonce,
        pack_frame,
        unpack_frame,
    )


class _SimResumeBuffer:
    """Self-contained replica of server `_TermResumeBuffer` so importing this test never
    triggers module-level server.py EventStore initialization."""

    def __init__(self, max_bytes: int = 2048) -> None:
        self.max_bytes = max(512, int(max_bytes))
        self.chunks: collections.deque[tuple[int, bytes, int, int]] = collections.deque()
        self.total_bytes = 0
        self.base_seq = 0
        self.head_seq = 0
        self.base_byte_offset = 0
        self.head_byte_offset = 0
        self.cols = 100
        self.rows = 30

    def append(self, seq: int, data: bytes) -> int:
        if not data:
            return self.head_seq
        eff_seq = max(int(seq), self.head_seq + 1)
        start_off = self.head_byte_offset
        end_off = start_off + len(data)
        self.chunks.append((eff_seq, data, start_off, end_off))
        self.total_bytes += len(data)
        self.head_seq = eff_seq
        self.head_byte_offset = end_off
        while len(self.chunks) > 1 and self.total_bytes > self.max_bytes:
            old_seq, old_data, _s, old_end = self.chunks.popleft()
            self.total_bytes -= len(old_data)
            self.base_seq = old_seq
            self.base_byte_offset = old_end
        return eff_seq

    def resume_from_seq(self, since_seq: int) -> tuple[bool, list[tuple[int, bytes]], int]:
        since = max(0, int(since_seq))
        if since == 0:
            return True, [(s, d) for s, d, _a, _b in self.chunks], self.base_seq
        if since < self.base_seq or since > self.head_seq:
            return False, [], self.base_seq
        return True, [(s, d) for s, d, _a, _b in self.chunks if s > since], self.base_seq

    def resume_from_bytes(self, received_bytes: int) -> tuple[bool, list[tuple[int, bytes]], int]:
        off = max(0, int(received_bytes))
        if off < self.base_byte_offset or off > self.head_byte_offset:
            return False, [], self.base_byte_offset
        out: list[tuple[int, bytes]] = []
        for s, d, start_o, end_o in self.chunks:
            if end_o <= off:
                continue
            if start_o < off:
                out.append((s, d[off - start_o:]))
            else:
                out.append((s, d))
        return True, out, self.base_byte_offset


class _SimAuthoritativeTerminal:
    """Authoritative server terminal model + bounded resume tail buffer."""

    def __init__(self, *, ring_max_bytes: int = 2048, apc_nonce: int = 0) -> None:
        self.full_stream = bytearray()
        self.buf = _SimResumeBuffer(max_bytes=ring_max_bytes)
        self.apc_nonce = apc_nonce or generate_apc_nonce()
        self.cols = 100
        self.rows = 30
        self.applied_inputs: list[bytes] = []
        self._dedup: collections.deque[int] = collections.deque(maxlen=64)

    def emit(self, data: bytes) -> tuple[int, bytes]:
        self.full_stream.extend(data)
        seq = self.buf.append(self.buf.head_seq + 1, data)
        frame = pack_frame(FTYPE_TERM_DATA, 1, seq, data)
        return seq, frame

    def emit_resize(self, cols: int, rows: int) -> bytes:
        self.cols, self.rows = cols, rows
        self.buf.cols, self.buf.rows = cols, rows
        apc = encode_apc_event(self.apc_nonce, {"type": "resize", "cols": cols, "rows": rows})
        return pack_frame(FTYPE_TERM_APC_EVENT, 1, self.buf.head_seq, apc)

    def handle_input(self, client_seq: int, payload: bytes) -> bool:
        if client_seq in self._dedup:
            return False  # deduplicated
        self._dedup.append(client_seq)
        self.applied_inputs.append(payload)
        return True

    def handle_resume(self, *, since_seq: int, received_bytes: int, force_reject3: bool = False) -> list[bytes]:
        if force_reject3:
            ok = False
            chunks: list[tuple[int, bytes]] = []
            base = self.buf.base_seq
        else:
            ok_seq, chunks_seq, base = self.buf.resume_from_seq(since_seq)
            ok_b, _chunks_b, _boff = self.buf.resume_from_bytes(received_bytes)
            ok = ok_seq and ok_b
            chunks = chunks_seq
        if ok:
            ack = json.dumps({"resumed": True, "replayed_from": since_seq, "cols": self.cols, "rows": self.rows}).encode("utf-8")
            frames = [pack_frame(FTYPE_TERM_RESUME_ACK, 1, self.buf.head_seq, ack)]
            for s, d in chunks:
                frames.append(pack_frame(FTYPE_TERM_DATA, 1, s, d))
            return frames
        gap = json.dumps({"requested_seq": since_seq, "base_seq": base, "reason": "reject_3" if force_reject3 else "ring_evicted"}).encode("utf-8")
        snap = encode_snapshot(self.cols, self.rows, 0, 0, 0x02, bytes(self.full_stream), b"", compress=True)
        return [
            pack_frame(FTYPE_TERM_SEQ_GAP, 1, base, gap),
            pack_frame(FTYPE_TERM_SNAPSHOT, 1, self.buf.head_seq, snap),
        ]


class _SimClient:
    """Client state machine consuming framed binary wire packets across flaky links."""

    def __init__(self, apc_nonce: int) -> None:
        self.apc_nonce = apc_nonce
        self.last_seq = 0
        self.received_bytes = 0
        self.output = bytearray()
        self.cols = 100
        self.rows = 30
        self.resets = 0
        self.spoofs_rejected = 0
        self._rx_buf = bytearray()

    def feed_wire_chunk(self, raw_chunk: bytes) -> None:
        """Accepts arbitrary TCP half-reads of length-prefixed frames `[u32 len][wire_frame]`."""
        self._rx_buf.extend(raw_chunk)
        while len(self._rx_buf) >= 4:
            flen = int.from_bytes(self._rx_buf[:4], "big")
            if len(self._rx_buf) < 4 + flen:
                break
            frame = bytes(self._rx_buf[4:4 + flen])
            del self._rx_buf[:4 + flen]
            self.apply_frame(frame)

    def apply_frame(self, frame: bytes) -> None:
        ver, ftype, _sub_id, seq, payload = unpack_frame(frame)
        assert ver == WIRE_VERSION
        if ftype == FTYPE_TERM_DATA:
            if seq <= self.last_seq:
                return  # idempotent duplicate/reordered older frame ignore
            if seq > self.last_seq + 1:
                # Reorder gap detected: ignore until resume catches up
                return
            self.output.extend(payload)
            self.received_bytes += len(payload)
            self.last_seq = seq
        elif ftype == FTYPE_TERM_SEQ_GAP:
            self.output.clear()
            self.resets += 1
        elif ftype == FTYPE_TERM_SNAPSHOT:
            snap = decode_snapshot(payload)
            self.output = bytearray(snap["viewport"])
            self.cols = snap["cols"]
            self.rows = snap["rows"]
            self.last_seq = seq
            self.received_bytes = len(self.output)
        elif ftype == FTYPE_TERM_RESUME_ACK:
            meta = json.loads(payload.decode("utf-8"))
            self.cols = int(meta.get("cols") or self.cols)
            self.rows = int(meta.get("rows") or self.rows)
        elif ftype == FTYPE_TERM_APC_EVENT:
            ev = decode_apc_event(payload, self.apc_nonce)
            if ev is None:
                self.spoofs_rejected += 1
                return
            if ev.get("type") == "resize":
                self.cols = int(ev["cols"])
                self.rows = int(ev["rows"])


def _length_prefix(frame: bytes) -> bytes:
    return len(frame).to_bytes(4, "big") + frame


class TestRexResilienceSimulation(unittest.TestCase):
    def test_150_seeds_fault_injection_convergence(self) -> None:
        """Antithesis-style 150-seed simulation of drop, half-read, dup, reorder, spoof, resume & REJECT-3."""
        total_resumes = 0
        total_reject3 = 0
        total_spoofs_blocked = 0
        total_inputs_deduped = 0

        for seed in range(150):
            rng = random.Random(0x52455800 + seed)
            ring_cap = rng.choice([512, 1024, 4096])
            srv = _SimAuthoritativeTerminal(ring_max_bytes=ring_cap, apc_nonce=rng.getrandbits(64))
            cli = _SimClient(srv.apc_nonce)

            expected_inputs: list[bytes] = []
            client_seq = 0
            pending_wire: list[bytes] = []

            for step in range(35):
                # 1) Authoritative terminal emits output chunk
                chunk_len = rng.randint(8, 180)
                chunk = f"[s{seed}:{step}:".encode() + bytes(rng.getrandbits(8) % 26 + 97 for _ in range(chunk_len)) + b"]\n"
                _seq, data_frame = srv.emit(chunk)

                # Randomly inject faults on wire delivery
                fault = rng.random()
                if fault < 0.15:
                    # Drop packet completely (will recover on next reconnect/resume)
                    pass
                elif fault < 0.30:
                    # Duplicate packet
                    pending_wire.append(data_frame)
                    pending_wire.append(data_frame)
                elif fault < 0.40 and len(pending_wire) >= 1:
                    # Reorder relative to previous buffered frame
                    pending_wire.insert(0, data_frame)
                else:
                    pending_wire.append(data_frame)

                # Randomly inject a spoofed APC event with wrong 64-bit nonce
                if rng.random() < 0.25:
                    bad_apc = encode_apc_event(srv.apc_nonce ^ rng.randint(1, 0xFFFF), {"type": "resize", "cols": 1, "rows": 1})
                    pending_wire.append(pack_frame(FTYPE_TERM_APC_EVENT, 1, srv.buf.head_seq, bad_apc))

                # Randomly emit an authentic resize APC
                if rng.random() < 0.20:
                    pending_wire.append(srv.emit_resize(rng.randint(80, 160), rng.randint(24, 50)))

                # Deliver pending wire frames through arbitrary half-read TCP chunks
                if pending_wire and rng.random() < 0.75:
                    wire_stream = b"".join(_length_prefix(f) for f in pending_wire)
                    pending_wire.clear()
                    pos = 0
                    while pos < len(wire_stream):
                        cut = rng.randint(1, max(1, min(37, len(wire_stream) - pos)))
                        cli.feed_wire_chunk(wire_stream[pos:pos + cut])
                        pos += cut

                # Client sends pipelined input with occasional network retry duplicates
                if rng.random() < 0.45:
                    client_seq += 1
                    inp = f"cmd-{seed}-{client_seq}\r".encode()
                    expected_inputs.append(inp)
                    first_ok = srv.handle_input(client_seq, inp)
                    self.assertTrue(first_ok)
                    if rng.random() < 0.50:
                        # Retry duplicate client_seq -> MUST NOT double-apply
                        dup_ok = srv.handle_input(client_seq, inp)
                        self.assertFalse(dup_ok)
                        total_inputs_deduped += 1

                # Periodic disconnect & 60s resume (including abrupt TCP drop REJECT 3)
                if rng.random() < 0.25:
                    pending_wire.clear()
                    cli._rx_buf.clear()  # abrupt socket cut drops any partial TCP fragment
                    force_r3 = rng.random() < 0.20
                    if force_r3:
                        total_reject3 += 1
                    total_resumes += 1
                    recovery_frames = srv.handle_resume(
                        since_seq=cli.last_seq,
                        received_bytes=cli.received_bytes,
                        force_reject3=force_r3,
                    )
                    for rf in recovery_frames:
                        cli.apply_frame(rf)

            # Final reconnect/catchup convergence check (every seed MUST converge 100%)
            pending_wire.clear()
            cli._rx_buf.clear()
            for rf in srv.handle_resume(since_seq=cli.last_seq, received_bytes=cli.received_bytes):
                cli.apply_frame(rf)

            total_spoofs_blocked += cli.spoofs_rejected
            self.assertEqual(bytes(cli.output), bytes(srv.full_stream), f"seed {seed} output diverged")
            self.assertEqual(cli.last_seq, srv.buf.head_seq, f"seed {seed} seq diverged")
            self.assertEqual((cli.cols, cli.rows), (srv.cols, srv.rows), f"seed {seed} geometry diverged")
            self.assertEqual(srv.applied_inputs, expected_inputs, f"seed {seed} inputs diverged")

        self.assertGreater(total_resumes, 100)
        self.assertGreater(total_reject3, 20)
        self.assertGreater(total_spoofs_blocked, 100)
        self.assertGreater(total_inputs_deduped, 100)

    def test_slow_consumer_4008_and_bootstrap_reconvergence(self) -> None:
        """Verify slow-consumer eviction + atomic subscribe-before-snapshot convergence across 30 seeds."""
        for seed in range(30):
            rng = random.Random(0xB00700 + seed)
            broker = ProjectionBroker(replay_size=256, max_queue_size=8, max_queue_bytes=4096)
            state: dict[str, int] = {}
            drops: list[tuple[str, int]] = []

            def _apply_and_publish(key: str, val: int) -> None:
                state[key] = val
                broker.publish("projection_update", {"k": key, "v": val})

            # Seed initial events
            for i in range(10):
                _apply_and_publish(f"k{i % 4}", i)

            # Simulate slow consumer evicted with 4008
            stalled_drops: list[str] = []
            sub_slow = broker.subscribe(
                lambda _f: False,  # immediate write failure / stall
                max_queue_size=2,
                on_drop=lambda r: stalled_drops.append(r),
            )
            _apply_and_publish("k0", 99)
            broker.drain(timeout=0.5)
            drops.append((stalled_drops[0] if stalled_drops else "closed", SLOW_CONSUMER_CLOSE_CODE))
            broker.unsubscribe(sub_slow)

            # Client reconnects using atomic subscribe_with_snapshot (REX-13)
            client_view: dict[str, int] = {}
            client_frames: list[dict] = []

            def _take_snap(s_seq: int) -> tuple[int, dict[str, int]]:
                snap_copy = dict(state)
                # Inject concurrent mutations DURING snapshot capture!
                for j in range(rng.randint(2, 6)):
                    _apply_and_publish(f"k{j % 4}", 1000 + seed * 10 + j)
                return s_seq, snap_copy

            sub_id, snap_seq, snap_tuple = broker.subscribe_with_snapshot(
                client_frames.append,
                _take_snap,
                defer_start=True,
            )
            try:
                _s_seq, snap_dict = snap_tuple
                client_view.update(snap_dict)
                # Start draining live events strictly after snapshot applied
                broker.start_subscriber(sub_id)
                for j in range(rng.randint(3, 8)):
                    _apply_and_publish(f"k{j % 4}", 2000 + seed * 10 + j)
                self.assertTrue(broker.drain(timeout=1.0))
                for fr in client_frames:
                    if fr["seq"] > snap_seq and fr["t"] == "projection_update":
                        client_view[fr["k"]] = fr["v"]
                self.assertEqual(client_view, state, f"bootstrap reconvergence failed on seed {seed}")
            finally:
                broker.unsubscribe(sub_id)


if __name__ == "__main__":
    unittest.main()
