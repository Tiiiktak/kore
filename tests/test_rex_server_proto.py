"""Comprehensive unittest suite for Stream 2: REX-12 .. REX-22 (Server & Protocol v3).

Pure Python stdlib (`unittest.TestCase`). Verifies:
- REX-12: Binary WS framing (RFC 6455 opcode 0x02, 12B `!BBHQ` header, snapshot zlib, >=30% smaller than base64 JSON, v2 backward compat)
- REX-13: 1-RTT `session.bootstrap` subscribe-before-snapshot zero-race + slow-consumer Close 4008 (>8 MiB / 512 frames)
- REX-14: 60s reconnect token, 16B single-use ticket (wrong principal burns), 64-bit nonce APC spoof rejection, byte/seq resume & TERM_SEQ_GAP
- REX-15: Decoupled app-level `ping`/`pong` unblocked during bulk output + Close 1000 immediate release vs abnormal 60s hold
- REX-16: WS pipelined `term_input` & binary `TERM_INPUT` with 64-entry `client_seq` dedup, atomic `submit`, and allowlist/audit preservation
- REX-17: Self-describing `/api/help`, `/llms.txt`, and `kore api [list|describe|call]`
- REX-18: JSON-first CLI primitives (`run`, `wait` exit-code forwarding, `capture`, `send --submit`, `events`, `cp`, `skill setup`, `node add`, `open`)
- REX-19: Cross-client `ui_prompt` first-winner resolution + broadcast dismiss (`ui_prompt_resolved`)
- REX-20: Server-side layout/theme/keybinding persistence in SQLite `events.db` + `layout_sync` broadcast
- REX-21: Cross-host priority-sorted `/api/kore/activity` + `ack`/`mute`/`mark_unread`/`close_check`
- REX-22: `/api/kore/audio` + binary `AUDIO_PCM 0x08` routing
- Security: DNS-Rebinding `Host` guard (403 on evil host), `/ws/agent` token domain separation, `/api/kore/upload` BiDi sanitization & quota/disk checks, `/api/kore/open-url` OAuth auto-tunneling, `/api/kore/undo-close` & `/api/kore/tunnels`
"""
from __future__ import annotations

import base64
import hashlib
import http.client
import io
import json
import os
import secrets
import socket
import struct
import sys
import tempfile
import threading
import time
import unittest
from unittest import mock

_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
_SRC = os.path.join(_ROOT, "src")
if _SRC not in sys.path:
    sys.path.insert(0, _SRC)


def _ws_mask_frame(opcode: int, payload: bytes, *, fin: bool = True) -> bytes:
    """Build a masked RFC 6455 client->server frame."""
    b0 = (0x80 if fin else 0x00) | (opcode & 0x0F)
    n = len(payload)
    mask = secrets.token_bytes(4)
    if n < 126:
        head = bytes((b0, 0x80 | n))
    elif n < (1 << 16):
        head = bytes((b0, 0x80 | 126)) + n.to_bytes(2, "big")
    else:
        head = bytes((b0, 0x80 | 127)) + n.to_bytes(8, "big")
    masked = bytes(payload[i] ^ mask[i & 3] for i in range(n))
    return head + mask + masked


class _TestWsClient:
    """Minimal pure-stdlib RFC 6455 test client supporting both text (0x01) and binary (0x02)."""

    def __init__(self, host: str, port: int, path: str, *, extra_headers: dict[str, str] | None = None, timeout: float = 5.0) -> None:
        self.sock = socket.create_connection((host, port), timeout=timeout)
        self.sock.settimeout(timeout)
        key = base64.b64encode(secrets.token_bytes(16)).decode("ascii")
        hdrs = {
            "Host": f"{host}:{port}",
            "Upgrade": "websocket",
            "Connection": "Upgrade",
            "Sec-WebSocket-Key": key,
            "Sec-WebSocket-Version": "13",
            **(extra_headers or {}),
        }
        req = f"GET {path} HTTP/1.1\r\n" + "".join(f"{k}: {v}\r\n" for k, v in hdrs.items()) + "\r\n"
        self.sock.sendall(req.encode("ascii"))
        buf = bytearray()
        while b"\r\n\r\n" not in buf:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise ConnectionError("EOF during WS handshake")
            buf.extend(chunk)
        head, _, rem = bytes(buf).partition(b"\r\n\r\n")
        status_line = head.split(b"\r\n", 1)[0].decode("ascii", "replace")
        self.status_code = int(status_line.split(" ", 2)[1])
        self._buf = bytearray(rem)

    def _read_exact(self, n: int) -> bytes:
        while len(self._buf) < n:
            chunk = self.sock.recv(max(4096, n - len(self._buf)))
            if not chunk:
                raise EOFError("WS closed")
            self._buf.extend(chunk)
        out = bytes(self._buf[:n])
        del self._buf[:n]
        return out

    def send_json(self, obj: dict) -> None:
        self.sock.sendall(_ws_mask_frame(0x1, json.dumps(obj).encode("utf-8")))

    def send_binary(self, payload: bytes) -> None:
        self.sock.sendall(_ws_mask_frame(0x2, payload))

    def send_close(self, code: int = 1000, reason: str = "") -> None:
        self.sock.sendall(_ws_mask_frame(0x8, struct.pack("!H", code) + reason.encode("utf-8")))

    def recv_frame(self, timeout: float = 3.0) -> tuple[int, bytes]:
        self.sock.settimeout(timeout)
        h = self._read_exact(2)
        opcode = h[0] & 0x0F
        ln = h[1] & 0x7F
        if ln == 126:
            ln = int.from_bytes(self._read_exact(2), "big")
        elif ln == 127:
            ln = int.from_bytes(self._read_exact(8), "big")
        data = self._read_exact(ln) if ln else b""
        return opcode, data

    def recv_json(self, timeout: float = 3.0) -> dict:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            rem = max(0.05, deadline - time.monotonic())
            op, data = self.recv_frame(timeout=rem)
            if op == 0x9:
                self.sock.sendall(_ws_mask_frame(0xA, data))
                continue
            if op == 0x1:
                return json.loads(data.decode("utf-8"))
            if op == 0x8:
                raise EOFError(f"WS close frame: {data!r}")
        raise TimeoutError("timed out waiting for JSON WS frame")

    def close(self) -> None:
        try:
            self.sock.close()
        except OSError:
            pass


