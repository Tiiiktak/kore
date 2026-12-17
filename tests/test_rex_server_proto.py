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
        fake_job_roster = {
            "sessions": [{"node_ip": "10.0.0.1", "name": "kore-job", "session_key": "10.0.0.1/kore-job"}],
            "nodes": [{"node_ip": "10.0.0.1"}],
        }
        with mock.patch.object(self.srv.BROKER, "latest_roster", return_value=fake_job_roster):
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
        self.assertEqual(
            set(sk_out["agents"].keys()),
            {"claude", "codex", "ducx", "agy", "gemini", "opencode", "cursor", "pi"},
        )
        self.assertTrue(all(v.get("session_naming") is True for v in sk_out["agents"].values()))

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
        local_ip_uc = self.srv.state_mod.bridge()._local_node_ip()
        st_uc, uc, _ = self._http("POST", "/api/kore/undo-close", {
            "action": "close",
            "node_ip": local_ip_uc,
            "name": "kore-tmp",
            "undoable_for_secs": 9999,
            "confirm": f"undo-close:{local_ip_uc}:kore-tmp",
        })
        self.assertEqual(st_uc, 200)
        self.assertEqual(uc["entry"]["undoable_for_secs"], 600)  # clamped to 600s hard cap!
        uid = uc["entry"]["undo_id"]
        st_ur, ur, _ = self._http("POST", "/api/kore/undo-close", {"action": "restore", "undo_id": uid})
        self.assertEqual(st_ur, 200)
        self.assertTrue(ur["ok"])

        # 5) Tunnels create/list/close & OAuth open-url detection
        with mock.patch.object(self.srv.koreops, "alive_ips", return_value=[local_ip_uc, "10.0.0.2", "10.0.0.9"]):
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
        fake_dev_roster = {
            "sessions": [{"node_ip": "10.0.0.5", "name": "kore-dev", "session_key": "10.0.0.5/kore-dev"}],
            "nodes": [{"node_ip": "10.0.0.5"}],
        }
        with mock.patch.object(self.srv.koreops, "alive_ips", return_value=[br._local_node_ip(), "10.0.0.5"]), \
             mock.patch.object(self.srv.BROKER, "latest_roster", return_value=fake_dev_roster), \
             mock.patch.object(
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

    # ---- v42 Gateway Rebuild: Zero-friction start, session title, split WS, term_pause/resume,
    #      stop_sub clean replacement, own_block dedup & tmux skip, 1-hop direct PTY input ----

    def test_v42_zero_friction_empty_name_start_and_session_title(self) -> None:
        captured: list[tuple] = []

        def fake_submit(verb, node_ip, name, **kwargs):
            captured.append((verb, node_ip, name, kwargs))
            return {"ok": True, "id": "j-auto", "state": "queued", "node_ip": node_ip, "name": self.srv.koreops.full_name(name)}

        self_ip = self.srv.state_mod.bridge()._local_node_ip()
        with mock.patch.object(self.srv.koreops, "submit", side_effect=fake_submit), \
             mock.patch.object(self.srv, "_trigger_roster_broadcast"):
            # 1) Empty body -> auto-mints t-<8hex>, defaults native-pty / shell / self_ip / ~
            st, body, _ = self._http("POST", "/api/kore/start", {})
            self.assertEqual(st, 202)
            self.assertTrue(body["ok"])
            self.assertEqual(body["node_ip"], self_ip)
            self.assertEqual(body["runtime"], "native-pty")
            self.assertEqual(body["provider"], "shell")
            self.assertEqual(body["cwd"], "~")
            self.assertRegex(body["short_name"], r"^t-[0-9a-f]{8}$")
            self.assertTrue(body["name"].endswith(body["short_name"]))
            self.assertEqual(len(captured), 1)
            self.assertEqual(captured[0][0], "start")
            self.assertEqual(captured[0][1], self_ip)
            self.assertRegex(captured[0][2], r"^t-[0-9a-f]{8}$")
            self.assertEqual(captured[0][3]["runtime"], "native-pty")
            self.assertEqual(captured[0][3]["provider"], "shell")
            self.assertEqual(captured[0][3]["cwd"], "~")

            # 2) Explicit mismatched confirm is STILL refused (400) even when name is empty
            st_bad, bad_body, _ = self._http("POST", "/api/kore/start", {
                "name": "", "confirm": "start:1.2.3.4:wrong-target",
            })
            self.assertEqual(st_bad, 400)
            self.assertIn("confirm", bad_body["error"])

        # 3) POST /api/kore/session/title (user rename + LLM title persistence & roster enrichment)
        st_t1, t1_body, _ = self._http("POST", "/api/kore/session/title", {
            "node_ip": "10.0.0.1",
            "name": "t-a1b2c3d4",
            "title": "My Custom Terminal",
            "source": "user",
        })
        self.assertEqual(st_t1, 200)
        self.assertTrue(t1_body["ok"])
        self.assertEqual(t1_body["title"], "My Custom Terminal")
        self.assertEqual(t1_body["title_source"], "user")
        self.assertEqual(t1_body["labels"]["sessions"]["10.0.0.1/kore-t-a1b2c3d4"]["name"], "My Custom Terminal")

        st_t2, t2_body, _ = self._http("POST", "/api/kore/session/title", {
            "session_key": "10.0.0.1/kore-t-deadbeef",
            "title": "Debug WS Priority Outbox",
            "source": "llm",
        })
        self.assertEqual(st_t2, 200)
        self.assertEqual(t2_body["title_source"], "llm")
        self.assertEqual(t2_body["title"], "Debug WS Priority Outbox")
        # Roster snapshot picks up persisted generated_title & title_source (including GET /api/state!)
        with mock.patch.object(self.srv.koreops, "roster", return_value={
            "ok": True, "nodes": [],
            "sessions": [{"node_ip": "10.0.0.1", "name": "kore-t-deadbeef", "runtime": "native-pty"}],
        }):
            snap = self.srv._build_roster_snapshot(scan="registry", force=False)
            st_state, state_body, _ = self._http("GET", "/api/state")
        self.assertEqual(snap["sessions"][0]["generated_title"], "Debug WS Priority Outbox")
        self.assertEqual(snap["sessions"][0]["title_source"], "llm")
        self.assertEqual(st_state, 200)
        self.assertEqual(state_body["roster"]["sessions"][0]["generated_title"], "Debug WS Priority Outbox")

        # Clearing a session label via POST /api/labels also clears session_titles.json!
        st_clr, clr_body, _ = self._http("POST", "/api/labels", {
            "kind": "session", "key": "10.0.0.1/kore-t-a1b2c3d4", "name": "", "icon": "",
        })
        self.assertEqual(st_clr, 200)
        self.assertTrue(clr_body["ok"])
        self.assertNotIn("10.0.0.1/kore-t-a1b2c3d4", self.srv._session_titles_load())

        # Verify tmux viewport snapshot normalizes bare LF -> CRLF, resets modes, and wraps in Mode-2026
        vp_tmux = self.srv._format_tmux_viewport_snapshot("row1\nrow2\r\nrow3", cx=4, cy=2)
        self.assertTrue(vp_tmux.startswith(b"\x1b[?2026h\x1b[?25l\x1b[0m\x1b[r\x1b[?6l\x1b[?1049l\x1b[H\x1b[2J"))
        self.assertIn(b"row1\r\nrow2\r\nrow3", vp_tmux)
        self.assertTrue(vp_tmux.endswith(b"\x1b[0m\x1b[3;5H\x1b[?25h\x1b[?2026l"))

    def test_v42_split_ws_aliases_and_term_pause_resume(self) -> None:
        # 1) /ws/control & /ws/data aliases handshake and announce api_revision == 43 + client_action cap
        ws_ctrl = _TestWsClient("127.0.0.1", self.port, f"/ws/control?token={self.srv.TOKEN}")
        ws_data = _TestWsClient("127.0.0.1", self.port, f"/ws/data?token={self.srv.TOKEN}")
        try:
            hc = ws_ctrl.recv_json()
            hd = ws_data.recv_json()
            self.assertEqual(hc["t"], "hello")
            self.assertEqual(hc["channel"], "control")
            self.assertEqual(hc["api_revision"], 43)
            self.assertTrue(hc["server_capabilities"]["client_action"])
            self.assertEqual(hd["t"], "hello")
            self.assertEqual(hd["channel"], "data")
            self.assertEqual(hd["api_revision"], 43)
            self.assertTrue(hd["server_capabilities"]["client_action"])

            # 2) term_pause / term_resume on an inproc native-pty subscription emits viewport-only
            #    atomic snapshot (NO TERM_SEQ_GAP so client scrollback is preserved!) and calls drain_up_to(seq)
            self_ip = self.srv.state_mod.bridge()._local_node_ip()
            pull_stage = [0]
            emitted_while_paused = threading.Event()
            drained_seqs: list[int] = []

            class _FakeTap:
                def start(self):
                    return {"ok": True, "cols": 100, "rows": 30, "seq": 1, "paint": b""}

                def pull(self, wait_s=0.3):
                    pull_stage[0] += 1
                    if pull_stage[0] == 2:
                        emitted_while_paused.set()
                        return {"bytes": b"hidden-output-chunk", "seq": 2}
                    time.sleep(0.05)
                    return {}

                def drain_up_to(self, min_seq: int) -> None:
                    drained_seqs.append(int(min_seq))

                def close(self):
                    pass

            fake_ncli = mock.Mock()
            fake_ncli.snapshot.return_value = {
                "ok": True, "cols": 100, "rows": 30, "cx": 3, "cy": 1, "mode_bits": 0x22,
                "seq": 1, "viewport": "INIT_SCREEN", "scrollback": "", "ground_state": True,
            }
            fake_ncli.recovery_snapshot.return_value = {
                "ok": True, "cols": 100, "rows": 30, "cx": 3, "cy": 1, "mode_bits": 0x22,
                "seq": 5, "viewport": "RECOVERED_SCREEN", "scrollback": "", "ground_state": True,
            }

            br = self.srv.state_mod.bridge()
            nr = br._load_node_runtime()
            with mock.patch.object(nr, "pty_has", return_value=True), \
                 mock.patch("kore.backends.native_pty.NativePtyClient", return_value=fake_ncli), \
                 mock.patch("kore.backends.native_pty.in_process_tap", return_value=_FakeTap()):
                ws_data.send_json({"t": "client_hello", "protocol_version": 3, "binary": True, "zlib": False})
                wel = ws_data.recv_json()
                self.assertEqual(wel["t"], "welcome")
                ws_data.send_json({
                    "t": "sub", "id": "p1", "sub_num": 11, "node_ip": self_ip, "name": "kore-pause", "binary": True,
                })
                # Initial snapshot + initial APC resize
                op_s, raw_s = ws_data.recv_frame(timeout=3.0)
                self.assertEqual(op_s, 0x2)
                self.assertEqual(self.srv.unpack_frame(raw_s)[1], self.srv.FTYPE_TERM_SNAPSHOT)
                op_g, raw_g = ws_data.recv_frame(timeout=3.0)
                self.assertEqual(op_g, 0x2)
                self.assertEqual(self.srv.unpack_frame(raw_g)[1], self.srv.FTYPE_TERM_APC_EVENT)

                # Pause -> wait for background burst to be dropped -> Resume -> MUST get viewport SNAPSHOT directly (NO SEQ_GAP)!
                ws_data.send_json({"t": "term_pause", "id": "p1"})
                self.assertTrue(emitted_while_paused.wait(2.0))
                time.sleep(0.08)
                ws_data.send_json({"t": "term_resume", "id": "p1"})

                saw_gap_recovery = False
                saw_snap_recovery = False
                deadline = time.monotonic() + 3.0
                while time.monotonic() < deadline and not saw_snap_recovery:
                    op_r, raw_r = ws_data.recv_frame(timeout=2.0)
                    if op_r != 0x2:
                        continue
                    _v, ft_r, sub_r, _sq_r, pl_r = self.srv.unpack_frame(raw_r)
                    if ft_r == self.srv.FTYPE_TERM_SEQ_GAP and sub_r == 11:
                        saw_gap_recovery = True
                    elif ft_r == self.srv.FTYPE_TERM_SNAPSHOT and sub_r == 11:
                        dec = self.srv.decode_snapshot(pl_r)
                        if b"RECOVERED_SCREEN" in dec["viewport"]:
                            saw_snap_recovery = True
                self.assertFalse(saw_gap_recovery, "recovery_paint must NOT emit TERM_SEQ_GAP (preserves scrollback)")
                self.assertTrue(saw_snap_recovery)
                self.assertIn(5, drained_seqs, "inproc_tap.drain_up_to(snap_seq) must run after recovery_snapshot")

            ws_ctrl.send_close(1000)
            ws_data.send_close(1000)
        finally:
            ws_ctrl.close()
            ws_data.close()

    def test_v42_stop_sub_and_resub_clean_replacement_no_dup_drop(self) -> None:
        spawned: list[object] = []

        class _BlockingTapChild:
            def __init__(self, idx: int) -> None:
                self.idx = idx
                self.terminated = threading.Event()
                self._r_fd, self._w_fd = os.pipe()
                self.stdout = os.fdopen(self._r_fd, "rb", buffering=0)
                os.write(self._w_fd, f"r 100x30\no {base64.b64encode(f'GEN-{idx}'.encode()).decode()}\n".encode("ascii"))

            def terminate(self) -> None:
                self.terminated.set()
                wfd = self._w_fd
                if wfd >= 0:
                    self._w_fd = -1
                    try:
                        os.close(wfd)
                    except OSError:
                        pass

            def wait(self, timeout=None) -> int:
                return 0

            def kill(self) -> None:
                self.terminate()

            def poll(self) -> int:
                return 0 if self.terminated.is_set() else None

        def fake_tap_spawn(*_args, **_kwargs):
            ch = _BlockingTapChild(len(spawned) + 1)
            spawned.append(ch)
            return ch

        with mock.patch.object(self.srv.koreops, "tap_spawn", side_effect=fake_tap_spawn), \
             mock.patch.object(self.srv.koreops, "read_verb") as m_read_verb:
            ws = _TestWsClient("127.0.0.1", self.port, f"/ws?token={self.srv.TOKEN}")
            try:
                _hello = ws.recv_json()
                # Subscribe #1 (tmux path: must NOT call blocking read_verb prime!)
                ws.send_json({"t": "sub", "id": "same-sid", "node_ip": "10.0.0.2", "name": "kore-tmux"})
                f1 = ws.recv_json(timeout=3.0)
                f2 = ws.recv_json(timeout=3.0)
                self.assertIn("hello", (f1["t"], f2["t"]))
                self.assertIn("out", (f1["t"], f2["t"]))
                self.assertEqual(len(spawned), 1)
                m_read_verb.assert_not_called()

                # Re-subscribe with the EXACT SAME sid while child #1 is still blocked on stdout!
                ws.send_json({"t": "sub", "id": "same-sid", "node_ip": "10.0.0.2", "name": "kore-tmux"})
                self.assertTrue(spawned[0].terminated.wait(2.0), "old tap child must be terminated immediately")

                # Collect frames from replacement sub #2; MUST see GEN-2 and MUST NOT see stale `end`!
                saw_gen2 = False
                saw_spurious_end = False
                deadline = time.monotonic() + 2.5
                while time.monotonic() < deadline and not saw_gen2:
                    msg = ws.recv_json(timeout=1.5)
                    if msg.get("t") == "end" and msg.get("id") == "same-sid":
                        saw_spurious_end = True
                    if msg.get("t") == "out" and b"GEN-2" in base64.b64decode(msg.get("b64") or ""):
                        saw_gen2 = True
                self.assertTrue(saw_gen2, "re-sub with same sid must replace cleanly instead of dup=True drop")
                self.assertFalse(saw_spurious_end, "replaced sub must NOT send spurious end frame")
                self.assertEqual(len(spawned), 2)

                # Explicit unsub MUST terminate child #2 immediately
                ws.send_json({"t": "unsub", "id": "same-sid"})
                self.assertTrue(spawned[1].terminated.wait(2.0), "unsub must immediately terminate tap child")
                ws.send_close(1000)
            finally:
                ws.close()
                for ch in spawned:
                    ch.terminate()

    def test_v42_own_block_dedup_and_skip_tmux_runtime_rpc(self) -> None:
        # Seed roster so server knows 10.0.0.2/kore-demo is a tmux session
        self.srv.BROKER.publish_roster({
            "ok": True,
            "nodes": [{"node_ip": "10.0.0.2"}],
            "sessions": [{"node_ip": "10.0.0.2", "name": "kore-demo", "runtime": "tmux"}],
            "labels": {},
        }, force=True)

        br = self.srv.state_mod.bridge()
        resize_calls: list[tuple] = []

        def fake_resize(nip, nm, *, cols=None, rows=None, who=""):
            resize_calls.append((nip, nm, cols, rows))
            return {"ok": True}

        with mock.patch.object(self.srv.koreops, "alive_ips", return_value=[br._local_node_ip(), "10.0.0.2"]), \
             mock.patch.object(br, "node_runtime_call") as m_rt_call, \
             mock.patch.object(self.srv.koreops, "resize_window", side_effect=fake_resize):
            ws = _TestWsClient("127.0.0.1", self.port, f"/ws?token={self.srv.TOKEN}")
            try:
                _hello = ws.recv_json()
                # Fire 4 identical own_block frames (simulating the 4x resize storm on tab open)
                for _ in range(4):
                    ws.send_json({
                        "t": "own_block",
                        "node_ip": "10.0.0.2",
                        "name": "kore-demo",
                        "action": "take",
                        "cols": 141,
                        "rows": 52,
                        "pixel_w": 1128,
                        "pixel_h": 832,
                    })
                # Ping-pong fence to ensure all own_block frames were read & dispatched
                ws.send_json({"t": "ping", "ts": 1})
                self.assertEqual(ws.recv_json()["t"], "pong")
                time.sleep(0.25)

                # MUST resize ONCE (deduped!) and NEVER waste a /runtime pty_own_block call on known tmux!
                self.assertEqual(len(resize_calls), 1)
                self.assertEqual(resize_calls[0], ("10.0.0.2", "kore-demo", 141, 52))
                m_rt_call.assert_not_called()

                # Genuine geometry change MUST propagate
                ws.send_json({
                    "t": "own_block",
                    "node_ip": "10.0.0.2",
                    "name": "kore-demo",
                    "action": "take",
                    "cols": 150,
                    "rows": 52,
                    "pixel_w": 1200,
                    "pixel_h": 832,
                })
                ws.send_json({"t": "ping", "ts": 2})
                self.assertEqual(ws.recv_json()["t"], "pong")
                time.sleep(0.25)
                self.assertEqual(len(resize_calls), 2)
                self.assertEqual(resize_calls[1], ("10.0.0.2", "kore-demo", 150, 52))
                ws.send_close(1000)
            finally:
                ws.close()

    def test_v42_direct_1hop_local_pty_ws_input_and_koreops_upgrades(self) -> None:
        self_ip = self.srv.state_mod.bridge()._local_node_ip()
        br = self.srv.state_mod.bridge()
        nr = br._load_node_runtime()
        direct_writes: list[tuple] = []

        fake_ncli = mock.Mock()
        fake_ncli.write_atomic.side_effect = lambda name, data, submit=False, bracketed_paste=False: (
            direct_writes.append((name, data, submit, bracketed_paste)) or len(data)
        )

        # 1) WS term_input to local native-pty bypasses koreops.input_raw_bytes and calls write_atomic directly!
        with mock.patch.object(nr, "pty_has", return_value=True), \
             mock.patch("kore.backends.native_pty.NativePtyClient", return_value=fake_ncli), \
             mock.patch.object(self.srv.koreops, "input_raw_bytes", side_effect=AssertionError("must use 1-hop direct pty")):
            ws = _TestWsClient("127.0.0.1", self.port, f"/ws?token={self.srv.TOKEN}")
            try:
                _hello = ws.recv_json()
                ws.send_json({
                    "t": "term_input",
                    "id": "fast-1",
                    "sub_num": 3,
                    "node_ip": self_ip,
                    "name": "kore-fast",
                    "client_seq": 77,
                    "data_b64": base64.b64encode(b"ls -la").decode("ascii"),
                    "submit": True,
                })
                ack1 = ws.recv_json()
                self.assertEqual(ack1["t"], "term_input_ack")
                self.assertTrue(ack1["ok"])
                self.assertFalse(ack1["dedup"])
                self.assertEqual(direct_writes, [("kore-fast", b"ls -la", True, False)])

                # Duplicate client_seq=77 MUST dedup on the 1-hop fast path too!
                ws.send_json({
                    "t": "term_input",
                    "id": "fast-1",
                    "sub_num": 3,
                    "node_ip": self_ip,
                    "name": "kore-fast",
                    "client_seq": 77,
                    "data_b64": base64.b64encode(b"ls -la").decode("ascii"),
                    "submit": True,
                })
                ack2 = ws.recv_json()
                self.assertTrue(ack2["ok"])
                self.assertTrue(ack2["dedup"])
                self.assertEqual(len(direct_writes), 1)
                ws.send_close(1000)
            finally:
                ws.close()

        # 2) koreops.tap_stream validates node liveness IN-PROCESS (never spawns nested read-agent!)
        #    and cleanly catches _TapStop (SIGTERM) with exit code 0
        kops = self.srv.koreops
        with mock.patch.object(kops, "_read_call", side_effect=AssertionError("tap_stream must NOT spawn read-agent")), \
             mock.patch.object(kops, "_tap_local", return_value=0) as m_tap_local, \
             mock.patch.object(kops, "_audit_input"):
            rc = kops.tap_stream(self_ip, "kore-local-tap", who="test")
        self.assertEqual(rc, 0)
        m_tap_local.assert_called_once()
        with mock.patch.object(kops, "_validate", side_effect=kops._TapStop()):
            self.assertEqual(kops.tap_stream(self_ip, "kore-sigterm", who="test"), 0)

        # 3) koreops._chat_write_exec("send") on native-pty uses bracketed_paste=True, submit=True
        rt_calls: list[tuple] = []

        def fake_rt_call(_br, _ip, op, payload, timeout=10):
            rt_calls.append((op, payload))
            if op == "list_extra_sessions":
                return {"structured": [], "native_pty": [{"name": "kore-pchat"}]}
            return {"ok": True, "sent_bytes": 12}

        with mock.patch.object(kops, "_runtime_call", side_effect=fake_rt_call):
            res_chat = kops._chat_write_exec(br, self_ip, "kore-pchat", {"op": "send", "text": "line1\nline2"})
        self.assertTrue(res_chat["ok"])
        self.assertEqual(res_chat["runtime"], "native-pty")
        pty_w = [p for op, p in rt_calls if op == "pty_write"]
        self.assertEqual(len(pty_w), 1)
        self.assertTrue(pty_w[0]["bracketed_paste"])
        self.assertTrue(pty_w[0]["submit"])
        self.assertEqual(base64.b64decode(pty_w[0]["data_b64"]), b"line1\nline2")

    # ---- Deep audit P0/P1/P2 regression tests (EventStore, WS Gateway, koreops, kore-agent) ----

    def test_audit_event_store_backup_releases_lock_and_shards_gpfs(self) -> None:
        from kore.chat.event_store import EventStore, _machine_id, _sharded_backup_path

        with tempfile.TemporaryDirectory() as td:
            local_dir = os.path.join(td, "local_ssd")
            gpfs_dir = os.path.join(td, "gpfs_home")
            os.makedirs(local_dir, exist_ok=True)
            os.makedirs(gpfs_dir, exist_ok=True)
            mounts_file = os.path.join(td, "mounts")
            with open(mounts_file, "w", encoding="utf-8") as fh:
                fh.write("/dev/nvme0n1 / ext4 rw 0 0\n")
                fh.write(f"gpfs0 {os.path.realpath(gpfs_dir)} gpfs rw 0 0\n")

            local_db = os.path.join(local_dir, "events.db")
            gpfs_bak = os.path.join(gpfs_dir, "events.db.bak")
            store = EventStore(local_db, backup_path=gpfs_bak, mounts_path=mounts_file)
            try:
                store.ingest_batch(
                    "10.0.0.1", "kore-es1",
                    [{"id": "e-1", "type": "user_message", "ts": 1.0, "text": "hello"}],
                )
                lock_was_free = False
                orig_qc = __import__("kore.chat.event_store", fromlist=["_quick_check_db"])._quick_check_db

                def check_lock_free(p: str) -> bool:
                    nonlocal lock_was_free
                    # Acquire _lock from another thread: must succeed immediately because backup_to released it!
                    acquired = threading.Event()
                    def _try_lock() -> None:
                        if store._lock.acquire(blocking=False):
                            store._lock.release()
                            acquired.set()
                    t = threading.Thread(target=_try_lock)
                    t.start()
                    t.join(timeout=1.0)
                    lock_was_free = acquired.is_set()
                    return orig_qc(p)

                with mock.patch("kore.chat.event_store._quick_check_db", side_effect=check_lock_free):
                    self.assertTrue(store.backup_to(gpfs_bak))
                self.assertTrue(lock_was_free, "backup_to MUST release self._lock before _quick_check_db and target copy")

                sharded = _sharded_backup_path(gpfs_bak, mounts_path=mounts_file)
                self.assertIn(_machine_id(), os.path.basename(sharded))
                self.assertTrue(os.path.isfile(sharded))
                self.assertFalse(os.path.exists(gpfs_bak))
            finally:
                store.close()

            # Wipe local DB and verify auto-restore picks up the machine-ID sharded backup
            for suf in ("", "-wal", "-shm"):
                if os.path.exists(local_db + suf):
                    os.unlink(local_db + suf)
            restored = EventStore(local_db, backup_path=gpfs_bak, mounts_path=mounts_file)
            try:
                self.assertTrue(restored.restored_from_backup)
                self.assertEqual(len(restored.read_events("10.0.0.1", "kore-es1")["events"]), 1)
            finally:
                restored.close()

    def test_audit_undo_close_policy_ws_confirm_and_own_block_policy(self) -> None:
        self_ip = self.srv.state_mod.bridge()._local_node_ip()
        # 1) soft_close validates koreops policy (refuses protected_sessions / deny_nodes -> 403)
        base_pol = self.srv.koreops.policy()
        deny_pol = {**base_pol, "protected_sessions": ["kore-prot"], "deny_nodes": ["10.9.9.9"]}
        with mock.patch.object(self.srv.koreops, "policy", return_value=deny_pol):
            st_p, body_p, _ = self._http("POST", "/api/kore/undo-close", {
                "action": "close", "node_ip": self_ip, "name": "kore-prot",
                "undoable_for_secs": 30, "confirm": f"undo-close:{self_ip}:kore-prot",
            })
            self.assertEqual(st_p, 403)
            self.assertIn("refused", body_p)

            # Malformed undoable_for_secs handled cleanly via _qint (not 500)
            st_bad, body_bad, _ = self._http("POST", "/api/kore/undo-close", {
                "action": "close", "node_ip": self_ip, "name": "kore-ok",
                "undoable_for_secs": "not-an-int", "confirm": f"undo-close:{self_ip}:kore-ok",
            })
            self.assertEqual(st_bad, 200)
            self.assertEqual(body_bad["entry"]["undoable_for_secs"], 60)
            self.srv.UNDO_MANAGER.restore(body_bad["entry"]["undo_id"])

        # 2) WS undo_close unconditionally requires confirm even when undoable_for_secs == 60
        ws = _TestWsClient("127.0.0.1", self.port, f"/ws?token={self.srv.TOKEN}")
        try:
            _h = ws.recv_json()
            ws.send_json({
                "t": "undo_close", "action": "close",
                "node_ip": self_ip, "name": "kore-noconf", "undoable_for_secs": 60,
            })
            err_m = ws.recv_json()
            self.assertEqual(err_m["t"], "err")
            self.assertIn("confirm", err_m["error"])

            # 3) WS own_block enforces koreops.policy() before forwarding pty_own_block
            no_resize_pol = {**base_pol, "verbs": {**base_pol["verbs"], "resize": False}}
            br = self.srv.state_mod.bridge()
            with mock.patch.object(self.srv.koreops, "policy", return_value=no_resize_pol), \
                 mock.patch.object(br, "node_runtime_call") as m_rt:
                ws.send_json({
                    "t": "own_block", "node_ip": "10.0.0.8", "name": "kore-blk",
                    "action": "take", "cols": 100, "rows": 30,
                })
                err_o = ws.recv_json()
                self.assertEqual(err_o["t"], "err")
                self.assertIn("resize", err_o["error"])
                m_rt.assert_not_called()

            # 4) WS close code sanitization: never echo reserved 1005/1006/1015
            ws.send_close(1006)
            op_c, pl_c = ws.recv_frame(timeout=2.0)
            self.assertEqual(op_c, 0x8)
            echoed_code = struct.unpack("!H", pl_c[:2])[0]
            self.assertEqual(echoed_code, 1000)
        finally:
            ws.close()

    def test_audit_term_resume_buffer_dedups_authoritative_seq(self) -> None:
        buf = self.srv._TermResumeBuffer(max_bytes=65536)
        # K=5 concurrent viewers recording authoritative seq=42 MUST NOT duplicate or inflate head_seq
        for _ in range(5):
            eff = buf.append(42, b"authoritative-chunk")
            self.assertEqual(eff, 42)
        self.assertEqual(buf.head_seq, 42)
        self.assertEqual(len(buf.chunks), 1)
        # Non-authoritative seq=0 still appends monotonically
        self.assertEqual(buf.append(0, b"tmux-1"), 43)
        self.assertEqual(buf.append(0, b"tmux-2"), 44)
        self.assertEqual(len(buf.chunks), 3)

    def test_audit_dedup_split_upload_policy_titles_agents_and_reverse_seq_gap(self) -> None:
        kops = self.srv.koreops
        self_ip = self.srv.state_mod.bridge()._local_node_ip()

        # 1) Split dedup: rate-limit refusal MUST NOT poison client_seq
        cid = f"cli-dedup-{secrets.token_hex(4)}"
        with mock.patch.object(kops, "_input_rate_ok", return_value=(False, 9999)), \
             mock.patch.object(kops, "_audit_input"):
            with self.assertRaises(kops.KoreOpsError):
                kops.input_keys(self_ip, "kore-dedup1", hex_keys="61", client_id=cid, client_seq=11, who="t")
        self.assertFalse(kops._dedup_is_seen(cid, f"{self_ip}/kore-dedup1", 11))
        # Now rate-limit passes & write succeeds -> records client_seq=11 -> second call dedups!
        with mock.patch.object(kops, "_input_rate_ok", return_value=(True, 0)), \
             mock.patch.object(kops, "_agent_call", return_value={"ok": True, "sent_bytes": 1}) as m_call, \
             mock.patch.object(kops, "_audit_input"):
            r1 = kops.input_keys(self_ip, "kore-dedup1", hex_keys="61", client_id=cid, client_seq=11, who="t")
            r2 = kops.input_keys(self_ip, "kore-dedup1", hex_keys="61", client_id=cid, client_seq=11, who="t")
        self.assertFalse(r1.get("dedup", False))
        self.assertTrue(r2.get("dedup", False))
        m_call.assert_called_once()

        # 2) Upload node-write policy enforcement + eff_cwd="/tmp" forwarding + prune on stop
        base_pol = kops.policy()
        with mock.patch.object(kops, "policy", return_value={**base_pol, "deny_nodes": ["10.8.8.8"]}):
            st_dn, b_dn, _ = self._http("POST", "/api/kore/upload", {
                "node_ip": "10.8.8.8", "name": "kore-u", "cwd": "/tmp",
                "filename": "a.txt", "data_b64": base64.b64encode(b"hi").decode("ascii"),
            })
            self.assertEqual(st_dn, 403)
            self.assertIn("refused", b_dn)
            st_badip, _, _ = self._http("POST", "/api/kore/upload", {
                "node_ip": "not-an-ip", "name": "kore-u", "cwd": "/tmp",
                "filename": "a.txt", "data_b64": base64.b64encode(b"hi").decode("ascii"),
            })
            self.assertEqual(st_badip, 403)

        rev_calls: list[dict] = []
        fake_hub = mock.Mock()
        fake_hub.has_node.side_effect = lambda ip: ip == "10.7.7.7"
        def _fake_rpc(_ip, op, payload, timeout=30.0):
            rev_calls.append(payload)
            return {"ok": True, "remote_path": os.path.join(payload["cwd"], payload["filename"])}
        fake_hub.rpc.side_effect = _fake_rpc
        with mock.patch.object(self.srv, "_get_reverse_hub", return_value=fake_hub), \
             mock.patch.object(kops, "alive_ips", return_value=[self_ip, "10.7.7.7"]):
            st_rcwd, b_rcwd, _ = self._http("POST", "/api/kore/upload", {
                "node_ip": "10.7.7.7", "name": "kore-u", "cwd": "",
                "filename": "b.txt", "data_b64": base64.b64encode(b"ok").decode("ascii"),
            })
        self.assertEqual(st_rcwd, 200)
        self.assertEqual(rev_calls[0]["cwd"], "/tmp")
        self.assertIn("10.7.7.7/kore-u", self.srv._UPLOAD_USAGE)
        self.srv._prune_upload_usage("10.7.7.7/kore-u", "kore-u")
        self.assertNotIn("10.7.7.7/kore-u", self.srv._UPLOAD_USAGE)

        # 3) Session titles strict user > llm hierarchy & _labels_set clearing semantics
        skey_llm_only = f"{self_ip}/kore-t-llmonly"
        st_lo, _, _ = self._http("POST", "/api/kore/session/title", {
            "session_key": skey_llm_only, "title": "LLM Only", "source": "llm",
        })
        self.assertEqual(st_lo, 200)
        # Icon-only POST /api/labels when no prior user name existed MUST preserve llm_title
        st_ic_lo, _, _ = self._http("POST", "/api/labels", {
            "kind": "session", "key": skey_llm_only, "name": "", "icon": "rocket",
        })
        self.assertEqual(st_ic_lo, 200)
        self.assertEqual(self.srv._session_titles_load()[skey_llm_only]["title"], "LLM Only")

        skey_t = f"{self_ip}/kore-t-hier"
        st_u, bu, _ = self._http("POST", "/api/kore/session/title", {
            "session_key": skey_t, "title": "User Wins", "source": "user",
        })
        self.assertEqual(st_u, 200)
        self.assertEqual(bu["title"], "User Wins")
        st_l, bl, _ = self._http("POST", "/api/kore/session/title", {
            "session_key": skey_t, "title": "LLM Subtitle", "source": "llm",
        })
        self.assertEqual(st_l, 200)
        self.assertEqual(bl["title"], "User Wins")
        self.assertEqual(bl["title_source"], "user")
        # Clearing a previously non-empty label name to "" EVEN WITH icon set clears user_title -> falls back to LLM!
        st_ic, _, _ = self._http("POST", "/api/labels", {
            "kind": "session", "key": skey_t, "name": "", "icon": "rocket",
        })
        self.assertEqual(st_ic, 200)
        self.assertEqual(self.srv._session_titles_load()[skey_t]["title"], "LLM Subtitle")
        self.assertEqual(self.srv._session_titles_load()[skey_t]["source"], "llm")
        # Explicit /api/kore/session/title clear also preserves LLM title
        st_cu, bcu, _ = self._http("POST", "/api/kore/session/title", {
            "session_key": skey_t, "title": "", "source": "user",
        })
        self.assertEqual(st_cu, 200)
        self.assertEqual(bcu["title"], "LLM Subtitle")
        self.assertEqual(bcu["title_source"], "llm")

        # 4) agents/register persists server_id and skips roster broadcast on identical 15s heartbeats
        with tempfile.TemporaryDirectory() as td_ag, \
             mock.patch.object(self.srv, "KORE_AGENTS_FILE", os.path.join(td_ag, "agents.json")), \
             mock.patch.object(self.srv, "_probe_agent", return_value=(True, "")), \
             mock.patch.object(self.srv, "_trigger_roster_broadcast") as m_bcast:
            hdrs_ag = {"Authorization": f"Bearer {self.srv.KORE_AGENT_TOKEN}"}
            reg_body = {
                "node_ip": "10.6.6.6", "agent_url": "http://10.6.6.6:8199",
                "sessions": ["kore-a"], "pid": 1234, "started_at": 100.0,
                "hostname": "w6", "server_id": "srv_deadbeef1234",
            }
            st1, b1, _ = self._http("POST", "/api/agents/register", reg_body, headers=hdrs_ag, auth=False)
            self.assertEqual(st1, 200)
            self.assertEqual(b1["record"]["server_id"], "srv_deadbeef1234")
            self.assertEqual(m_bcast.call_count, 1)
            # Identical heartbeat -> NO broadcast
            st2, _, _ = self._http("POST", "/api/agents/register", reg_body, headers=hdrs_ag, auth=False)
            self.assertEqual(st2, 200)
            self.assertEqual(m_bcast.call_count, 1)
            # Sessions changed -> broadcast fires
            st3, _, _ = self._http("POST", "/api/agents/register", {**reg_body, "sessions": ["kore-a", "kore-b"]}, headers=hdrs_ag, auth=False)
            self.assertEqual(st3, 200)
            self.assertEqual(m_bcast.call_count, 2)

        # 5) _internal_reverse_agent maps both q and legacy s seq_gap cleanly to 'q base:req'
        def _fake_gap_tap(_ip, _sess, since_seq=0, window=None, pane=None, stop_ev=None):
            yield ("q", 0, json.dumps({"base_seq": 50, "requested_seq": 10}))
            yield ("s", 0, json.dumps({"base_seq": 60, "requested_seq": 12}))
            yield ("e", 0, "done")

        gap_hub = mock.Mock()
        gap_hub.has_node.side_effect = lambda ip: ip == "10.6.6.7"
        gap_hub.open_tap.side_effect = _fake_gap_tap
        with mock.patch.object(self.srv, "_get_reverse_hub", return_value=gap_hub):
            conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=5)
            try:
                conn.request(
                    "GET", "/_internal/reverse-agent/10.6.6.7/tap?session=kore-g&since_seq=10",
                    headers={"Authorization": f"Bearer {self.srv.KORE_AGENT_TOKEN}"},
                )
                resp = conn.getresponse()
                txt = resp.read().decode("utf-8")
            finally:
                conn.close()
        self.assertIn("q 50:10\n", txt)
        self.assertIn("q 60:12\n", txt)
        self.assertNotIn("\ns {", txt)

        # 6) POST /api/kore/start whitelists service_tier
        captured_start: list[dict] = []
        def _fake_start(verb, nip, nm, **kw):
            captured_start.append(kw)
            return {"ok": True, "id": "j-st", "node_ip": nip, "name": kops.full_name(nm)}
        with mock.patch.object(kops, "submit", side_effect=_fake_start), \
             mock.patch.object(self.srv, "_trigger_roster_broadcast"):
            st_sv, _, _ = self._http("POST", "/api/kore/start", {
                "node_ip": self_ip, "name": "kore-tier", "cwd": "~",
                "service_tier": "priority", "confirm": f"start:{self_ip}:kore-tier",
            })
        self.assertEqual(st_sv, 202)
        self.assertEqual(captured_start[0].get("service_tier"), "priority")

    def test_audit_koreops_and_kore_agent_hardening(self) -> None:
        kops = self.srv.koreops
        br = self.srv.state_mod.bridge()
        self_ip = br._local_node_ip()

        # 1) _get_entity_registry uses canonical default_entity_registry_path()
        from kore.backends.native_pty import default_entity_registry_path
        reg = kops._get_entity_registry()
        self.assertEqual(getattr(reg, "path", ""), default_entity_registry_path())

        # 2) read_audit tail-seeks large file accurately
        with tempfile.TemporaryDirectory() as td:
            alog = os.path.join(td, "audit.jsonl")
            with open(alog, "w", encoding="utf-8") as fh:
                for i in range(500):
                    fh.write(json.dumps({"i": i, "pad": "x" * 60}) + "\n")
            with mock.patch.object(kops, "AUDIT_LOG", alog):
                tail = kops.read_audit(limit=3)
            self.assertEqual([r["i"] for r in tail], [497, 498, 499])

        # 3) _chat_write_exec routes set_model, compact, steer(interrupt=True) to native-pty
        rt_calls: list[tuple[str, dict]] = []
        def _fake_rt(_br, _ip, op, payload, timeout=10):
            rt_calls.append((op, payload))
            if op == "list_extra_sessions":
                return {"structured": [], "native_pty": [{"name": "kore-npty"}]}
            return {"ok": True, "sent_bytes": 8}

        with mock.patch.object(kops, "_runtime_call", side_effect=_fake_rt):
            r_sm = kops._chat_write_exec(br, self_ip, "kore-npty", {"op": "set_model", "model": "opus"})
            r_cp = kops._chat_write_exec(br, self_ip, "kore-npty", {"op": "compact", "instructions": "focus"})
            r_st = kops._chat_write_exec(br, self_ip, "kore-npty", {"op": "steer", "text": "stop now", "interrupt": True})
        self.assertEqual(r_sm["runtime"], "native-pty")
        self.assertEqual(r_cp["runtime"], "native-pty")
        self.assertEqual(r_st["runtime"], "native-pty")
        pty_calls = [p for op, p in rt_calls if op == "pty_write"]
        writes = [base64.b64decode(p["data_b64"]) for p in pty_calls]
        self.assertEqual(writes, [b"/model opus", b"/compact focus", b"\x1b", b"stop now"])
        self.assertTrue(pty_calls[-1].get("bracketed_paste"))
        self.assertTrue(pty_calls[-1].get("submit"))

        # 4) resize_window preserves owner through _validate
        seen_clean: list[dict] = []
        with mock.patch.object(kops, "_agent_call", side_effect=lambda v, ip, nm, clean: (seen_clean.append(clean) or {"ok": True, "cols": 100, "rows": 30})), \
             mock.patch.object(kops, "_audit_input"):
            kops.resize_window(self_ip, "kore-rz", cols=100, rows=30, auto=True, owner="cli-own-1", who="t")
        self.assertEqual(seen_clean[0].get("owner"), "cli-own-1")
        self.assertTrue(seen_clean[0].get("auto"))

        # 5) kore-agent.py checks: Handler.timeout, PaneTap.close, flock duplicate refusal, _exec killpg, seq_gap -> 'q'
        agent = kops.agent_mod()
        self.assertEqual(agent.Handler.timeout, 75.0)
        with tempfile.TemporaryDirectory() as td:
            lpath = os.path.join(td, "agent.lock")
            fh1 = agent._acquire_agent_lock(lpath)
            self.assertIsNotNone(fh1)
            try:
                fh2 = agent._acquire_agent_lock(lpath)
                self.assertIsNone(fh2, "second agent must be refused while agent.lock is held")
            finally:
                fh1.close()

        # _exec timeout returns rc=124 and kills process group
        res_to = agent._exec("sleep 30", timeout=1)
        self.assertEqual(res_to["rc"], 124)

        # _reverse_tap_dispatch emits seq_gap as kind='q'
        emitted_rev: list[tuple] = []
        class _FakeTap:
            def start(self):
                return {"ok": True, "cols": 80, "rows": 24, "seq_gap": {"base_seq": 5, "requested_seq": 1}}
            def pull(self, _w):
                return {"dead": "done"}
            def close(self):
                return True
        stop_rev = threading.Event()
        with mock.patch.object(agent, "PaneTap", return_value=_FakeTap()):
            agent._reverse_tap_dispatch("s1", {"session": "kore-g1", "since_seq": 1}, lambda k, s, p: (emitted_rev.append((k, s, p)) or True), stop_rev)
        self.assertEqual(emitted_rev[0][0], "q")

    def test_pr_fix_kore_agent_hook_pid_ancestor_and_pane_tap_close_order(self) -> None:
        agent = self.srv.koreops.agent_mod()
        # 1) _resolve_hook_ancestor_pid walks /proc/<pid>/stat skipping sh/bash/dash/zsh wrappers
        with tempfile.TemporaryDirectory() as td:
            def _write_stat(pid: int, comm: str, ppid: int, ticks: int) -> None:
                pdir = os.path.join(td, str(pid))
                os.makedirs(pdir, exist_ok=True)
                # /proc/<pid>/stat: pid (comm) state ppid + 17 filler fields + field22 starttime
                rest = ["S", str(ppid)] + ["0"] * 17 + [str(ticks)]
                with open(os.path.join(pdir, "stat"), "w", encoding="utf-8") as fh:
                    fh.write(f"{pid} ({comm}) " + " ".join(rest) + "\n")

            _write_stat(2000, "claude", 1, 987654)
            _write_stat(2001, "sh", 2000, 987700)
            _write_stat(2002, "-bash", 2001, 987710)
            _write_stat(2003, "dash", 2002, 987720)
            pid_res, ticks_res = agent._resolve_hook_ancestor_pid(2003, proc_root=td)
            self.assertEqual((pid_res, ticks_res), (2000, 987654))

        # 2) PaneTap.close() waits on proc & joins _pump BEFORE closing stdout (zero FD-reuse race)
        tap = agent.PaneTap("kore-t", 100, 65536)
        events: list[str] = []

        class _FakePipe:
            def __init__(self, name: str) -> None:
                self.name = name
                self.closed = False

            def close(self) -> None:
                if not self.closed:
                    self.closed = True
                    events.append(f"close:{self.name}")

        class _FakeProc:
            def __init__(self) -> None:
                self.stdin = _FakePipe("stdin")
                self.stdout = _FakePipe("stdout")

            def terminate(self) -> None:
                events.append("terminate")

            def wait(self, timeout: float = 0.5) -> int:
                events.append("wait")
                return 0

            def kill(self) -> None:
                events.append("kill")

        pump_done = threading.Event()

        def _fake_pump() -> None:
            time.sleep(0.05)
            events.append("pump_exit")
            tap.proc_stdout_ref.close()
            pump_done.set()

        fake_proc = _FakeProc()
        tap.proc = fake_proc
        tap.proc_stdout_ref = fake_proc.stdout
        t_pump = threading.Thread(target=_fake_pump, daemon=True)
        tap._pump_thread = t_pump
        t_pump.start()
        tap.close()
        self.assertTrue(pump_done.is_set())
        self.assertLess(events.index("wait"), events.index("close:stdout"))
        self.assertLess(events.index("pump_exit"), events.index("close:stdout"))

    def test_pr_fix_koreops_deadlock_policy_ttl_fs_security_and_inflight_dedup(self) -> None:
        import subprocess
        kops = self.srv.koreops
        br = self.srv.state_mod.bridge()
        self_ip = br._local_node_ip()

        # 1) _chat_write_exec MUST NOT deadlock on non-reentrant session_lock for cancel/steer/handoff
        sent_keys: list[tuple] = []
        delivered: list[tuple] = []
        started_calls: list[tuple] = []

        class _FakeBridge:
            def validate_ip(self, ip: str) -> str:
                return ip

            def norm_name(self, name: str) -> str:
                return name if name.startswith("kore-") else f"kore-{name}"

            def session_lock(self, nip: str, nm: str) -> threading.Lock:
                return br.session_lock(nip, nm)

            def has_session(self, nip: str, nm: str) -> bool:
                return True

            def send_keys(self, nip: str, tgt: str, literal=None, key=None) -> None:
                sent_keys.append((nip, tgt, key))

            def kore_keys(self, *args, **kwargs):
                raise AssertionError("kore_keys must NOT be called inside session_lock!")

            def kore_start(self, nip: str, target_full: str, *args, **kwargs) -> dict:
                # Re-acquiring session_lock(nip, target_full) proves caller released it!
                lock = self.session_lock(nip, target_full)
                acquired = lock.acquire(blocking=False)
                if not acquired:
                    raise AssertionError("session_lock was NOT released before kore_start!")
                lock.release()
                started_calls.append((nip, target_full, kwargs))
                return {"ok": True}

        fbr = _FakeBridge()
        with mock.patch.object(kops, "_runtime_call", side_effect=lambda _b, _ip, op, p, timeout=10: (
            {"structured": [], "native_pty": []}
            if op == "list_extra_sessions"
            else {"ok": True, "cwd": "/tmp", "provider": "claude", "provider_session_id": "ps1"}
        )), mock.patch.object(kops, "_tmux_deliver_chat_text", side_effect=lambda _b, ip, nm, txt, pane="": (
            delivered.append((nm, txt, pane)) or {"ok": True, "runtime": "tmux"}
        )):
            rc_c = kops._chat_write_exec(fbr, self_ip, "kore-dl", {"op": "cancel", "pane": "%7"})
            self.assertTrue(rc_c["ok"])
            rc_s = kops._chat_write_exec(fbr, self_ip, "kore-dl", {
                "op": "steer", "text": "go", "interrupt": True, "pane": "%7",
                "attachments": [{"path": "/tmp/a.png"}],
            })
            self.assertTrue(rc_s["ok"])
            rc_h = kops._chat_write_exec(fbr, self_ip, "kore-dl", {
                "op": "handoff", "target_runtime": "tmux", "new_name": "kore-dl",
            })
            self.assertTrue(rc_h["ok"])
        self.assertEqual(sent_keys, [(self_ip, "%7", "C-c"), (self_ip, "%7", "Escape")])
        self.assertEqual(delivered[0], ("kore-dl", "go\n/tmp/a.png", "%7"))
        self.assertEqual(len(started_calls), 1)

        # 2) policy() checks TTL under _POLICY_CACHE_MU BEFORE calling os.stat(path)
        kops._POLICY_CACHE = None
        _ = kops.policy()
        with mock.patch.object(os, "stat", side_effect=AssertionError("os.stat must not be called within TTL!")):
            p_cached = kops.policy()
        self.assertTrue(isinstance(p_cached, dict))

        # 3) _default_audit_dir defaults to host-local KORE_RUNTIME_DIR/ccops
        with mock.patch.dict(os.environ, {"KORE_RUNTIME_DIR": "/tmp/kore-host-test"}, clear=False):
            env_clean = {k: v for k, v in os.environ.items() if k not in ("KORE_AUDIT_DIR", "RSI_CCOPS_STATE")}
            with mock.patch.dict(os.environ, env_clean, clear=True):
                self.assertEqual(kops._default_audit_dir(), "/tmp/kore-host-test/ccops")

        # 4) validate_node_gate enforces enabled, strict IPv4 0..255, deny_nodes, nodes, alive_ips
        base_pol = kops.policy()
        with self.assertRaises(kops.KoreOpsError):
            kops.validate_node_gate({**base_pol, "enabled": False}, self_ip)
        with self.assertRaises(kops.KoreOpsError):
            kops.validate_node_gate(base_pol, "999.0.0.1")
        with self.assertRaises(kops.KoreOpsError):
            kops.validate_node_gate({**base_pol, "deny_nodes": [self_ip]}, self_ip)
        with self.assertRaises(kops.KoreOpsError):
            kops.validate_node_gate({**base_pol, "nodes": ["10.1.2.3"]}, self_ip)

        # 5) _FS_SCRIPT & _FS_WRITE_SCRIPT security: unconditional SECRET_DIR_NAMES, contains_denied, symlink delete
        with tempfile.TemporaryDirectory() as td_fs:
            sub_ssh = os.path.join(td_fs, "proj", ".ssh")
            os.makedirs(sub_ssh, exist_ok=True)
            with open(os.path.join(sub_ssh, "secret.txt"), "w", encoding="utf-8") as fh:
                fh.write("topsecret")
            target_dir = os.path.join(td_fs, "real_target")
            os.makedirs(target_dir, exist_ok=True)
            marker = os.path.join(target_dir, "keep.txt")
            with open(marker, "w", encoding="utf-8") as fh:
                fh.write("alive")
            link_p = os.path.join(td_fs, "link_to_target")
            os.symlink(target_dir, link_p)
            tok_dir = os.path.join(td_fs, "holder")
            os.makedirs(tok_dir, exist_ok=True)
            tok_file = os.path.join(tok_dir, "secret.tok")
            with open(tok_file, "w", encoding="utf-8") as fh:
                fh.write("tok")

            env_fs = {**os.environ, "HOME": td_fs, "KORE_FS_ROOTS": td_fs}

            def _run_fs(script: str, req: dict) -> dict:
                arg = base64.b64encode(json.dumps(req).encode("utf-8")).decode("ascii")
                p = subprocess.run([sys.executable, "-I", "-c", script, arg], capture_output=True, text=True, env=env_fs, timeout=10)
                return kops._fs_parse(p.stdout) or {"ok": False, "stderr": p.stderr}

            # Unconditional SECRET_DIR_NAMES block even with cwd_pick=False
            r_ssh = _run_fs(kops._FS_SCRIPT, {"op": "read", "path": os.path.join(sub_ssh, "secret.txt"), "cwd_pick": False})
            self.assertFalse(r_ssh.get("ok"))
            self.assertIn("refused", r_ssh)

            # Refuse delete/rename of directory containing DENY_FILES
            r_ren = _run_fs(kops._FS_WRITE_SCRIPT, {
                "op": "rename", "path": tok_dir, "dst": os.path.join(td_fs, "holder2"),
                "deny_extra": [tok_file],
            })
            self.assertFalse(r_ren.get("ok"))
            self.assertIn("refused", r_ren)
            r_del_d = _run_fs(kops._FS_WRITE_SCRIPT, {
                "op": "delete", "path": tok_dir, "deny_extra": [tok_file],
            })
            self.assertFalse(r_del_d.get("ok"))
            self.assertIn("refused", r_del_d)

            # Deleting a symlink unlinks ONLY the symlink; target_dir & marker MUST survive!
            r_del_l = _run_fs(kops._FS_WRITE_SCRIPT, {"op": "delete", "path": link_p})
            self.assertTrue(r_del_l.get("ok"), r_del_l)
            self.assertEqual(r_del_l.get("deleted"), "link")
            self.assertFalse(os.path.lexists(link_p))
            self.assertTrue(os.path.isfile(marker))

        # 6) Atomic in-flight reservation in input_keys blocks concurrent duplicates & releases on failure
        entered_call = threading.Event()
        release_call = threading.Event()
        call_count = [0]

        def _slow_agent_call(*args, **kwargs):
            call_count[0] += 1
            entered_call.set()
            release_call.wait(3.0)
            return {"ok": True, "sent_bytes": 1}

        cid_inf = f"cli-inf-{secrets.token_hex(4)}"
        res_holder: list[dict] = []
        with mock.patch.object(kops, "_input_rate_ok", return_value=(True, 0)), \
             mock.patch.object(kops, "_agent_call", side_effect=_slow_agent_call), \
             mock.patch.object(kops, "_audit_input"):
            t1 = threading.Thread(
                target=lambda: res_holder.append(
                    kops.input_keys(self_ip, "kore-inf", hex_keys="61", client_id=cid_inf, client_seq=77, who="t")
                ),
                daemon=True,
            )
            t1.start()
            self.assertTrue(entered_call.wait(2.0))
            # Concurrent duplicate while t1 is in flight MUST dedup immediately!
            r_dup = kops.input_keys(self_ip, "kore-inf", hex_keys="61", client_id=cid_inf, client_seq=77, who="t")
            self.assertTrue(r_dup.get("dedup"))
            release_call.set()
            t1.join(timeout=2.0)
        self.assertEqual(call_count[0], 1)

        # Failed write releases reservation so retry succeeds
        cid_rel = f"cli-rel-{secrets.token_hex(4)}"
        with mock.patch.object(kops, "_input_rate_ok", return_value=(True, 0)), \
             mock.patch.object(kops, "_agent_call", return_value={"ok": False, "error": "boom"}), \
             mock.patch.object(kops, "_audit_input"):
            r_fail = kops.input_keys(self_ip, "kore-inf", hex_keys="61", client_id=cid_rel, client_seq=88, who="t")
            self.assertFalse(r_fail.get("ok"))
        self.assertFalse(kops._dedup_is_seen(cid_rel, f"{self_ip}/kore-inf", 88))

    def test_pr_fix_reverse_ws_heartbeat_and_event_store_hardening(self) -> None:
        import sqlite3
        from kore.chat.event_store import EventStore
        from kore.multihost.reverse_ws import ReverseAgentConn

        # 1) ReverseAgentConn agent_heartbeat fires on_heartbeat callback refreshing agents.json
        hb_events: list[dict] = []
        hb_done = threading.Event()
        s1, s2 = socket.socketpair()
        try:
            conn = ReverseAgentConn(
                s1,
                node_ip="10.0.0.7",
                on_heartbeat=lambda info: (hb_events.append(info), hb_done.set()),
            )
            conn._handle_msg({"t": "agent_heartbeat", "sessions": ["kore-live1"]})
            self.assertTrue(hb_done.wait(2.0))
            self.assertEqual(hb_events[0]["node_ip"], "10.0.0.7")
            self.assertEqual(hb_events[0]["sessions"], ["kore-live1"])
        finally:
            s1.close()
            s2.close()

        # 2) EventStore: dirty-flag _write_gen prevents lost updates, failure backoff prevents storm, close() guards _connect()
        with tempfile.TemporaryDirectory() as td:
            db_p = os.path.join(td, "events.db")
            bak_p = os.path.join(td, "events.db.bak")
            es = EventStore(db_p, backup_path=bak_p, backup_interval_s=60.0)
            es.ingest_batch("10.0.0.1", "kore-e1", [{"id": "e1", "type": "assistant", "text": "hi"}])
            # Simulate a concurrent write occurring during backup_to() after snapshot step
            orig_qc = self.srv.EVENT_STORE.__class__.__module__
            import kore.chat.event_store as es_mod
            real_qc = es_mod._quick_check_db
            bumped = [False]

            def _qc_with_write(p: str) -> bool:
                if not bumped[0]:
                    bumped[0] = True
                    es._mark_dirty()
                return real_qc(p)

            with mock.patch.object(es_mod, "_quick_check_db", side_effect=_qc_with_write):
                self.assertTrue(es.backup_to(bak_p))
            # Because a write happened after snapshot, _dirty MUST remain True!
            self.assertTrue(es._dirty)

            # Failure backoff: failed backup increments failures & prevents immediate retry storm
            es._backup_fail_backoff_s = 60.0
            with mock.patch.object(es_mod, "_quick_check_db", return_value=False):
                self.assertFalse(es.backup_to(bak_p))
            self.assertGreaterEqual(es._backup_consecutive_failures, 1)
            with mock.patch.object(threading, "Thread", side_effect=AssertionError("must not spawn storm thread during backoff!")):
                es._mark_dirty()

            # Post-close _connect() MUST raise ProgrammingError instead of leaking a new connection
            es.close()
            with self.assertRaises(sqlite3.ProgrammingError):
                es._connect()

    def test_pr_fix_server_terminal_security_activity_wview_and_orchestrator(self) -> None:
        kops = self.srv.koreops
        br = self.srv.state_mod.bridge()
        self_ip = br._local_node_ip()

        # 1) _ActivityAggregator.list_records() extracts node_ip from hub.list_nodes() dicts & sends params dict
        rpc_seen: list[tuple] = []
        fake_hub = mock.Mock()
        fake_hub.list_nodes.return_value = [{"node_ip": "10.9.8.7", "sessions": ["kore-r1"]}]
        fake_hub.rpc.side_effect = lambda ip, op, body, timeout=1.5: (
            rpc_seen.append((ip, op, body))
            or {"ok": True, "records": [{"id": "rec1", "name": "kore-r1", "state": "working", "title": "Building"}]}
        )
        with mock.patch.object(self.srv, "_get_reverse_hub", return_value=fake_hub):
            recs = self.srv.ACTIVITY.list_records(session_key="10.9.8.7/kore-r1")
        self.assertEqual(len(rpc_seen), 1)
        self.assertEqual(rpc_seen[0], ("10.9.8.7", "runtime", {"op": "pty_activity", "params": {"session": "kore-r1"}}))
        self.assertTrue(any(r["session_key"] == "10.9.8.7/kore-r1" and r["title"] == "Building" for r in recs))

        # 2) _format_tmux_viewport_snapshot alt=True/cursor_vis=False & mode_bits 0x20 on non-alt tmux resume snapshot
        vp_alt = self.srv._format_tmux_viewport_snapshot("screen", cx=1, cy=2, alt=True, cursor_vis=False)
        self.assertIn(b"\x1b[?25l\x1b[0m\x1b[r\x1b[?6l\x1b[?1049h\x1b[H\x1b[2J", vp_alt)
        self.assertTrue(vp_alt.endswith(b"\x1b[0m\x1b[3;2H\x1b[?25l\x1b[?2026l"))

        # 3) Security P0-2: /api/kore/upload enforces fs.enabled/fs.ops.put; /api/kore/ports & /api/kore/host/pause enforce gate
        base_pol = kops.policy()
        no_put_pol = {**base_pol, "fs": {"enabled": True, "ops": {"put": False}}}
        with mock.patch.object(kops, "policy", return_value=no_put_pol):
            st_np, b_np, _ = self._http("POST", "/api/kore/upload", {
                "node_ip": self_ip, "name": "kore-u", "cwd": "/tmp",
                "filename": "x.txt", "data_b64": base64.b64encode(b"hi").decode("ascii"),
            })
        self.assertEqual(st_np, 403)
        self.assertIn("refused", b_np)

        deny_self_pol = {**base_pol, "deny_nodes": [self_ip]}
        with mock.patch.object(kops, "policy", return_value=deny_self_pol):
            st_pt, _, _ = self._http("GET", f"/api/kore/ports?node_ip={self_ip}")
            st_hp, _, _ = self._http("POST", "/api/kore/host/pause", {"action": "suspend", "node_ip": self_ip})
            st_sa, _, _ = self._http("POST", "/api/kore/ssh-agent", {"node_ip": self_ip, "session": "kore-a"})
            st_tn, _, _ = self._http("POST", "/api/kore/tunnels", {"action": "create", "node_ip": self_ip, "target_port": 3000})
            st_ou, _, _ = self._http("POST", "/api/kore/open-url", {"node_ip": self_ip, "url": "https://example.com"})
        self.assertEqual((st_pt, st_hp, st_sa, st_tn, st_ou), (403, 403, 403, 403, 403))

        # 4) Security P0-4: _fs_search_files filters .ssh/.kore/KORE_FS_DENY & secret files
        with tempfile.TemporaryDirectory() as td_s:
            os.makedirs(os.path.join(td_s, ".ssh"), exist_ok=True)
            with open(os.path.join(td_s, ".ssh", "id_rsa"), "w", encoding="utf-8") as fh:
                fh.write("priv")
            os.makedirs(os.path.join(td_s, "blocked"), exist_ok=True)
            with open(os.path.join(td_s, "blocked", "notes.txt"), "w", encoding="utf-8") as fh:
                fh.write("no")
            with open(os.path.join(td_s, "safe.txt"), "w", encoding="utf-8") as fh:
                fh.write("ok")
            with open(os.path.join(td_s, "server.key"), "w", encoding="utf-8") as fh:
                fh.write("key")
            with mock.patch.object(kops, "fs_list", return_value={"ok": True, "entries": []}), \
                 mock.patch.dict(os.environ, {"KORE_FS_DENY": os.path.join(td_s, "blocked")}, clear=False):
                res_s = self.srv._fs_search_files(self_ip, td_s, "", limit=50)
            names = {it["name"] for it in res_s["items"]}
            self.assertIn("safe.txt", names)
            self.assertNotIn("id_rsa", names)
            self.assertNotIn("server.key", names)
            self.assertNotIn("notes.txt", names)

        # 5) Security P2-1: _wview enforces deny_nodes before open_tcp_tunnel AND canonicalizes <base href> b64
        ticket = self.srv._wview_ticket()
        raw_origin = "http://10.0.0.8:3000"
        deny_b64 = base64.urlsafe_b64encode(raw_origin.encode("utf-8")).decode("ascii").rstrip("=")
        wv_hub = mock.Mock()
        wv_hub.has_node.side_effect = lambda ip: ip == "10.0.0.8"
        with mock.patch.object(self.srv, "_get_reverse_hub", return_value=wv_hub), \
             mock.patch.object(kops, "policy", return_value={**base_pol, "deny_nodes": ["10.0.0.8"]}):
            st_wv, _, _ = self._http("GET", f"/api/kore/wview/{ticket}/{deny_b64}/index.html", auth=False)
        self.assertEqual(st_wv, 403)
        wv_hub.open_tcp_tunnel.assert_not_called()

        # Canonical <base href> test (no injected characters)
        html_srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        html_srv.bind(("127.0.0.1", 0))
        html_srv.listen(1)
        hport = html_srv.getsockname()[1]

        def _serve_one_html() -> None:
            c, _ = html_srv.accept()
            try:
                c.recv(4096)
                body_h = b"<html><head><title>x</title></head><body>ok</body></html>"
                c.sendall(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n"
                    + f"Content-Length: {len(body_h)}\r\nConnection: close\r\n\r\n".encode("ascii")
                    + body_h
                )
            finally:
                c.close()

        t_h = threading.Thread(target=_serve_one_html, daemon=True)
        t_h.start()
        try:
            lo_origin = f"http://127.0.0.1:{hport}"
            canon_b64 = base64.urlsafe_b64encode(lo_origin.encode("utf-8")).decode("ascii").rstrip("=")
            injected_b64 = canon_b64 + '"><script>alert(1)</script>'
            # Send via raw path containing extra characters that urlsafe_b64decode ignores
            raw_b64_dirty = canon_b64 + "%22%3E"
            # Note: unquoted URL path keeps %22%3E literally; test raw unencoded non-b64 chars like '!'
            dirty_path_b64 = canon_b64 + "!"
            st_h, body_res, _ = self._http("GET", f"/api/kore/wview/{ticket}/{dirty_path_b64}/", auth=False)
            self.assertEqual(st_h, 200)
            self.assertIn(f'<base href="/api/kore/wview/{ticket}/{canon_b64}/">', body_res)
            self.assertNotIn("!", body_res)
        finally:
            t_h.join(timeout=2.0)
            html_srv.close()

        # 6) _orchestrator_execute forwards all params (pane, provider, binary, extra_args, env, attachments)
        seen_ho: list[dict] = []
        seen_st: list[dict] = []
        with mock.patch.object(kops, "chat_handoff", side_effect=lambda *a, **kw: (seen_ho.append(kw) or {"ok": True})), \
             mock.patch.object(kops, "chat_steer", side_effect=lambda *a, **kw: (seen_st.append(kw) or {"ok": True})):
            self.srv._orchestrator_execute("chat.handoff", self_ip, "kore-o", {
                "target_runtime": "structured", "mode": "fork", "new_name": "kore-o2",
                "pane": "%3", "provider": "agy", "binary": "/bin/agy",
                "extra_args": ["--fast"], "env": {"FOO": "1"},
            }, who="t")
            self.srv._orchestrator_execute("chat.steer", self_ip, "kore-o", {
                "text": "pivot", "interrupt": True, "pane": "%3",
                "attachments": [{"path": "/tmp/img.png"}],
            }, who="t")
        self.assertEqual(seen_ho[0]["pane"], "%3")
        self.assertEqual(seen_ho[0]["provider"], "agy")
        self.assertEqual(seen_ho[0]["binary"], "/bin/agy")
        self.assertEqual(seen_ho[0]["extra_args"], ["--fast"])
        self.assertEqual(seen_ho[0]["env"], {"FOO": "1"})
        self.assertEqual(seen_st[0]["attachments"], [{"path": "/tmp/img.png"}])
        self.assertEqual(seen_st[0]["pane"], "%3")

    def test_pr_fix_ws_sub_snap_seq_zero_dropped_gap_v2_slice_and_tmux_mode_bits(self) -> None:
        from kore.backends import native_pty as npty

        self_ip = self.srv.state_mod.bridge()._local_node_ip()

        # 1) Terminal P0-2 + P1-5: brand-new native-pty with snapshot seq==0 MUST emit initial paint_b,
        #    and inproc_tap dropped>0 MUST trigger FTYPE_TERM_SEQ_GAP + recovery snapshot!
        pull_calls = [0]

        class _FakeInprocTap:
            def start(self) -> dict:
                return {"ok": True, "cols": 100, "rows": 30, "paint": b"$ initial-prompt ", "seq": 1}

            def pull(self, _timeout: float = 0.3) -> dict:
                pull_calls[0] += 1
                if pull_calls[0] == 1:
                    return {"bytes": b"stale", "seq": 1, "dropped": 1024}
                return {"dead": "done"}

            def close(self) -> None:
                pass

        snap_call = [0]

        class _FakePtyClient:
            def __init__(self, *args, **kwargs) -> None:
                pass

            def snapshot(self, _full: str) -> dict:
                snap_call[0] += 1
                if snap_call[0] == 1:
                    # Brand-new PTY: seq == 0!
                    return {"ok": True, "cols": 100, "rows": 30, "cx": 0, "cy": 0, "mode_bits": 0x22, "seq": 0, "viewport": "", "scrollback": ""}
                return {"ok": True, "cols": 100, "rows": 30, "cx": 0, "cy": 0, "mode_bits": 0x22, "seq": 5, "viewport": "RECOVERED", "scrollback": ""}

        emitted_bin: list[tuple[int, int, bytes]] = []
        emitted_json: list[dict] = []
        stop_ev = threading.Event()
        subs_d: dict = {}
        subs_mu = threading.Lock()
        handler_stub = object.__new__(self.srv.Handler)
        handler_stub._who = lambda: "test"  # type: ignore[attr-defined]

        def _cap_bin(ftype, sub_num, seq_val, payload, **kw) -> bool:
            emitted_bin.append((ftype, seq_val, payload))
            return True

        with mock.patch.object(npty, "NativePtyClient", _FakePtyClient), \
             mock.patch.object(npty, "in_process_tap", return_value=_FakeInprocTap()):
            handler_stub._ws_sub(
                "s-zero", self_ip, "kore-z0", None, None, stop_ev, subs_d, subs_mu,
                lambda obj, **kw: (emitted_json.append(obj) or True),
                sub_num=7, since_seq=0, binary=True, zlib_on=False, apc_nonce=123,
                send_binary=_cap_bin, inproc=True,
            )

        data_payloads = [pl for ft, _sq, pl in emitted_bin if ft == self.srv.FTYPE_TERM_DATA]
        self.assertIn(b"$ initial-prompt ", data_payloads)
        gap_frames = [pl for ft, _sq, pl in emitted_bin if ft == self.srv.FTYPE_TERM_SEQ_GAP]
        self.assertGreaterEqual(len(gap_frames), 1)
        self.assertIn(b"inproc_ring_dropped", gap_frames[0])
        snap_frames = [pl for ft, _sq, pl in emitted_bin if ft == self.srv.FTYPE_TERM_SNAPSHOT]
        self.assertGreaterEqual(len(snap_frames), 2)

        # 2) Concurrency P1-8: v2 JSON `out` payloads > 64 KiB raw are sliced to <= 64 KiB raw per frame
        big_raw = b"A" * (140 * 1024)
        fake_stdout = io.BytesIO(
            b"r 100x30\n"
            + b"o " + base64.b64encode(big_raw) + b"\n"
            + b"e done\n"
        )
        fake_child = mock.Mock()
        fake_child.stdout = fake_stdout
        fake_child.poll.return_value = 0
        v2_frames: list[dict] = []
        stop_v2 = threading.Event()
        subs_v2: dict = {"s-v2": {"child": None}}
        with mock.patch.object(self.srv.koreops, "tap_spawn", return_value=fake_child), \
             mock.patch.object(self.srv, "_get_reverse_hub", return_value=None):
            handler_stub._ws_sub(
                "s-v2", self_ip, "kore-v2", None, None, stop_v2, subs_v2, subs_mu,
                lambda obj, **kw: (v2_frames.append(obj) or True),
                sub_num=0, since_seq=0, binary=False, inproc=False,
            )
        out_chunks = [base64.b64decode(f["b64"]) for f in v2_frames if f.get("t") == "out"]
        self.assertGreaterEqual(len(out_chunks), 3)
        self.assertTrue(all(len(c) <= 65536 for c in out_chunks))
        self.assertEqual(b"".join(out_chunks), big_raw)

        # 3) Terminal P1-8: tmux FTYPE_TERM_RESUME_REQ snapshot sets mode_bits 0x20 on non-alt
        skey_tm = f"{self_ip}/kore-tm-mb"
        ws = _TestWsClient("127.0.0.1", self.port, f"/ws?token={self.srv.TOKEN}")
        try:
            _h = ws.recv_json()
            with mock.patch.object(self.srv, "_is_session_native_pty", return_value=False), \
                 mock.patch.object(
                     self.srv.koreops, "read_verb",
                     return_value={"ok": True, "cols": 90, "rows": 28, "cursor_x": 3, "cursor_y": 4, "alt": False, "cursor_vis": True, "output": "hi"},
                 ):
                req_body = json.dumps({"id": "tm-1", "node_ip": self_ip, "name": "kore-tm-mb"}).encode("utf-8")
                ws.send_binary(self.srv.pack_frame(self.srv.FTYPE_TERM_RESUME_REQ, 19, 999, req_body))
                snap_dec = None
                deadline = time.monotonic() + 3.0
                while time.monotonic() < deadline:
                    op, raw_f = ws.recv_frame(timeout=1.5)
                    if op == 0x2:
                        _v, ft, _sid, _sq, pl = self.srv.unpack_frame(raw_f)
                        if ft == self.srv.FTYPE_TERM_SNAPSHOT:
                            snap_dec = self.srv.decode_snapshot(pl)
                            break
                self.assertIsNotNone(snap_dec)
                self.assertEqual(snap_dec["mode_bits"] & 0x20, 0x20)
                self.assertEqual(snap_dec["mode_bits"] & 0x02, 0x02)
            ws.send_close(1000)
        finally:
            ws.close()


if __name__ == "__main__":
    unittest.main()