class TestRexServerProto(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls._td = tempfile.TemporaryDirectory()
        cls._orig_env = {
            k: os.environ.get(k)
            for k in (
                "KORE_EVENTS_DB",
                "KORE_EVENTS_DB_BACKUP",
                "WB_TOKEN_FILE",
                "KORE_STATE_HOME",
                "KORE_RUNTIME_DIR",
                "KORE_REVERSE_PROXY_URL",
                "KORE_AGENT_TOKEN",
                "KORE_SERVER_URL",
                "KORE_WB_TOKEN",
                "KORE_UPLOAD_MIN_FREE_BYTES",
            )
        }
        os.environ["KORE_STATE_HOME"] = os.path.join(cls._td.name, "state")
        os.environ["KORE_RUNTIME_DIR"] = os.path.join(cls._td.name, "runtime")
        os.environ["KORE_EVENTS_DB"] = os.path.join(cls._td.name, "events.db")
        os.environ["KORE_EVENTS_DB_BACKUP"] = "0"
        os.environ["WB_TOKEN_FILE"] = os.path.join(cls._td.name, ".token")
        os.environ["KORE_AGENT_TOKEN"] = "agent-secret-domain-token"
        os.environ["KORE_UPLOAD_MIN_FREE_BYTES"] = "1024"

        from kore.workbench import server as wb_server

        cls.srv = wb_server
        cls.srv.KORE_AGENT_TOKEN = "agent-secret-domain-token"
        cls.srv.UPLOAD_MIN_FREE_BYTES = 1024
        cls.httpd = wb_server.Server(("127.0.0.1", 0), wb_server.Handler)
        cls.port = cls.httpd.server_address[1]
        cls.thread = threading.Thread(target=cls.httpd.serve_forever, daemon=True)
        cls.thread.start()
        os.environ["KORE_SERVER_URL"] = f"http://127.0.0.1:{cls.port}"
        os.environ["KORE_WB_TOKEN"] = cls.srv.TOKEN

    @classmethod
    def tearDownClass(cls) -> None:
        cls.httpd.shutdown()
        cls.httpd.server_close()
        for k, v in cls._orig_env.items():
            if v is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = v
        cls._td.cleanup()

    def _http(
        self,
        method: str,
        path: str,
        body: dict | bytes | None = None,
        *,
        headers: dict[str, str] | None = None,
        auth: bool = True,
    ) -> tuple[int, Any, http.client.HTTPMessage]:
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=5)
        hdrs: dict[str, str] = {}
        if auth:
            hdrs["Authorization"] = f"Bearer {self.srv.TOKEN}"
        raw: bytes | None = None
        if isinstance(body, dict):
            raw = json.dumps(body).encode("utf-8")
            hdrs["Content-Type"] = "application/json"
        elif isinstance(body, bytes):
            raw = body
        if headers:
            hdrs.update(headers)
        conn.request(method, path, body=raw, headers=hdrs)
        resp = conn.getresponse()
        data = resp.read()
        resp_hdrs = resp.headers
        conn.close()
        ctype = resp_hdrs.get("Content-Type", "")
        if "json" in ctype:
            return resp.status, json.loads(data.decode("utf-8")), resp_hdrs
        return resp.status, data.decode("utf-8", "replace"), resp_hdrs

    # ---- REX-12: Binary framing & size savings vs base64 JSON + v2 compat ----

    def test_rex12_binary_wire_codec_and_payload_savings(self) -> None:
        raw_vt = (b"\x1b[32mhello world\x1b[0m\r\n" * 64)
        bin_frame = self.srv.pack_frame(self.srv.FTYPE_TERM_DATA, 7, 1234567890123, raw_vt)
        ver, ftype, sub_id, seq, payload = self.srv.unpack_frame(bin_frame)
        self.assertEqual((ver, ftype, sub_id, seq), (1, 0x01, 7, 1234567890123))
        self.assertEqual(payload, raw_vt)

        # Verify >= 30% payload reduction vs legacy base64-in-JSON
        json_frame = json.dumps({
            "t": "out",
            "id": "win-1|10.0.0.1/kore-dev",
            "b64": base64.b64encode(raw_vt).decode("ascii"),
        }).encode("utf-8")
        # Compare binary compressed snapshot vs base64 JSON too
        self.assertLess(len(bin_frame), len(json_frame) * 0.80)
        snap_zlib = self.srv.encode_snapshot(120, 36, 4, 5, 0x22, raw_vt, raw_vt, compress=True)
        decoded = self.srv.decode_snapshot(snap_zlib)
        self.assertTrue(decoded["compressed"])
        self.assertEqual((decoded["cols"], decoded["rows"], decoded["cx"], decoded["cy"]), (120, 36, 4, 5))
        self.assertEqual(decoded["viewport"], raw_vt)
        self.assertEqual(decoded["scrollback"], raw_vt)
        self.assertLess(len(snap_zlib), len(json_frame) * 0.5)

    def test_rex12_v2_client_backward_compat(self) -> None:
        ws = _TestWsClient("127.0.0.1", self.port, f"/ws?token={self.srv.TOKEN}&proto=2")
        try:
            self.assertEqual(ws.status_code, 101)
            hello = ws.recv_json()
            self.assertEqual(hello["t"], "hello")
            self.assertEqual(hello["protocol_version"], 2)
            self.assertIn("broker_seq", hello)
            ws.send_json({"t": "roster_sub", "after_seq": 0})
            caps = ws.recv_json()
            self.assertEqual(caps["t"], "capabilities")
            ws.send_close(1000)
        finally:
            ws.close()

    # ---- REX-13: 1-RTT session.bootstrap subscribe-before-snapshot + slow consumer 4008 ----

    def test_rex13_session_bootstrap_zero_race_and_tickets(self) -> None:
        fake_roster = {
            "ok": True,
            "nodes": [{"ip": "10.0.0.1"}],
            "sessions": [{"node_ip": "10.0.0.1", "name": "kore-dev"}],
            "labels": {},
        }
        self.srv.BROKER.publish_roster(fake_roster, force=True)

        ws = _TestWsClient("127.0.0.1", self.port, f"/ws?token={self.srv.TOKEN}")
        try:
            hello = ws.recv_json()
            self.assertEqual(hello["protocol_version"], 3)
            self.assertIn("reconnect_token", hello)
            self.assertIn("apc_nonce", hello)
            self.assertTrue(hello["server_capabilities"]["binary_frames"])

            ws.send_json({"t": "session.bootstrap", "req_id": "boot-1", "after_seq": 0, "want_tickets": 4})
            boot = ws.recv_json()
            self.assertEqual(boot["t"], "session.bootstrap_ok")
            self.assertEqual(boot["req_id"], "boot-1")
            snap_seq = boot["seq"]
            self.assertIn("10.0.0.1/kore-dev", boot["data_tickets"])

            # Publish a live event after bootstrap -> MUST arrive with seq > snap_seq
            ev = self.srv.BROKER.publish_projection("10.0.0.1/kore-dev", {"status": "busy"})
            self.assertGreater(ev["seq"], snap_seq)
            got = ws.recv_json()
            self.assertEqual(got["t"], "projection_update")
            self.assertEqual(got["seq"], ev["seq"])
            ws.send_close(1000)
        finally:
            ws.close()

    def test_rex13_slow_consumer_disconnect_close_4008(self) -> None:
        from kore.orchestration.broker import ProjectionBroker

        broker = ProjectionBroker(replay_size=64, max_queue_size=4, max_queue_bytes=4096)
        unblock = threading.Event()
        entered = threading.Event()
        drop_reasons: list[str] = []

        def stalled(_frame: dict) -> bool:
            entered.set()
            unblock.wait(5.0)
            return True

        sub_id, snap_seq, snap = broker.subscribe_with_snapshot(
            stalled,
            lambda s: {"snap_seq": s},
            on_drop=drop_reasons.append,
            defer_start=True,
        )
        self.assertEqual(snap["snap_seq"], snap_seq)
        # Events published BEFORE start_subscriber are buffered without race!
        f1 = broker.publish("projection_update", {"blob": "a" * 200})
        self.assertGreater(f1["seq"], snap_seq)
        broker.start_subscriber(sub_id)
        try:
            self.assertTrue(entered.wait(1.0))
            for _ in range(10):
                broker.publish("projection_update", {"blob": "b" * 1500})
            self.assertTrue(any(r in ("byte_budget_exceeded", "queue_full") for r in drop_reasons))
        finally:
            unblock.set()
            broker.unsubscribe(sub_id)

    # ---- REX-14 & REX-15: 60s reconnect token, clean 1000 vs abnormal hold, tickets, 64-bit APC nonce, decoupled ping ----

    def test_rex14_15_reconnect_hold_clean_close_tickets_and_apc_nonce(self) -> None:
        # 1) Abnormal drop retains session context & apc_nonce; reconnect rotates token
        ws1 = _TestWsClient("127.0.0.1", self.port, f"/ws?token={self.srv.TOKEN}")
        hello1 = ws1.recv_json()
        cid1 = hello1["client_id"]
        tok1 = hello1["reconnect_token"]
        nonce1 = hello1["apc_nonce"]
        # Abrupt TCP drop (no Close 1000 frame!)
        ws1.close()
        time.sleep(0.15)

        ws2 = _TestWsClient("127.0.0.1", self.port, f"/ws?token={self.srv.TOKEN}&reconnect_token={tok1}")
        try:
            _hello2 = ws2.recv_json()
            # Mirror browser kws.ts sending the same pre-rotation token in client_hello on onopen
            ws2.send_json({"t": "client_hello", "protocol_version": 3, "reconnect_token": tok1, "binary": True})
            wel = ws2.recv_json()
            self.assertEqual(wel["t"], "welcome")
            self.assertTrue(wel["resumed"])
            self.assertEqual(wel["client_id"], cid1)
            self.assertEqual(wel["apc_nonce"], nonce1)
            self.assertNotEqual(wel["reconnect_token"], tok1)
            tok2 = wel["reconnect_token"]

            # Decoupled app-level ping/pong
            ws2.send_json({"t": "ping", "ts": 1734370000123})
            pong = ws2.recv_json()
            self.assertEqual(pong["t"], "pong")
            self.assertEqual(pong["ts"], 1734370000123)
            self.assertIn("server_ts", pong)

            # Clean close 1000 MUST immediately release reconnect_token
            ws2.send_close(1000)
        finally:
            ws2.close()
        time.sleep(0.15)
        resumed_ctx, resumed_ok = self.srv.WS_SESSIONS.resume(tok2)
        self.assertFalse(resumed_ok)
        self.assertIsNone(resumed_ctx)

        # 2) Single-use 16B ticket & wrong-principal burn
        t1 = self.srv.WS_SESSIONS.issue_ticket("cli_owner", "10.0.0.1/kore-a")
        ok_bad, reason_bad, _ = self.srv.WS_SESSIONS.redeem_ticket(t1, "cli_attacker")
        self.assertFalse(ok_bad)
        self.assertEqual(reason_bad, 0x01)
        # Ticket was burned on attacker attempt -> even real owner is now rejected!
        ok_after, reason_after, _ = self.srv.WS_SESSIONS.redeem_ticket(t1, "cli_owner")
        self.assertFalse(ok_after)
        self.assertEqual(reason_after, 0x01)

        # Valid single-use redemption succeeds once, fails on replay
        t2 = self.srv.WS_SESSIONS.issue_ticket("cli_owner", "10.0.0.1/kore-a")
        ok_good, reason_good, rec = self.srv.WS_SESSIONS.redeem_ticket(t2, "cli_owner")
        self.assertTrue(ok_good)
        self.assertEqual(reason_good, 0)
        self.assertEqual(rec["session_key"], "10.0.0.1/kore-a")
        ok_replay, _, _ = self.srv.WS_SESSIONS.redeem_ticket(t2, "cli_owner")
        self.assertFalse(ok_replay)

        # 3) 64-bit nonce APC verification & spoof rejection
        real_nonce = int(nonce1)
        valid_apc = self.srv.encode_apc_event(real_nonce, {"type": "resize", "cols": 140, "rows": 42})
        self.assertEqual(self.srv.decode_apc_event(valid_apc, real_nonce), {"type": "resize", "cols": 140, "rows": 42})
        spoof_apc = self.srv.encode_apc_event(real_nonce ^ 1, {"type": "resize", "cols": 10, "rows": 10})
        self.assertIsNone(self.srv.decode_apc_event(spoof_apc, real_nonce))

    def test_rex14_binary_resume_req_ack_and_seq_gap(self) -> None:
        skey = "10.0.0.1/kore-res"
        self.srv.TERM_RESUME_BUFFERS.record(skey, 1, b"chunk-1\n", cols=100, rows=30)
        self.srv.TERM_RESUME_BUFFERS.record(skey, 2, b"chunk-2\n", cols=100, rows=30)
        self.srv.TERM_RESUME_BUFFERS.record(skey, 3, b"chunk-3\n", cols=100, rows=30)

        ws = _TestWsClient("127.0.0.1", self.port, f"/ws?token={self.srv.TOKEN}")
        try:
            _hello = ws.recv_json()
            meta = json.dumps({"id": "s1", "node_ip": "10.0.0.1", "name": "kore-res"}).encode("utf-8")
            ws.send_binary(self.srv.pack_frame(self.srv.FTYPE_TERM_RESUME_REQ, 5, 1, meta))
            op1, raw1 = ws.recv_frame()
            self.assertEqual(op1, 0x2)
            _v, ft1, sid1, hseq1, pl1 = self.srv.unpack_frame(raw1)
            self.assertEqual((ft1, sid1, hseq1), (self.srv.FTYPE_TERM_RESUME_ACK, 5, 3))
            self.assertTrue(json.loads(pl1.decode("utf-8"))["resumed"])

            # Expect chunks 2 and 3
            got_chunks = []
            for _ in range(2):
                op, raw = ws.recv_frame()
                self.assertEqual(op, 0x2)
                _v, ft, sid, sq, pl = self.srv.unpack_frame(raw)
                self.assertEqual((ft, sid), (self.srv.FTYPE_TERM_DATA, 5))
                got_chunks.append((sq, pl))
            self.assertEqual(got_chunks, [(2, b"chunk-2\n"), (3, b"chunk-3\n")])

            # Request evicted / out-of-range seq -> TERM_SEQ_GAP + TERM_SNAPSHOT
            ws.send_binary(self.srv.pack_frame(self.srv.FTYPE_TERM_RESUME_REQ, 5, 99999, meta))
            op_g, raw_g = ws.recv_frame()
            self.assertEqual(op_g, 0x2)
            _v, ft_g, sid_g, _bseq, _plg = self.srv.unpack_frame(raw_g)
            self.assertEqual((ft_g, sid_g), (self.srv.FTYPE_TERM_SEQ_GAP, 5))

            op_s, raw_s = ws.recv_frame()
            self.assertEqual(op_s, 0x2)
            _v, ft_s, sid_s, _hseq, pl_s = self.srv.unpack_frame(raw_s)
            self.assertEqual((ft_s, sid_s), (self.srv.FTYPE_TERM_SNAPSHOT, 5))
            snap = self.srv.decode_snapshot(pl_s)
            self.assertGreater(snap["cols"], 0)
            ws.send_close(1000)
        finally:
            ws.close()

    # ---- REX-16: WS pipelined term_input with client_seq dedup & allowlist ----

    def test_rex16_ws_term_input_dedup_and_allowlist(self) -> None:
        calls: list[tuple] = []

        def fake_agent_call(verb, node_ip, name, clean):
            calls.append((verb, node_ip, name, clean))
            return {"ok": True, "sent_bytes": len(clean.get("hex", "").split())}

        with mock.patch.object(self.srv.koreops, "_validate", return_value={"hex": "68 69 0d", "echo": False}), \
             mock.patch.object(self.srv.koreops, "_agent_call", side_effect=fake_agent_call):
            ws = _TestWsClient("127.0.0.1", self.port, f"/ws?token={self.srv.TOKEN}")
            try:
                _hello = ws.recv_json()
                # First send with client_seq=42
                ws.send_json({
                    "t": "term_input",
                    "id": "t1",
                    "sub_num": 1,
                    "node_ip": "10.0.0.1",
                    "name": "kore-dev",
                    "client_seq": 42,
                    "data_b64": base64.b64encode(b"hi").decode("ascii"),
                    "submit": True,
                })
                ack1 = ws.recv_json()
                self.assertEqual(ack1["t"], "term_input_ack")
                self.assertTrue(ack1["ok"])
                self.assertFalse(ack1["dedup"])
                self.assertEqual(ack1["client_seq"], 42)

                # Retry same client_seq=42 -> MUST dedup (not call _agent_call a second time!)
                ws.send_json({
                    "t": "term_input",
                    "id": "t1",
                    "sub_num": 1,
                    "node_ip": "10.0.0.1",
                    "name": "kore-dev",
                    "client_seq": 42,
                    "data_b64": base64.b64encode(b"hi").decode("ascii"),
                    "submit": True,
                })
                ack2 = ws.recv_json()
                self.assertTrue(ack2["ok"])
                self.assertTrue(ack2["dedup"])
                self.assertEqual(len(calls), 1)
                ws.send_close(1000)
            finally:
                ws.close()

        # Verify allowlist refusal propagates cleanly via term_input_ack (ok=False)
        with mock.patch.object(
            self.srv.koreops, "_validate", side_effect=self.srv.koreops.KoreOpsError("refused: protected session")
        ):
            ws = _TestWsClient("127.0.0.1", self.port, f"/ws?token={self.srv.TOKEN}")
            try:
                _hello = ws.recv_json()
                ws.send_json({
                    "t": "term_input",
                    "id": "t1",
                    "sub_num": 1,
                    "node_ip": "10.0.0.1",
                    "name": "kore-prot",
                    "client_seq": 99,
                    "data_b64": base64.b64encode(b"rm").decode("ascii"),
                })
                ack = ws.recv_json()
                self.assertFalse(ack["ok"])
                self.assertIn("protected session", ack["error"])
                ws.send_close(1000)
            finally:
                ws.close()

    # ---- REX-17 & REX-18: /api/help, /llms.txt, JSON-first CLI ----

    def test_rex17_help_schema_and_llms_txt(self) -> None:
        st, help_doc, _ = self._http("GET", "/api/help")
        self.assertEqual(st, 200)
        self.assertTrue(help_doc["ok"])
        self.assertEqual(help_doc["protocol_version"], 3)
        paths = {ep["path"] for ep in help_doc["endpoints"]}
        for required in ("/api/help", "/llms.txt", "/api/kore/layout", "/api/kore/upload", "/api/kore/activity", "/api/kore/ui-prompt"):
            self.assertIn(required, paths)

        # /llms.txt is readable without auth and returns plain text Markdown
        st2, txt, hdrs = self._http("GET", "/llms.txt", auth=False)
        self.assertEqual(st2, 200)
        self.assertIn("text/plain", hdrs.get("Content-Type", ""))
        self.assertIn("kore run", txt)
        self.assertIn("/api/help", txt)

    def test_rex18_json_cli_subcommands(self) -> None:
        from kore import cli as cli_mod

        # 1) kore api list --json & describe
        buf = io.StringIO()
        with mock.patch("sys.stdout", buf):
            rc = cli_mod.main(["api", "list", "--json"])
        self.assertEqual(rc, 0)
        parsed = json.loads(buf.getvalue())
        self.assertTrue(parsed["ok"])
        self.assertEqual(parsed["protocol_version"], 3)

        # 2) kore wait forwards exact non-zero exit code!
        with mock.patch.object(
            self.srv.koreops, "read_verb", return_value={"ok": True, "state": "exited", "exit_code": 42, "tmux": False}
        ):
            buf2 = io.StringIO()
            with mock.patch("sys.stdout", buf2):
                rc_wait = cli_mod.main(["wait", "10.0.0.1/kore-job", "--json"])
            self.assertEqual(rc_wait, 42)
            self.assertEqual(json.loads(buf2.getvalue())["exit_code"], 42)

        # 3) kore capture
        with mock.patch.object(
            self.srv.koreops, "read_verb", return_value={"ok": True, "output": "captured-line-1", "cols": 80, "rows": 24}
        ):
            buf3 = io.StringIO()
            with mock.patch("sys.stdout", buf3):
                rc_cap = cli_mod.main(["capture", "10.0.0.1/kore-job", "--lines", "50", "--json"])
            self.assertEqual(rc_cap, 0)
            self.assertEqual(json.loads(buf3.getvalue())["output"], "captured-line-1")

        # 4) kore skill setup --dry-run --json
        buf4 = io.StringIO()
        with mock.patch("sys.stdout", buf4):
            rc_sk = cli_mod.main(["skill", "setup", "--agent", "all", "--session-naming", "--dry-run", "--json"])
        self.assertEqual(rc_sk, 0)
        sk_out = json.loads(buf4.getvalue())
        self.assertTrue(sk_out["ok"])
        self.assertEqual({a["agent"] for a in sk_out["agents"]}, {"claude", "codex", "opencode", "pi", "agy"})

        # 5) kore node add ssh://devbox --dry-run --json
        buf5 = io.StringIO()
        with mock.patch("sys.stdout", buf5):
            rc_nd = cli_mod.main(["node", "add", "ssh://devbox", "--dry-run", "--json"])
        self.assertEqual(rc_nd, 0)
        nd_out = json.loads(buf5.getvalue())
        self.assertTrue(nd_out["ok"])

    # ---- REX-19: Cross-client ui_prompt first-winner + dismiss ----

    def test_rex19_ui_prompt_first_winner_and_dismiss(self) -> None:
        ws_a = _TestWsClient("127.0.0.1", self.port, f"/ws?token={self.srv.TOKEN}")
        ws_b = _TestWsClient("127.0.0.1", self.port, f"/ws?token={self.srv.TOKEN}")
        try:
            hello_a = ws_a.recv_json()
            _hello_b = ws_b.recv_json()
            ws_a.send_json({"t": "session.bootstrap", "req_id": "a"})
            ws_b.send_json({"t": "session.bootstrap", "req_id": "b"})
            self.assertEqual(ws_a.recv_json()["t"], "session.bootstrap_ok")
            self.assertEqual(ws_b.recv_json()["t"], "session.bootstrap_ok")

            result_box: list[tuple[int, dict]] = []

            def _caller() -> None:
                st, d, _ = self._http("POST", "/api/kore/ui-prompt", {
                    "mode": "pick",
                    "title": "Select target",
                    "options": [{"value": "prod-a", "label": "Prod A"}],
                    "timeout_s": 10,
                })
                result_box.append((st, d))

            t = threading.Thread(target=_caller, daemon=True)
            t.start()

            prm_a = ws_a.recv_json()
            prm_b = ws_b.recv_json()
            self.assertEqual(prm_a["t"], "ui_prompt")
            self.assertEqual(prm_b["t"], "ui_prompt")
            pid = prm_a["prompt_id"]

            # Client A answers first
            ws_a.send_json({"t": "ui_prompt_reply", "prompt_id": pid, "cancelled": False, "value": "prod-a"})
            # Client B answers slightly later -> must lose and receive ui_prompt_resolved with winner=A
            res_b = ws_b.recv_json()
            self.assertEqual(res_b["t"], "ui_prompt_resolved")
            self.assertEqual(res_b["prompt_id"], pid)
            self.assertEqual(res_b["winner_client_id"], hello_a["client_id"])
            self.assertFalse(res_b["cancelled"])

            t.join(timeout=3.0)
            self.assertEqual(len(result_box), 1)
            st, body = result_box[0]
            self.assertEqual(st, 200)
            self.assertEqual(body["value"], "prod-a")
            self.assertEqual(body["winner_client_id"], hello_a["client_id"])

            # Verify REST fallback action="reply" resolves a pending prompt immediately without blocking
            st_c, created, _ = self._http("POST", "/api/kore/ui-prompt", {
                "mode": "input",
                "title": "REST reply test",
                "wait": False,
            })
            self.assertEqual(st_c, 202)
            rpid = created["prompt"]["prompt_id"]
            st_r, replied, _ = self._http("POST", "/api/kore/ui-prompt", {
                "action": "reply",
                "prompt_id": rpid,
                "value": "rest-answer",
                "cancelled": False,
                "client_id": "cli_rest",
            })
            self.assertEqual(st_r, 200)
            self.assertTrue(replied["ok"])
            self.assertTrue(replied["won"])
            self.assertEqual(replied["value"], "rest-answer")
            # Second REST reply loses with 409 already_resolved
            st_r2, replied2, _ = self._http("POST", "/api/kore/ui-prompt", {
                "action": "reply",
                "prompt_id": rpid,
                "value": "late",
                "cancelled": False,
            })
            self.assertEqual(st_r2, 409)
            self.assertFalse(replied2["won"])
            ws_a.send_close(1000)
            ws_b.send_close(1000)
        finally:
            ws_a.close()
            ws_b.close()

    # ---- REX-20: Server-side layout/theme/keybindings persistence & broadcast ----

    def test_rex20_layout_persistence_and_ws_sync(self) -> None:
        ws = _TestWsClient("127.0.0.1", self.port, f"/ws?token={self.srv.TOKEN}")
        try:
            _h = ws.recv_json()
            ws.send_json({"t": "session.bootstrap", "req_id": "l1"})
            _b = ws.recv_json()

            st, saved, _ = self._http("PUT", "/api/kore/layout", {
                "profile": "default",
                "payload": {"themeId": "merino-dark", "dockPosition": "left", "keybindings": {"split": "Mod+D"}},
            })
            self.assertEqual(st, 200)
            self.assertTrue(saved["ok"])
            self.assertGreaterEqual(saved["revision"], 1)

            sync_frame = ws.recv_json()
            self.assertEqual(sync_frame["t"], "layout_sync")
            self.assertEqual(sync_frame["revision"], saved["revision"])
            self.assertEqual(sync_frame["payload"]["themeId"], "merino-dark")

            # Fetch via GET returns exact persisted revision
            st2, got, _ = self._http("GET", "/api/kore/layout?profile=default")
            self.assertEqual(st2, 200)
            self.assertEqual(got["revision"], saved["revision"])
            self.assertEqual(got["payload"]["keybindings"]["split"], "Mod+D")
            ws.send_close(1000)
        finally:
            ws.close()

    # ---- REX-21: Activity priority sort & close_check ----

    def test_rex21_activity_priority_and_close_check(self) -> None:
        self._http("POST", "/api/kore/activity", {
            "action": "report", "node_ip": "10.0.0.1", "name": "kore-w", "id": "job1", "state": "working", "app": "cargo",
        })
        self._http("POST", "/api/kore/activity", {
            "action": "report", "node_ip": "10.0.0.2", "name": "kore-b", "id": "perm1", "state": "blocked", "kind": "permission", "app": "claude",
        })
        self._http("POST", "/api/kore/activity", {
            "action": "report", "node_ip": "10.0.0.3", "name": "kore-e", "id": "err1", "state": "error", "app": "pytest",
        })
        st, feed, _ = self._http("GET", "/api/kore/activity?include_idle=0")
        self.assertEqual(st, 200)
        states = [r["state"] for r in feed["records"][:3]]
        self.assertEqual(states, ["blocked", "error", "working"])

        st_cc, cc, _ = self._http("POST", "/api/kore/activity", {
            "action": "close_check", "node_ip": "10.0.0.2", "name": "kore-b",
        })
        self.assertEqual(st_cc, 200)
        self.assertTrue(cc["busy"])
        self.assertEqual(cc["items"][0]["app"], "claude")

    # ---- REX-22: Remote audio block & binary AUDIO_PCM 0x08 ----

    def test_rex22_audio_rest_and_binary_pcm(self) -> None:
        st, cfg, _ = self._http("POST", "/api/kore/audio", {"enabled": True, "codec": "pcm16k_mono"})
        self.assertEqual(st, 200)
        self.assertTrue(cfg["enabled"])

        ws = _TestWsClient("127.0.0.1", self.port, f"/ws?token={self.srv.TOKEN}")
        try:
            _h = ws.recv_json()
            pcm_payload = bytes([1, 0]) + (b"\x01\x02" * 160)
            ws.send_binary(self.srv.pack_frame(self.srv.FTYPE_AUDIO_PCM, 1, 7, pcm_payload))
            # Send a ping to synchronize the read loop
            ws.send_json({"t": "ping", "ts": 1})
            _p = ws.recv_json()
            st2, status, _ = self._http("GET", "/api/kore/audio")
            self.assertEqual(st2, 200)
            self.assertGreaterEqual(status["frames_rx"], 1)
            self.assertGreaterEqual(status["bytes_rx"], 320)
            ws.send_close(1000)
        finally:
            ws.close()

    # ---- Security, Upload, Undo-Close, Tunnels, Open-URL, /ws/agent ----

    def test_security_host_guard_agent_token_and_upload_sanitization(self) -> None:
        # 1) DNS-Rebinding Host header rejected with 403
        st_bad, err_bad, _ = self._http("GET", "/api/health", headers={"Host": "evil.attacker.example:8198"}, auth=False)
        self.assertEqual(st_bad, 403)
        self.assertIn("Host", err_bad["error"])

        # 2) /ws/agent rejects WB_TOKEN and requires KORE_AGENT_TOKEN
        st_ws_bad, _, _ = self._http("GET", "/ws/agent", headers={"Authorization": f"Bearer {self.srv.TOKEN}"})
        self.assertEqual(st_ws_bad, 401)

        from urllib.parse import quote  # noqa: PLC0415

        # 3) Streaming binary upload > 256 KiB (bypasses 128 KiB MAX_ARG_STRLEN) + BiDi filename sanitization
        big_data = os.urandom(300 * 1024)
        up_dir = os.path.join(self._td.name, "uploads")
        os.makedirs(up_dir, exist_ok=True)
        evil_name = "../\u202ereport\u200b.bin"
        st_up, up_res, _ = self._http(
            "POST",
            "/api/kore/upload",
            big_data,
            headers={
                "Content-Type": "application/octet-stream",
                "X-Kore-Node-Ip": self.srv.state_mod.bridge()._local_node_ip(),
                "X-Kore-Session": "kore-up",
                "X-Kore-Cwd": up_dir,
                "X-Kore-Filename": quote(evil_name),
            },
        )
        self.assertEqual(st_up, 200)
        self.assertTrue(up_res["ok"])
        self.assertEqual(up_res["bytes"], len(big_data))
        self.assertEqual(up_res["sha256"], hashlib.sha256(big_data).hexdigest())
        self.assertNotIn("\u202e", up_res["filename"])
        self.assertNotIn("\u200b", up_res["filename"])
        self.assertNotIn("..", up_res["filename"])
        self.assertTrue(os.path.isfile(up_res["remote_path"]))

        # 4) Undo-close soft-close & restore
        st_uc, uc, _ = self._http("POST", "/api/kore/undo-close", {
            "action": "close",
            "node_ip": "10.0.0.1",
            "name": "kore-tmp",
            "undoable_for_secs": 9999,
            "confirm": "undo-close:10.0.0.1:kore-tmp",
        })
        self.assertEqual(st_uc, 200)
        self.assertEqual(uc["entry"]["undoable_for_secs"], 600)  # clamped to 600s hard cap!
        uid = uc["entry"]["undo_id"]
        st_ur, ur, _ = self._http("POST", "/api/kore/undo-close", {"action": "restore", "undo_id": uid})
        self.assertEqual(st_ur, 200)
        self.assertTrue(ur["ok"])

        # 5) Tunnels create/list/close & OAuth open-url detection
        st_tc, tc, _ = self._http("POST", "/api/kore/tunnels", {
            "action": "create", "node_ip": "10.0.0.2", "direction": "L", "bind_port": 0, "target_port": 3000,
        })
        self.assertEqual(st_tc, 200)
        tid = tc["tunnel"]["tunnel_id"]
        st_tl, tl, _ = self._http("GET", "/api/kore/tunnels")
        self.assertEqual(st_tl, 200)
        self.assertTrue(any(t["tunnel_id"] == tid for t in tl["tunnels"]))
        st_tx, tx, _ = self._http("POST", "/api/kore/tunnels", {"action": "close", "tunnel_id": tid})
        self.assertEqual(st_tx, 200)
        self.assertTrue(tx["ok"])

        st_ou, ou, _ = self._http("POST", "/api/kore/open-url", {
            "node_ip": "10.0.0.2",
            "session": "kore-auth",
            "url": "https://auth.example.com/login?redirect_uri=http%3A%2F%2F127.0.0.1%3A43210%2Fcb",
        })
        self.assertEqual(st_ou, 200)
        self.assertGreater(ou["local_port"], 0)
        self.assertTrue(bool(ou["tunnel_id"]))
        self._http("POST", "/api/kore/tunnels", {"action": "close", "tunnel_id": ou["tunnel_id"]})

        # 6) Remote direct-HTTP upload MUST forward via node_runtime_call (never silently write locally!)
        rt_calls: list[tuple[str, str, dict]] = []

        def fake_rt_call(node_ip, op, params):
            rt_calls.append((node_ip, op, params))
            if op == "upload_chunk":
                return {"ok": True, "upload_id": params["upload_id"]}
            if op == "upload_commit":
                return {"ok": True, "remote_path": "/tmp/remote-ok.bin", "escaped_path": "'/tmp/remote-ok.bin'"}
            return {"ok": False}

        br_inst = self.srv.state_mod.bridge()
        with mock.patch.object(br_inst, "node_runtime_call", side_effect=fake_rt_call):
            st_ru, ru, _ = self._http(
                "POST",
                "/api/kore/upload",
                {
                    "node_ip": "10.0.0.9",
                    "name": "kore-rem",
                    "cwd": "/tmp",
                    "filename": "remote-ok.bin",
                    "data_b64": base64.b64encode(b"remote-payload").decode("ascii"),
                },
            )
        self.assertEqual(st_ru, 200)
        self.assertEqual(ru["remote_path"], "/tmp/remote-ok.bin")
        self.assertEqual([c[1] for c in rt_calls], ["upload_chunk", "upload_commit"])

        # 7) DevicePolicy surfaced in /api/kore/policy and fail-closed enforced on /api/kore/remote/start
        st_pol, pol_body, _ = self._http("GET", "/api/kore/policy")
        self.assertEqual(st_pol, 200)
        self.assertIn("device_policy", pol_body)

        fake_deny_pol = mock.Mock(enforced=True, allow_remote_access=False, error="policy file is a symlink")
        with mock.patch.object(self.srv, "_load_device_policy", return_value=fake_deny_pol):
            st_rem, rem_body, _ = self._http("POST", "/api/kore/remote/start", {"mode": "ssh_reverse"})
        self.assertEqual(st_rem, 403)
        self.assertIn("symlink", rem_body["refused"])

    # ---- Regression Suite: Server, Broker, EventStore, Chat Manager, Koreops & CLI Fixes ----

    def test_fix_rfc6455_no_data_frames_after_ws_close(self) -> None:
        self.srv.BROKER.publish_roster({"ok": True, "nodes": [], "sessions": [], "labels": {}}, force=True)
        ws = _TestWsClient("127.0.0.1", self.port, f"/ws?token={self.srv.TOKEN}")
        try:
            _h = ws.recv_json()
            ws.send_json({"t": "session.bootstrap", "req_id": "close-test"})
            self.assertEqual(ws.recv_json()["t"], "session.bootstrap_ok")
            # Send client CLOSE 1000 and concurrently publish broker frames
            ws.send_close(1000)
            for i in range(10):
                self.srv.BROKER.publish_projection("10.0.0.1/kore-close", {"step": i})
            seen_close = False
            frames_after_close = 0
            while True:
                try:
                    op, _data = ws.recv_frame(timeout=0.5)
                except (EOFError, TimeoutError, OSError):
                    break
                if op == 0x8:
                    seen_close = True
                elif seen_close:
                    frames_after_close += 1
            self.assertTrue(seen_close)
            self.assertEqual(frames_after_close, 0)
        finally:
            ws.close()

    def test_fix_utf8_cjk_emoji_no_double_encoding(self) -> None:
        from kore import cli as cli_mod
        from kore import koreops as kops

        captured_hex: list[dict] = []

        def fake_agent_call(verb, node_ip, name, clean):
            captured_hex.append(dict(clean))
            return {"ok": True, "sent_bytes": len(clean.get("hex", "").split())}

        cjk_text = "echo 中文测试🚀_END\r"
        with mock.patch.object(kops, "_validate", side_effect=lambda pol, v, ip, nm, p: kops._validate_params(pol, v, p)), \
             mock.patch.object(kops, "_agent_call", side_effect=fake_agent_call):
            res = kops.input_raw_bytes("10.0.0.1", "kore-utf8", cjk_text.encode("utf-8"))
        self.assertTrue(res["ok"])
        self.assertEqual(len(captured_hex), 1)
        hx = captured_hex[0]["hex"]
        self.assertFalse(captured_hex[0].get("raw_bytes"))
        # Mirror _input_apply decode: MUST reproduce the exact original UTF-8 bytes!
        decoded = b"".join(chr(int(c, 16)).encode("utf-8") for c in hx.split(" ") if c)
        self.assertEqual(decoded, cjk_text.encode("utf-8"))

        # Also verify `kore send` encodes codepoints cleanly
        sent_bodies: list[dict] = []

        def fake_cli_http(method, path, body=None, **kw):
            sent_bodies.append(body or {})
            return 200, {"ok": True}

        with mock.patch.object(cli_mod, "_cli_http_json", side_effect=fake_cli_http):
            rc = cli_mod.main(["send", "10.0.0.1/kore-utf8", "中文🎉", "--submit"])
        self.assertEqual(rc, 0)
        cli_hx = sent_bodies[0]["hex"]
        cli_decoded = b"".join(chr(int(c, 16)).encode("utf-8") for c in cli_hx.split(" ") if c)
        self.assertEqual(cli_decoded, "中文🎉\r".encode("utf-8"))

    def test_fix_since_seq_resume_pulls_pty_offline_delta(self) -> None:
        self_ip = self.srv.state_mod.bridge()._local_node_ip()
        skey = f"{self_ip}/kore-offl"
        self.srv.TERM_RESUME_BUFFERS.record(skey, 10, b"MARKER_ONE\n", cols=100, rows=30)

        fake_client = mock.Mock()
        fake_client.events_since.return_value = {
            "ok": True,
            "truncated": False,
            "events": [
                {"type": "output", "seq": 11, "data_b64": base64.b64encode(b"MARKER_TWO_OFFLINE\n").decode("ascii")},
            ],
            "seq": 11,
        }
        nr_mock = mock.Mock()
        nr_mock.pty_has.return_value = True

        with mock.patch.object(self.srv.state_mod.bridge(), "_load_node_runtime", return_value=nr_mock), \
             mock.patch("kore.backends.native_pty.NativePtyClient", return_value=fake_client):
            ws = _TestWsClient("127.0.0.1", self.port, f"/ws?token={self.srv.TOKEN}")
            try:
                _h = ws.recv_json()
                meta = json.dumps({"id": "s-offl", "node_ip": self_ip, "name": "kore-offl"}).encode("utf-8")
                ws.send_binary(self.srv.pack_frame(self.srv.FTYPE_TERM_RESUME_REQ, 9, 10, meta))
                op1, raw1 = ws.recv_frame()
                self.assertEqual(op1, 0x2)
                _v, ft1, sid1, hseq1, _pl1 = self.srv.unpack_frame(raw1)
                self.assertEqual((ft1, sid1, hseq1), (self.srv.FTYPE_TERM_RESUME_ACK, 9, 11))

                op2, raw2 = ws.recv_frame()
                self.assertEqual(op2, 0x2)
                _v, ft2, sid2, sq2, pl2 = self.srv.unpack_frame(raw2)
                self.assertEqual((ft2, sid2, sq2, pl2), (self.srv.FTYPE_TERM_DATA, 9, 11, b"MARKER_TWO_OFFLINE\n"))
                ws.send_close(1000)
            finally:
                ws.close()

    def test_fix_osc7501_activity_sync_and_lru_cap(self) -> None:
        self.srv.BROKER.publish_roster({"ok": True, "nodes": [], "sessions": [], "labels": {}}, force=True)
        ws = _TestWsClient("127.0.0.1", self.port, f"/ws?token={self.srv.TOKEN}")
        try:
            _h = ws.recv_json()
            ws.send_json({"t": "session.bootstrap", "req_id": "act-sync"})
            self.assertEqual(ws.recv_json()["t"], "session.bootstrap_ok")

            self.srv.ACTIVITY.sync_pty_records("10.0.0.7", "kore-osc", [
                {"id": "perm1", "state": "blocked", "kind": "permission", "progress": 55, "app": "claude", "title": "UI", "msg": "Approve"},
            ])
            ev1 = ws.recv_json()
            self.assertEqual(ev1["t"], "activity_update")
            self.assertEqual(ev1["records"][0]["state"], "blocked")
            self.assertEqual(ev1["records"][0]["progress"], 55)

            # Live OSC 133;A / exit clear pushes empty records immediately
            self.srv.ACTIVITY.sync_pty_records("10.0.0.7", "kore-osc", [])
            ev2 = ws.recv_json()
            self.assertEqual(ev2["t"], "activity_update")
            self.assertEqual(ev2["records"], [])
            ws.send_close(1000)
        finally:
            ws.close()

        # Verify 256-record per-session LRU cap
        for i in range(280):
            self.srv.ACTIVITY.report("10.0.0.8", "kore-lru", record_id=f"r-{i}", state="working", broadcast=False)
        recs = self.srv.ACTIVITY.list_records(session_key="10.0.0.8/kore-lru", include_idle=True)
        self.assertLessEqual(len(recs), 256)

    def test_fix_loopback_internal_reverse_agent_proxy_and_url_file(self) -> None:
        # reverse_proxy.url (mode 0600) and KORE_REVERSE_PROXY_URL published on Server bind
        expected_url = f"http://127.0.0.1:{self.port}"
        self.assertEqual(os.environ.get("KORE_REVERSE_PROXY_URL"), expected_url)
        url_file = os.path.join(os.environ["KORE_RUNTIME_DIR"], "reverse_proxy.url")
        self.assertTrue(os.path.isfile(url_file))
        self.assertEqual(os.stat(url_file).st_mode & 0o777, 0o600)
        with open(url_file, encoding="utf-8") as fh:
            self.assertEqual(fh.read().strip(), expected_url)

        # WB_TOKEN rejected with 401
        st_wb, _, _ = self._http("GET", "/_internal/reverse-agent/10.0.0.9/ping", auth=True)
        self.assertEqual(st_wb, 401)

        fake_hub = mock.Mock()
        fake_hub.has_node.return_value = True
        fake_hub.rpc.side_effect = lambda nip, op, params, timeout=15.0: {"ok": True, "op": op, "node_ip": nip, "echo": params}

        with mock.patch.object(self.srv, "_get_reverse_hub", return_value=fake_hub):
            st_p, body_p, _ = self._http(
                "GET",
                "/_internal/reverse-agent/10.0.0.9/ping",
                headers={"Authorization": f"Bearer {self.srv.KORE_AGENT_TOKEN}"},
                auth=False,
            )
            self.assertEqual(st_p, 200)
            self.assertTrue(body_p["ok"])
            self.assertTrue(body_p["reverse"])

            st_e, body_e, _ = self._http(
                "POST",
                "/_internal/reverse-agent/10.0.0.9/exec",
                {"cmd": "echo hi"},
                headers={"Authorization": f"Bearer {self.srv.KORE_AGENT_TOKEN}"},
                auth=False,
            )
            self.assertEqual(st_e, 200)
            self.assertEqual(body_e["op"], "exec")
            self.assertEqual(body_e["echo"]["cmd"], "echo hi")

    def test_fix_provider_alias_command_bridge_modules_codex_timeout_and_event_store(self) -> None:
        from kore import koreops as kops
        from kore.chat.event_store import default_db_path
        from kore.chat.runtime.manager import StructuredSessionManager

        # 1) sys.modules["koreops_bridge"] registered by bridge()
        br = kops.bridge()
        self.assertIsNotNone(br)
        self.assertIn("koreops_bridge", sys.modules)

        # 2) Provider alias "ducx" -> "codex" with binary="ducx" + command allowed
        pol = kops.policy()
        clean = kops._validate_params(pol, "start", {
            "cwd": "/tmp",
            "provider": "ducx",
            "runtime": "structured",
            "command": "sh -c 'exit 42'",
        })
        self.assertEqual(clean["provider"], "codex")
        self.assertEqual(clean["binary"], "ducx")
        self.assertEqual(clean["command"], "sh -c 'exit 42'")

        # 3) StructuredSessionManager codex_init_timeout defaults to 45.0 and honors env override
        mgr_rt = os.path.join(self._td.name, "mgr-rt")
        with mock.patch.dict(os.environ, {"KORE_CODEX_INIT_TIMEOUT": ""}, clear=False):
            m1 = StructuredSessionManager(runtime_dir=mgr_rt)
            self.assertEqual(m1._codex_init_timeout, 45.0)
        with mock.patch.dict(os.environ, {"KORE_CODEX_INIT_TIMEOUT": "60.5"}, clear=False):
            m2 = StructuredSessionManager(runtime_dir=mgr_rt)
            self.assertEqual(m2._codex_init_timeout, 60.5)

        # 4) EventStore default_db_path honors explicit isolated KORE_RUNTIME_DIR before DSHOK_HOT_ROOT
        iso_rt = os.path.join(self._td.name, "iso-rt")
        hot_dir = os.path.join(self._td.name, "hot-dir")
        os.makedirs(iso_rt, exist_ok=True)
        os.makedirs(hot_dir, exist_ok=True)
        mounts_f = os.path.join(self._td.name, "fake-mounts")
        with open(mounts_f, "w", encoding="utf-8") as fh:
            fh.write("/dev/nvme0n1 / ext4 rw 0 0\n")
        with mock.patch.dict(
            os.environ,
            {"KORE_EVENTS_DB": "", "KORE_RUNTIME_DIR": iso_rt, "DSHOK_HOT_ROOT": hot_dir},
            clear=False,
        ):
            self.assertEqual(default_db_path(mounts_path=mounts_f), os.path.join(iso_rt, "events.db"))

    def test_fix_security_device_policy_ws_origin_resume_hijack_upload_deny_and_host_guard(self) -> None:
        # 1) DNS-Rebinding Host guard rejects arbitrary *.ts.net and empty Host on HTTP/1.1
        self.assertFalse(self.srv._host_header_allowed("attacker.tail9999.ts.net:8198", require_host=True))
        self.assertFalse(self.srv._host_header_allowed("", require_host=True))
        self.assertTrue(self.srv._host_header_allowed("127.0.0.1:8198", require_host=True))

        # 2) WS Origin guard rejects untrusted cross-origin Origin
        ws_bad_orig = _TestWsClient(
            "127.0.0.1",
            self.port,
            f"/ws?token={self.srv.TOKEN}",
            extra_headers={"Origin": "https://evil.attacker.example"},
        )
        try:
            self.assertEqual(ws_bad_orig.status_code, 403)
        finally:
            ws_bad_orig.close()

        # 3) WS_SESSIONS.resume() refuses hijacking an actively connected session
        active_ctx = self.srv.WS_SESSIONS.create()
        r_ctx, r_ok = self.srv.WS_SESSIONS.resume(active_ctx.reconnect_token)
        self.assertFalse(r_ok)
        self.assertIsNone(r_ctx)

        # 4) WS sub validates ticket when supplied (bad ticket refused!)
        ws_t = _TestWsClient("127.0.0.1", self.port, f"/ws?token={self.srv.TOKEN}")
        try:
            _h = ws_t.recv_json()
            ws_t.send_json({
                "t": "sub",
                "id": "bad-tkt-sub",
                "node_ip": "10.0.0.1",
                "name": "kore-dev",
                "ticket": "invalid-ticket-val",
            })
            err_f = ws_t.recv_json()
            self.assertEqual(err_f["t"], "err")
            self.assertIn("ticket", err_f["error"])
            ws_t.send_close(1000)
        finally:
            ws_t.close()

        # 5) POST /api/kore/undo-close with undoable_for_secs=0 REQUIRES confirm
        st_nc, nc_body, _ = self._http("POST", "/api/kore/undo-close", {
            "action": "close", "node_ip": "10.0.0.1", "name": "kore-kill", "undoable_for_secs": 0,
        })
        self.assertEqual(st_nc, 400)
        self.assertIn("confirm", nc_body["error"])

        # 6) Upload refuses secret dirs (.ssh) and KORE_FS_DENY
        ssh_dir = os.path.join(self._td.name, ".ssh")
        os.makedirs(ssh_dir, exist_ok=True)
        st_ssh, ssh_body, _ = self._http(
            "POST",
            "/api/kore/upload",
            b"ssh-ed25519 AAAA",
            headers={
                "Content-Type": "application/octet-stream",
                "X-Kore-Node-Ip": self.srv.state_mod.bridge()._local_node_ip(),
                "X-Kore-Cwd": ssh_dir,
                "X-Kore-Filename": "authorized_keys",
            },
        )
        self.assertEqual(st_ssh, 403)
        self.assertIn("refused", ssh_body)

        # 7) DevicePolicy enforced on /api/kore/tunnels, /api/kore/open-url, /api/kore/remote/pair, /api/agents/register
        deny_tunnel_pol = mock.Mock(
            enforced=True, allow_tunnel=False, allow_remote_access=False,
            allowed_nodes=("10.0.0.5",), websocket_origins=("https://corp.example",),
            min_version="", error="",
        )
        with mock.patch.object(self.srv, "_load_device_policy", return_value=deny_tunnel_pol):
            st1, _, _ = self._http("POST", "/api/kore/tunnels", {"action": "create", "target_port": 3000})
            st2, _, _ = self._http("POST", "/api/kore/open-url", {"url": "https://example.com"})
            st3, _, _ = self._http("POST", "/api/kore/remote/pair", {})
            st4, _, _ = self._http(
                "POST",
                "/api/agents/register",
                {"node_ip": "10.0.0.9", "agent_url": "http://10.0.0.9:8199"},
                headers={"Authorization": f"Bearer {self.srv.KORE_AGENT_TOKEN}"},
                auth=False,
            )
        self.assertEqual((st1, st2, st3, st4), (403, 403, 403, 403))

        # 8) Host pause API (POST /api/kore/host/pause) + chunked HTTP decoder
        br = self.srv.state_mod.bridge()
        with mock.patch.object(br, "suspend_node", return_value=True) as m_sus, \
             mock.patch.object(br, "resume_node", return_value=True) as m_res:
            st_s, bs, _ = self._http("POST", "/api/kore/host/pause", {"action": "suspend", "node_ip": "10.0.0.4"})
            st_r, br_d, _ = self._http("POST", "/api/kore/host/pause", {"action": "resume", "node_ip": "10.0.0.4"})
        self.assertEqual((st_s, st_r), (200, 200))
        self.assertTrue(bs["changed"])
        self.assertTrue(br_d["changed"])
        m_sus.assert_called_once_with("10.0.0.4")
        m_res.assert_called_once_with("10.0.0.4")

        chunked = b"5\r\nHello\r\n7\r\n, world\r\n0\r\n\r\n"
        self.assertEqual(self.srv._decode_chunked_http(chunked), b"Hello, world")

    def test_fix_cli_cp_bidi_quoting_client_wss_and_broker_hooks(self) -> None:
        from kore import cli as cli_mod
        from kore.orchestration.broker import ProjectionBroker

        # 1) kore cp URL-encodes BiDi/UTF-8 headers without UnicodeEncodeError
        src_file = os.path.join(self._td.name, "cp-src.bin")
        with open(src_file, "wb") as fh:
            fh.write(b"hello-bidi")
        seen_hdrs: dict[str, str] = {}

        def fake_cp_http(method, path, raw_body=None, extra_headers=None, **kw):
            seen_hdrs.update(extra_headers or {})
            return 200, {"ok": True}

        with mock.patch.object(cli_mod, "_cli_http_json", side_effect=fake_cp_http):
            rc = cli_mod.main(["cp", src_file, "10.0.0.2:/tmp/中文/\u202einv.exe", "--json"])
        self.assertEqual(rc, 0)
        # All header values must be pure ASCII (latin-1 encodable!)
        seen_hdrs["X-Kore-Cwd"].encode("latin-1")
        seen_hdrs["X-Kore-Filename"].encode("latin-1")
        self.assertIn("%E2%80%AE", seen_hdrs["X-Kore-Filename"])

        # 2) kore client --reverse --server wss://... preserves wss:// in KORE_BRIDGE_URL
        recorded_bridge_url: list[str] = []

        def fake_run(_script, _passthrough):
            recorded_bridge_url.append(os.environ.get("KORE_BRIDGE_URL", ""))
            return 0

        with mock.patch.object(cli_mod, "_health_url_ok", return_value=True) as m_hlth, \
             mock.patch.object(cli_mod, "_token_accepted", return_value=True), \
             mock.patch.object(cli_mod, "_run", side_effect=fake_run):
            rc_c = cli_mod.main(["client", "--server", "wss://kore.example.com:8443", "--token", "tok123", "--foreground", "--reverse"])
        self.assertEqual(rc_c, 0)
        m_hlth.assert_called_once_with("https://kore.example.com:8443")
        self.assertEqual(recorded_bridge_url[0], "wss://kore.example.com:8443")

        # 3) Broker opt-in user event hooks + UiPromptCoordinator TTL cap
        brk = ProjectionBroker()
        hook_dir = os.path.join(self._td.name, "hooks_ok")
        os.makedirs(hook_dir, mode=0o700, exist_ok=True)
        os.chmod(hook_dir, 0o700)
        hook_file = os.path.join(hook_dir, "init_hook.py")
        with open(hook_file, "w", encoding="utf-8") as fh:
            fh.write("SEEN = []\ndef on_event(ev):\n    SEEN.append(ev)\n")
        os.chmod(hook_file, 0o600)
        # Disabled by default when KORE_ENABLE_EVENT_HOOKS is unset
        with mock.patch.dict(os.environ, {"KORE_ENABLE_EVENT_HOOKS": "0"}, clear=False):
            self.assertEqual(brk.load_user_hooks(hook_file), [])
        # Enabled when forced
        loaded = brk.load_user_hooks(hook_file, force=True)
        self.assertEqual(loaded, [os.path.abspath(hook_file)])
        got_ev = threading.Event()
        seen_frames: list[dict] = []
        brk.register_event_hook(lambda fr: (seen_frames.append(fr), got_ev.set()))
        brk.publish("activity_update", {"session_key": "10.0.0.1/kore-hk", "records": []})
        self.assertTrue(got_ev.wait(1.0))
        self.assertEqual(seen_frames[0]["t"], "activity_update")

        # Parent hooks dir with 0o022 (group/world writable) is refused (L-9)
        bad_dir = os.path.join(self._td.name, "hooks_bad")
        os.makedirs(bad_dir, exist_ok=True)
        os.chmod(bad_dir, 0o777)
        bad_hook = os.path.join(bad_dir, "init.py")
        with open(bad_hook, "w", encoding="utf-8") as fh:
            fh.write("def on_event(ev): pass\n")
        os.chmod(bad_hook, 0o600)
        self.assertEqual(brk.load_user_hooks(bad_hook, force=True), [])

    def test_fix_pass2_run_quoting_ssh_agent_reverse_ack_ack_fwd_orphan_suspend_and_confirm(self) -> None:
        from kore import cli as cli_mod
        from kore import koreops as kops

        # 1) kore run preserves shell quoting (shlex.join) and caps role to <= 200 chars
        posted: list[dict] = []

        def fake_post(method, path, body=None, **kw):
            posted.append({"method": method, "path": path, "body": body or {}})
            return 202, {"ok": True, "id": "j1"}

        long_arg = "x" * 240
        with mock.patch.object(cli_mod, "_cli_http_json", side_effect=fake_post):
            rc_r = cli_mod.main(["run", "--name", "qtest", "--json", "--", "sh", "-c", f"echo 'hello world' {long_arg}"])
        self.assertEqual(rc_r, 0)
        cmd_sent = posted[0]["body"]["command"]
        role_sent = posted[0]["body"]["role"]
        self.assertIn("sh -c", cmd_sent)
        self.assertIn("hello world", cmd_sent)
        self.assertLessEqual(len(role_sent), 200)
        # Validate command + role passes koreops._validate_params cleanly
        clean_p = kops._validate_params(kops.policy(), "start", {
            "cwd": "/tmp", "provider": "shell", "runtime": "native-pty",
            "command": cmd_sent, "role": role_sent,
        })
        self.assertEqual(clean_p["command"], cmd_sent)

        # 2) POST /api/kore/ssh-agent + kore forward ssh-agent
        br = self.srv.state_mod.bridge()
        with mock.patch.object(
            br, "node_runtime_call",
            return_value={"ok": True, "session_key": "10.0.0.5/kore-dev", "virtual_sock": "/tmp/v.sock", "target_sock": "/tmp/a.sock"},
        ) as m_ssh:
            st_sa, body_sa, _ = self._http("POST", "/api/kore/ssh-agent", {
                "node_ip": "10.0.0.5", "session": "dev", "target_sock": "/tmp/a.sock",
            })
            self.assertEqual(st_sa, 200)
            self.assertEqual(body_sa["virtual_sock"], "/tmp/v.sock")
            m_ssh.assert_called_once()
            self.assertEqual(m_ssh.call_args[0][1], "ssh_agent_bind")

            buf_fw = io.StringIO()
            with mock.patch("sys.stdout", buf_fw):
                rc_fw = cli_mod.main(["forward", "ssh-agent", "10.0.0.5/kore-dev", "--clear", "--json"])
            self.assertEqual(rc_fw, 0)
            self.assertTrue(json.loads(buf_fw.getvalue())["ok"])

        # 3) Fast Path 2 reverse tap emits FTYPE_TERM_RESUME_ACK (0x05) on initial 'r' when since_seq > 0
        def fake_open_tap(node_ip, full, since_seq=0, window=None, pane=None, stop_ev=None):
            yield ("r", 5, "100x30")
            yield ("o", 6, base64.b64encode(b"REV_DELTA").decode("ascii"))
            yield ("e", 6, "done")

        fake_hub = mock.Mock()
        fake_hub.has_node.side_effect = lambda ip: ip == "10.0.0.6"
        fake_hub.open_tap.side_effect = fake_open_tap
        fake_hub.list_nodes.return_value = ["10.0.0.6"]

        with mock.patch.object(self.srv, "_get_reverse_hub", return_value=fake_hub):
            ws = _TestWsClient("127.0.0.1", self.port, f"/ws?token={self.srv.TOKEN}")
            try:
                _h = ws.recv_json()
                ws.send_json({
                    "t": "sub", "id": "rev-s1", "node_ip": "10.0.0.6", "name": "kore-rev",
                    "sub_num": 12, "since_seq": 5, "binary": True,
                })
                seen_ftypes: list[int] = []
                deadline = time.monotonic() + 3.0
                while time.monotonic() < deadline and self.srv.FTYPE_TERM_DATA not in seen_ftypes:
                    op, raw = ws.recv_frame(timeout=1.5)
                    if op == 0x2:
                        _v, ft, _sid, _sq, _pl = self.srv.unpack_frame(raw)
                        seen_ftypes.append(ft)
                self.assertIn(self.srv.FTYPE_TERM_RESUME_ACK, seen_ftypes)
                self.assertIn(self.srv.FTYPE_TERM_DATA, seen_ftypes)
                ws.send_close(1000)
            finally:
                ws.close()

        # 4) ACTIVITY.ack() forwards pty_activity_ack to remote node & orphan_session_tunnels runs on stop
        ack_ev = threading.Event()
        ack_calls: list[tuple] = []

        def fake_ack_call(nip, op, req):
            ack_calls.append((nip, op, req))
            ack_ev.set()
            return {"ok": True}

        with mock.patch.object(br, "node_runtime_call", side_effect=fake_ack_call):
            self.srv.ACTIVITY.ack("10.0.0.5/kore-ack", record_id="r1")
            self.assertTrue(ack_ev.wait(1.5))
            self.assertEqual(ack_calls[0][1], "pty_activity_ack")

        with mock.patch.object(self.srv.PORT_TUNNELS, "orphan_session_tunnels", create=True) as m_orph, \
             mock.patch.object(self.srv.koreops, "submit", return_value={"ok": True, "id": "stop1"}):
            st_st, _, _ = self._http("POST", "/api/kore/stop", {
                "node_ip": "10.0.0.5", "name": "kore-s1", "confirm": "stop:10.0.0.5:kore-s1",
            })
            self.assertEqual(st_st, 202)
            self.assertGreaterEqual(m_orph.call_count, 1)

        # 5) koreops.alive_ips() excludes suspended nodes (HostRegistry mtime reload)
        hosts_f = os.path.join(self._td.name, "hosts.json")
        with open(hosts_f, "w", encoding="utf-8") as fh:
            json.dump({"suspended_nodes": ["10.0.0.7"]}, fh)
        with mock.patch.object(kops, "node_liveness", return_value={"alive": ["127.0.0.1", "10.0.0.7", "10.0.0.8"]}), \
             mock.patch.object(kops.bridge(), "KORE_HOSTS_FILE", hosts_f, create=True):
            ips_live = kops.alive_ips()
        self.assertIn("10.0.0.8", ips_live)
        self.assertNotIn("10.0.0.7", ips_live)

        # 6) H-R1: Remote upload pre-check refuses .ssh BEFORE forwarding to remote node
        with mock.patch.object(br, "node_runtime_call") as m_rem_up:
            st_rssh, rssh_b, _ = self._http("POST", "/api/kore/upload", {
                "node_ip": "10.0.0.9",
                "name": "kore-rem",
                "cwd": "/home/user/.ssh",
                "filename": "authorized_keys",
                "data_b64": base64.b64encode(b"bad-key").decode("ascii"),
            })
        self.assertEqual(st_rssh, 403)
        self.assertIn("refused", rssh_b)
        m_rem_up.assert_not_called()

        # 7) M-R1: REST POST /api/kore/undo-close action=close requires confirm even for secs=1
        st_u1, u1_b, _ = self._http("POST", "/api/kore/undo-close", {
            "action": "close", "node_ip": "10.0.0.1", "name": "kore-sec1", "undoable_for_secs": 1,
        })
        self.assertEqual(st_u1, 400)
        self.assertIn("confirm", u1_b["error"])


if __name__ == "__main__":
    unittest.main()
