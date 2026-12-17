"""Comprehensive unit + live HTTP/WS tests for Phase 2 Multiplexer Control Plane.

Covers:
- Pure `layout_ops.py` split-tree operations (split, focus, zoom, move, swap, resize,
  balance, close_group, window.new|close|rename|move|focus)
- `ClientActionCoordinator` in `orchestration/broker.py`
- `kore_open.py` local file open, atomic pre-validation, and `KORE_BROWSER=off`
- All 9 new REST endpoints in `workbench/server.py`:
  1. GET  /api/kore/whoami
  2. POST /api/kore/resolve (including block:<hex> -> owning session & ambiguity)
  3. GET/POST/DELETE /api/kore/hosts (add/edit/remove/check/pause/resume + dedup)
  4. GET  /api/kore/clients (live + 60s-grace + ownership + advertised actions)
  5. GET  /api/kore/entities
  6. POST /api/kore/layout/op (+ live WS `layout_sync` broadcast)
  7. GET  /api/kore/actions
  8. POST /api/kore/client/perform (server action, block method, WS `client_action` round-trip)
  9. GET/POST /api/kore/fs/tar (round-trip & strict pre-extraction traversal/symlink/dev rejection)
- `help_schema.py` & `scripts/gen_contracts.py --check`
"""
from __future__ import annotations

import base64
import copy
import http.client
import io
import json
import os
import secrets
import socket
import struct
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import unittest
from unittest import mock

_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
_SRC = os.path.join(_ROOT, "src")
if _SRC not in sys.path:
    sys.path.insert(0, _SRC)

from kore.multihost import kore_open  # noqa: E402
from kore.orchestration.broker import ProjectionBroker  # noqa: E402
from kore.workbench import layout_ops  # noqa: E402


def _ws_mask_frame(opcode: int, payload: bytes, *, fin: bool = True) -> bytes:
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


class _WsClient:
    def __init__(self, host: str, port: int, path: str, *, timeout: float = 5.0) -> None:
        self.sock = socket.create_connection((host, port), timeout=timeout)
        self.sock.settimeout(timeout)
        key = base64.b64encode(secrets.token_bytes(16)).decode("ascii")
        req = (
            f"GET {path} HTTP/1.1\r\n"
            f"Host: {host}:{port}\r\n"
            f"Upgrade: websocket\r\n"
            f"Connection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\n"
            f"Sec-WebSocket-Version: 13\r\n\r\n"
        )
        self.sock.sendall(req.encode("ascii"))
        buf = bytearray()
        while b"\r\n\r\n" not in buf:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise ConnectionError("EOF during WS handshake")
            buf.extend(chunk)
        head, _, rem = bytes(buf).partition(b"\r\n\r\n")
        self.status_code = int(head.split(b"\r\n", 1)[0].decode("ascii").split(" ", 2)[1])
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

    def send_close(self, code: int = 1000) -> None:
        self.sock.sendall(_ws_mask_frame(0x8, struct.pack("!H", code)))

    def recv_json(self, timeout: float = 3.0) -> dict:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            self.sock.settimeout(max(0.05, deadline - time.monotonic()))
            h = self._read_exact(2)
            op = h[0] & 0x0F
            ln = h[1] & 0x7F
            if ln == 126:
                ln = int.from_bytes(self._read_exact(2), "big")
            elif ln == 127:
                ln = int.from_bytes(self._read_exact(8), "big")
            data = self._read_exact(ln) if ln else b""
            if op == 0x9:
                self.sock.sendall(_ws_mask_frame(0xA, data))
                continue
            if op == 0x1:
                return json.loads(data.decode("utf-8"))
            if op == 0x8:
                raise EOFError("WS close frame")
        raise TimeoutError("timed out waiting for JSON frame")

    def recv_until_type(self, frame_type: str, timeout: float = 3.0) -> dict:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            msg = self.recv_json(timeout=max(0.1, deadline - time.monotonic()))
            if msg.get("t") == frame_type:
                return msg
        raise TimeoutError(f"timed out waiting for frame {frame_type!r}")

    def close(self) -> None:
        try:
            self.sock.close()
        except OSError:
            pass


# ------------------------------------------------------------------ 1. Pure layout_ops tests


class TestLayoutOpsPure(unittest.TestCase):
    def _sample_sessions(self) -> list[dict]:
        return [
            {
                "node_ip": "10.0.0.1",
                "name": "kore-api",
                "label": "API",
                "provider": "claude",
                "runtime": "native-pty",
                "cwd": "/tmp/api",
                "block_id": "block:aaaa1111aaaa1111aaaa",
                "entity_id": "session:1111aaaa1111aaaa1111",
            },
            {
                "node_ip": "10.0.0.2",
                "name": "kore-web",
                "label": "Web",
                "provider": "codex",
                "runtime": "tmux",
                "cwd": "/tmp/web",
                "block_id": "block:bbbb2222bbbb2222bbbb",
                "entity_id": "session:2222bbbb2222bbbb2222",
            },
        ]

    def test_synthesize_default_layout_empty_and_populated(self) -> None:
        empty = layout_ops.synthesize_default_layout([])
        self.assertEqual(len(empty["workspaceOrder"]), 1)
        ws_id = empty["activeWorkspaceId"]
        ws = empty["workspaces"][ws_id]
        self.assertEqual(ws["layout"]["root"]["type"], "group")
        self.assertIsNone(ws["layout"]["zoomedGroupId"])

        pop = layout_ops.synthesize_default_layout(self._sample_sessions())
        self.assertEqual(len(pop["workspaceOrder"]), 2)
        ws1 = pop["workspaces"][pop["workspaceOrder"][0]]
        self.assertEqual(ws1["title"], "API")
        tab1 = next(iter(ws1["layout"]["tabs"].values()))
        self.assertEqual(tab1["name"], "kore-api")
        self.assertEqual(tab1["block_id"], "block:aaaa1111aaaa1111aaaa")

    def test_split_all_directions_and_purity(self) -> None:
        base = layout_ops.synthesize_default_layout(self._sample_sessions()[:1])
        snapshot = copy.deepcopy(base)
        ws_id = base["activeWorkspaceId"]
        g1 = base["workspaces"][ws_id]["layout"]["focusedGroupId"]

        lay, meta = layout_ops.apply_layout_op(
            base,
            "split",
            {
                "direction": "right",
                "ratio": 60,
                "anchor_group_id": g1,
                "tab": {
                    "kind": "terminal",
                    "node_ip": "10.0.0.1",
                    "name": "kore-right",
                    "block_id": "block:cccc3333cccc3333cccc",
                },
            },
        )
        # Input must remain untouched
        self.assertEqual(base, snapshot)
        self.assertTrue(meta["changed"])
        g2 = meta["group_id"]
        self.assertNotEqual(g2, g1)
        self.assertEqual(meta["focused_group_id"], g2)
        root = lay["workspaces"][ws_id]["layout"]["root"]
        self.assertEqual(root["type"], "split")
        self.assertEqual(root["dir"], "row")
        self.assertAlmostEqual(root["ratio"], 0.6, places=2)
        self.assertEqual(root["a"]["groupId"], g1)
        self.assertEqual(root["b"]["groupId"], g2)

        # Split below g2 and left of g1 and above g1
        lay, m_below = layout_ops.apply_layout_op(lay, "split", {"direction": "below", "anchor_group_id": g2})
        lay, m_left = layout_ops.apply_layout_op(lay, "split", {"direction": "left", "anchor_group_id": g1})
        lay, m_above = layout_ops.apply_layout_op(lay, "split", {"direction": "above", "anchor_group_id": g1})
        gids = layout_ops.list_group_ids(lay["workspaces"][ws_id]["layout"]["root"])
        self.assertEqual(len(gids), 5)
        self.assertIn(m_below["group_id"], gids)
        self.assertIn(m_left["group_id"], gids)
        self.assertIn(m_above["group_id"], gids)

    def test_focus_directions_wrap_index_block_and_session(self) -> None:
        lay = layout_ops.synthesize_default_layout(self._sample_sessions())
        ws1 = lay["workspaceOrder"][0]
        g1 = lay["workspaces"][ws1]["layout"]["focusedGroupId"]
        lay, m2 = layout_ops.apply_layout_op(
            lay,
            "split",
            {
                "direction": "right",
                "anchor_group_id": g1,
                "tab": {"kind": "terminal", "node_ip": "10.0.0.1", "name": "kore-side", "block_id": "block:dddd4444dddd4444dddd"},
            },
        )
        g2 = m2["group_id"]
        lay, m3 = layout_ops.apply_layout_op(lay, "split", {"direction": "below", "anchor_group_id": g2})
        g3 = m3["group_id"]

        # Currently focused g3 (bottom-right). Focus up -> g2, focus left -> g1
        lay, mf_up = layout_ops.apply_layout_op(lay, "focus", {"direction": "up"})
        self.assertEqual(mf_up["focused_group_id"], g2)
        lay, mf_left = layout_ops.apply_layout_op(lay, "focus", {"direction": "left"})
        self.assertEqual(mf_left["focused_group_id"], g1)

        # Wrap=False going left from g1 -> unchanged
        lay, mf_nowrap = layout_ops.apply_layout_op(lay, "focus", {"direction": "left", "wrap": False})
        self.assertFalse(mf_nowrap["changed"])
        self.assertEqual(mf_nowrap["focused_group_id"], g1)

        # next/prev cycle
        lay, mf_next = layout_ops.apply_layout_op(lay, "focus", {"direction": "next"})
        self.assertEqual(mf_next["focused_group_id"], g2)
        lay, mf_prev = layout_ops.apply_layout_op(lay, "focus", {"direction": "prev"})
        self.assertEqual(mf_prev["focused_group_id"], g1)

        # 1-based index
        lay, mf_idx = layout_ops.apply_layout_op(lay, "focus", {"index": 3})
        self.assertEqual(mf_idx["focused_group_id"], g3)

        # Cross-workspace focus by block_id and session_key
        lay, mf_blk = layout_ops.apply_layout_op(lay, "focus", {"block_id": "block:bbbb2222bbbb2222bbbb"})
        self.assertEqual(mf_blk["active_workspace_id"], lay["workspaceOrder"][1])
        lay, mf_skey = layout_ops.apply_layout_op(lay, "focus", {"session_key": "10.0.0.1/kore-side"})
        self.assertEqual(mf_skey["active_workspace_id"], ws1)
        self.assertEqual(mf_skey["focused_group_id"], g2)

    def test_zoom_move_swap_resize_balance_close_group(self) -> None:
        lay = layout_ops.synthesize_default_layout(self._sample_sessions())
        ws1, ws2 = lay["workspaceOrder"]
        g1 = lay["workspaces"][ws1]["layout"]["focusedGroupId"]
        lay, m2 = layout_ops.apply_layout_op(
            lay,
            "split",
            {"direction": "right", "anchor_group_id": g1, "tab": {"kind": "terminal", "node_ip": "10.0.0.1", "name": "kore-b"}},
        )
        g2 = m2["group_id"]
        lay, m3 = layout_ops.apply_layout_op(
            lay,
            "split",
            {"direction": "right", "anchor_group_id": g2, "tab": {"kind": "terminal", "node_ip": "10.0.0.1", "name": "kore-c"}},
        )
        g3 = m3["group_id"]

        # Zoom on/off/toggle
        lay, mz1 = layout_ops.apply_layout_op(lay, "zoom", {"group_id": g2, "mode": "on"})
        self.assertEqual(mz1["zoomed_group_id"], g2)
        lay, mz2 = layout_ops.apply_layout_op(lay, "zoom", {"group_id": g2, "mode": "toggle"})
        self.assertIsNone(mz2["zoomed_group_id"])
        lay, mz3 = layout_ops.apply_layout_op(lay, "zoom", {"group_id": g1, "mode": "toggle"})
        self.assertEqual(mz3["zoomed_group_id"], g1)
        lay, mz4 = layout_ops.apply_layout_op(lay, "zoom", {"mode": "off"})
        self.assertIsNone(mz4["zoomed_group_id"])

        # Balance 3 horizontal panes -> root ratio should be 1/3 (~0.3333)
        lay, mb = layout_ops.apply_layout_op(lay, "balance", {"force": True})
        self.assertTrue(mb["changed"])
        self.assertAlmostEqual(lay["workspaces"][ws1]["layout"]["root"]["ratio"], 1.0 / 3.0, places=2)

        # Resize by explicit ratio, delta, and direction+step
        lay, mr1 = layout_ops.apply_layout_op(lay, "resize", {"group_id": g1, "ratio": 70})
        self.assertTrue(mr1["changed"])
        self.assertAlmostEqual(lay["workspaces"][ws1]["layout"]["root"]["ratio"], 0.70, places=2)
        lay, mr2 = layout_ops.apply_layout_op(lay, "resize", {"group_id": g1, "delta": -10})
        self.assertAlmostEqual(lay["workspaces"][ws1]["layout"]["root"]["ratio"], 0.60, places=2)
        lay, mr3 = layout_ops.apply_layout_op(lay, "resize", {"group_id": g1, "direction": "right", "step": 5})
        self.assertAlmostEqual(lay["workspaces"][ws1]["layout"]["root"]["ratio"], 0.65, places=2)

        # Swap g1 <-> g3 within ws1
        before_order = layout_ops.list_group_ids(lay["workspaces"][ws1]["layout"]["root"])
        lay, msw = layout_ops.apply_layout_op(lay, "swap", {"a_group_id": g1, "b_group_id": g3})
        self.assertTrue(msw["changed"])
        after_order = layout_ops.list_group_ids(lay["workspaces"][ws1]["layout"]["root"])
        self.assertEqual(after_order[0], before_order[-1])
        self.assertEqual(after_order[-1], before_order[0])

        # Move g2 below g1 (same workspace)
        lay, mmv = layout_ops.apply_layout_op(lay, "move", {"source_group_id": g2, "direction": "below", "anchor_group_id": g1})
        self.assertTrue(mmv["changed"])
        self.assertEqual(len(layout_ops.list_group_ids(lay["workspaces"][ws1]["layout"]["root"])), 3)

        # Move g2 cross-workspace into ws2
        g_ws2 = lay["workspaces"][ws2]["layout"]["focusedGroupId"]
        lay, mmv2 = layout_ops.apply_layout_op(lay, "move", {"source_group_id": g2, "direction": "right", "anchor_group_id": g_ws2})
        self.assertEqual(mmv2["active_workspace_id"], ws2)
        self.assertEqual(len(layout_ops.list_group_ids(lay["workspaces"][ws1]["layout"]["root"])), 2)
        self.assertEqual(len(layout_ops.list_group_ids(lay["workspaces"][ws2]["layout"]["root"])), 2)

        # Close group in ws2
        lay, mc = layout_ops.apply_layout_op(lay, "close_group", {"group_id": mmv2["group_id"]})
        self.assertTrue(mc["changed"])
        self.assertEqual(len(layout_ops.list_group_ids(lay["workspaces"][ws2]["layout"]["root"])), 1)

    def test_bug6_enriched_target_resolution_all_ops(self) -> None:
        """BUG-6: split/swap/move/focus/zoom/resize match groupId, tab.id, block_id, session_id, ip/name, name."""
        # Tab t-1 intentionally has ONLY (node_ip, name) — NO block_id or session_id!
        # Tab t-2 has block_id and session_id.
        lay = {
            "workspaces": {
                "ws-1": {
                    "id": "ws-1",
                    "title": "Main",
                    "node_ip": "10.0.0.1",
                    "cwd": "~",
                    "layout": {
                        "root": {
                            "type": "split",
                            "id": "s-1",
                            "dir": "row",
                            "ratio": 0.5,
                            "a": {"type": "group", "groupId": "g-1"},
                            "b": {"type": "group", "groupId": "g-2"},
                        },
                        "groups": {
                            "g-1": {"id": "g-1", "tabIds": ["t-1"], "activeTabId": "t-1"},
                            "g-2": {"id": "g-2", "tabIds": ["t-2"], "activeTabId": "t-2"},
                        },
                        "tabs": {
                            "t-1": {"id": "t-1", "kind": "terminal", "node_ip": "10.0.0.1", "name": "kore-alpha", "writable": True},
                            "t-2": {
                                "id": "t-2",
                                "kind": "terminal",
                                "node_ip": "10.0.0.1",
                                "name": "kore-beta",
                                "block_id": "block:bbbb1111bbbb2222bbbb",
                                "session_id": "session:2222bbbb11112222bbbb",
                                "writable": True,
                            },
                        },
                        "focusedGroupId": "g-1",
                        "zoomedGroupId": None,
                    },
                    "createdAt": 1,
                    "updatedAt": 1,
                }
            },
            "workspaceOrder": ["ws-1"],
            "activeWorkspaceId": "ws-1",
        }

        # 1. Split using ip/name anchor on tab without block_id/session_id, stamping new block_id & session_id
        lay, ms = layout_ops.apply_layout_op(
            lay,
            "split",
            {
                "direction": "below",
                "anchor_block_id": "10.0.0.1/kore-alpha",
                "tab": {
                    "kind": "terminal",
                    "node_ip": "10.0.0.1",
                    "name": "kore-gamma",
                    "block_id": "block:cccc1111cccc2222cccc",
                    "session_id": "session:3333cccc11113333cccc",
                },
            },
        )
        self.assertTrue(ms["changed"])
        g3 = ms["group_id"]
        t3 = lay["workspaces"]["ws-1"]["layout"]["tabs"][ms["tab_id"]]
        self.assertEqual(t3["block_id"], "block:cccc1111cccc2222cccc")
        self.assertEqual(t3["session_id"], "session:3333cccc11113333cccc")

        # 2. Split with NO anchor defaults to active workspace's focusedGroupId
        lay, ms2 = layout_ops.apply_layout_op(lay, "split", {"direction": "right"})
        self.assertTrue(ms2["changed"])
        self.assertEqual(len(layout_ops.list_group_ids(lay["workspaces"]["ws-1"]["layout"]["root"])), 4)

        # 3. Focus by session_id, tab.id, short name (`alpha`), and block_id
        lay, mf1 = layout_ops.apply_layout_op(lay, "focus", {"block_id": "session:2222bbbb11112222bbbb"})
        self.assertEqual(mf1["focused_group_id"], "g-2")
        lay, mf2 = layout_ops.apply_layout_op(lay, "focus", {"block_id": "t-1"})
        self.assertEqual(mf2["focused_group_id"], "g-1")
        lay, mf3 = layout_ops.apply_layout_op(lay, "focus", {"session_key": "alpha"})
        self.assertEqual(mf3["focused_group_id"], "g-1")

        # 4. Swap by (tab.name, session_id)
        lay, msw = layout_ops.apply_layout_op(
            lay,
            "swap",
            {"a_block_id": "kore-alpha", "b_block_id": "session:2222bbbb11112222bbbb"},
        )
        self.assertTrue(msw["changed"])

        # 5. Zoom by session_id and resize by block_id
        lay, mz = layout_ops.apply_layout_op(lay, "zoom", {"block_id": "session:3333cccc11113333cccc", "mode": "on"})
        self.assertEqual(mz["zoomed_group_id"], g3)
        lay, mrs = layout_ops.apply_layout_op(lay, "resize", {"block_id": "block:cccc1111cccc2222cccc", "ratio": 70})
        self.assertTrue(mrs["changed"])

        # 6. Move by (session_id -> tab.name)
        lay, mmv = layout_ops.apply_layout_op(
            lay,
            "move",
            {"source_block_id": "session:3333cccc11113333cccc", "direction": "left", "anchor_block_id": "kore-alpha"},
        )
        self.assertTrue(mmv["changed"])

    def test_window_ops(self) -> None:
        lay = layout_ops.synthesize_default_layout([])
        ws1 = lay["activeWorkspaceId"]

        lay, mn = layout_ops.apply_layout_op(lay, "window.new", {"label": "Build"})
        ws2 = mn["workspace_id"]
        self.assertEqual(lay["activeWorkspaceId"], ws2)
        self.assertEqual(lay["workspaces"][ws2]["title"], "Build")

        lay, mn3 = layout_ops.apply_layout_op(lay, "window.new", {"label": "Logs"})
        ws3 = mn3["workspace_id"]
        self.assertEqual(lay["workspaceOrder"], [ws1, ws2, ws3])

        # Rename
        lay, mren = layout_ops.apply_layout_op(lay, "window.rename", {"workspace_id": ws2, "label": "Compile"})
        self.assertTrue(mren["changed"])
        self.assertEqual(lay["workspaces"][ws2]["title"], "Compile")

        # Move by index, before, after
        lay, mm1 = layout_ops.apply_layout_op(lay, "window.move", {"workspace_id": ws3, "index": 1})
        self.assertEqual(lay["workspaceOrder"], [ws3, ws1, ws2])
        lay, mm2 = layout_ops.apply_layout_op(lay, "window.move", {"workspace_id": ws3, "after": ws2})
        self.assertEqual(lay["workspaceOrder"], [ws1, ws2, ws3])
        lay, mm3 = layout_ops.apply_layout_op(lay, "window.move", {"workspace_id": ws2, "before": ws1})
        self.assertEqual(lay["workspaceOrder"], [ws2, ws1, ws3])

        # Focus by label & index
        lay, mf1 = layout_ops.apply_layout_op(lay, "window.focus", {"label": "Logs"})
        self.assertEqual(mf1["active_workspace_id"], ws3)
        lay, mf2 = layout_ops.apply_layout_op(lay, "window.focus", {"index": 1})
        self.assertEqual(mf2["active_workspace_id"], ws2)

        # Close workspaces; closing last workspace raises ValueError
        lay, _ = layout_ops.apply_layout_op(lay, "window.close", {"workspace_id": ws3})
        lay, _ = layout_ops.apply_layout_op(lay, "window.close", {"workspace_id": ws2})
        self.assertEqual(lay["workspaceOrder"], [ws1])
        with self.assertRaises(ValueError):
            layout_ops.apply_layout_op(lay, "window.close", {"workspace_id": ws1})


# ------------------------------------------------------------------ 2. Broker ClientActionCoordinator & kore_open


class TestBrokerClientActionAndKoreOpen(unittest.TestCase):
    def test_client_action_coordinator_roundtrip_and_timeout(self) -> None:
        broker = ProjectionBroker()
        received: list[dict] = []
        sub_id = broker.subscribe(lambda f: received.append(f))
        try:
            created = broker.publish_client_action(
                "cli_target",
                "chrome.toggle_sidebar",
                {"open": False},
                session_key="10.0.0.1/kore-a",
                block_id="block:11112222333344445555",
                timeout_s=3.0,
            )
            call_id = created["call_id"]
            # Wrong client cannot hijack the reply
            self.assertFalse(
                broker.submit_client_action_reply(call_id, True, result={"bad": 1}, client_id="cli_other")
            )
            # Correct client resolves it
            self.assertTrue(
                broker.submit_client_action_reply(call_id, True, result={"leftOpen": False}, client_id="cli_target")
            )
            # Duplicate reply rejected
            self.assertFalse(
                broker.submit_client_action_reply(call_id, True, result={"dup": 1}, client_id="cli_target")
            )
            res = broker.wait_client_action(call_id, timeout_s=1.0)
            self.assertTrue(res["ok"])
            self.assertEqual(res["result"], {"leftOpen": False})
            self.assertEqual(res["performed_by"], "cli_target")

            # Timeout path cleans up cleanly
            c2 = broker.publish_client_action("cli_target", "palette.open", {}, timeout_s=0.1)
            t_res = broker.wait_client_action(c2["call_id"], timeout_s=0.1)
            self.assertFalse(t_res["ok"])
            self.assertTrue(t_res.get("timed_out"))
            self.assertEqual(broker.client_actions.pending(), [])
        finally:
            broker.unsubscribe(sub_id)

    def test_kore_open_local_file_atomic_prevalidation_and_browser_off(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            f1 = os.path.join(td, "report.txt")
            with open(f1, "w", encoding="utf-8") as fh:
                fh.write("hello")
            missing = os.path.join(td, "does-not-exist.txt")

            # Classify URL & local file & file:// URL
            self.assertEqual(kore_open.classify_open_target("https://example.com")["kind"], "url")
            self.assertEqual(kore_open.classify_open_target(f1)["kind"], "file")
            self.assertEqual(kore_open.classify_open_target(f"file://{f1}")["path"], os.path.abspath(f1))

            # Atomic pre-validation: if ANY target is invalid, ZERO targets are opened!
            opened_calls: list = []
            with mock.patch.object(kore_open, "_post_open_payload", side_effect=lambda p, **kw: (opened_calls.append(p), {"ok": True})[1]):
                res_bad = kore_open.open_targets(["https://example.com", missing], server_url="http://127.0.0.1:8198")
                self.assertFalse(res_bad["ok"])
                self.assertTrue(res_bad.get("validation_error"))
                self.assertEqual(opened_calls, [])

                # Valid mixed URL + local file opens both
                res_ok = kore_open.open_targets(["https://example.com", f1], server_url="http://127.0.0.1:8198")
                self.assertTrue(res_ok["ok"])
                self.assertEqual(len(opened_calls), 2)
                self.assertEqual(opened_calls[0]["url"], "https://example.com")
                self.assertEqual(opened_calls[1]["kind"], "file")
                self.assertEqual(opened_calls[1]["path"], os.path.abspath(f1))

                # KORE_BROWSER=off disables opening completely
                with mock.patch.dict(os.environ, {"KORE_BROWSER": "off"}):
                    res_off = kore_open.open_url_remote("https://example.com", server_url="http://127.0.0.1:8198")
                    self.assertFalse(res_off["ok"])
                    self.assertTrue(res_off.get("disabled"))
                    self.assertEqual(kore_open.main(["https://example.com"]), 1)


# ------------------------------------------------------------------ 3. Live In-Process HTTP & WS Server Tests


class TestPhase2ServerEndpoints(unittest.TestCase):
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
                "KORE_AGENT_TOKEN",
                "KORE_UPLOAD_MIN_FREE_BYTES",
                "KORE_FS_ROOTS",
            )
        }
        os.environ["KORE_STATE_HOME"] = os.path.join(cls._td.name, "state")
        os.environ["KORE_RUNTIME_DIR"] = os.path.join(cls._td.name, "runtime")
        os.environ["KORE_EVENTS_DB"] = os.path.join(cls._td.name, "events.db")
        os.environ["KORE_EVENTS_DB_BACKUP"] = "0"
        os.environ["WB_TOKEN_FILE"] = os.path.join(cls._td.name, ".token")
        os.environ["KORE_AGENT_TOKEN"] = "phase2-agent-token"
        os.environ["KORE_UPLOAD_MIN_FREE_BYTES"] = "1024"
        os.environ["KORE_FS_ROOTS"] = cls._td.name

        from kore.workbench import server as wb_server

        cls.srv = wb_server
        # Point HostRegistry & EntityRegistry cache to isolated temp dirs
        cls.srv._ENTITY_REG_CACHE = None
        cls.srv._SERVER_ID_CACHE = ""
        br = cls.srv.state_mod.bridge()
        br.KORE_HOSTS_FILE = os.path.join(cls._td.name, "state", "hosts.json")
        br._host_reg_instance = None
        br._host_reg_path = ""

        cls.httpd = wb_server.Server(("127.0.0.1", 0), wb_server.Handler)
        cls.port = cls.httpd.server_address[1]
        cls.thread = threading.Thread(target=cls.httpd.serve_forever, daemon=True)
        cls.thread.start()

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
        raw_response: bool = False,
    ) -> tuple[int, object, http.client.HTTPMessage]:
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
        if raw_response:
            return resp.status, data, resp_hdrs
        ctype = resp_hdrs.get("Content-Type", "")
        if "json" in ctype:
            return resp.status, json.loads(data.decode("utf-8")), resp_hdrs
        return resp.status, data.decode("utf-8", "replace"), resp_hdrs

    def _seed_entities_and_roster(self) -> dict[str, str]:
        br = self.srv.state_mod.bridge()
        self_ip = br._local_node_ip()
        ereg = self.srv._get_entity_registry()
        s_api = ereg.ensure("session", f"{self_ip}/kore-api", label="API Service", meta={"node_ip": self_ip, "name": "kore-api", "provider": "claude", "runtime": "native-pty"})
        b_api = ereg.ensure("block", f"{self_ip}/kore-api", label="API Pane", meta={"node_ip": self_ip, "name": "kore-api", "session_key": f"{self_ip}/kore-api", "session_id": s_api})
        s_dup1 = ereg.ensure("session", f"{self_ip}/kore-worker", label="Worker", meta={"node_ip": self_ip, "name": "kore-worker"})
        s_dup2 = ereg.ensure("session", "10.9.9.9/kore-worker", label="Worker", meta={"node_ip": "10.9.9.9", "name": "kore-worker"})
        self.srv._ENTITY_REG_CACHE = None

        fake_roster = {
            "ok": True,
            "nodes": [{"ip": self_ip}, {"ip": "10.9.9.9"}],
            "sessions": [
                {
                    "node_ip": self_ip,
                    "name": "kore-api",
                    "entity_id": s_api,
                    "block_id": b_api,
                    "provider": "claude",
                    "runtime": "native-pty",
                    "cwd": "/tmp/api",
                },
                {
                    "node_ip": self_ip,
                    "name": "kore-worker",
                    "entity_id": s_dup1,
                    "provider": "codex",
                    "runtime": "tmux",
                    "cwd": "/tmp/w1",
                },
                {
                    "node_ip": "10.9.9.9",
                    "name": "kore-worker",
                    "entity_id": s_dup2,
                    "provider": "shell",
                    "runtime": "native-pty",
                    "cwd": "/tmp/w2",
                },
            ],
            "labels": {},
        }
        self.srv.BROKER.publish_roster(fake_roster, force=True)
        return {
            "self_ip": self_ip,
            "s_api": s_api,
            "b_api": b_api,
            "s_dup1": s_dup1,
            "s_dup2": s_dup2,
        }

    def test_whoami_resolve_and_entities(self) -> None:
        ids = self._seed_entities_and_roster()
        self_ip = ids["self_ip"]

        # 1. GET /api/kore/whoami with valid block -> pane_known=True
        st, w, _ = self._http("GET", f"/api/kore/whoami?block={ids['b_api']}")
        self.assertEqual(st, 200)
        self.assertTrue(w["ok"])
        self.assertEqual(w["api_revision"], 43)
        self.assertEqual(w["protocol_version"], 3)
        self.assertTrue(w["in_kore_terminal"])
        self.assertTrue(w["pane_known"])
        self.assertEqual(w["block_id"], ids["b_api"])
        self.assertEqual(w["session_id"], ids["s_api"])
        self.assertEqual(w["session_key"], f"{self_ip}/kore-api")
        self.assertEqual(w["session_name"], "kore-api")
        self.assertEqual(w["backend"], "native-pty")
        self.assertEqual(w["provider"], "claude")
        self.assertGreaterEqual(w["cluster_nodes_online"], 1)
        self.assertTrue(isinstance(w["cluster_nodes"], list) and len(w["cluster_nodes"]) >= 1)

        # Unknown block -> pane_known=False
        st2, w2, _ = self._http("GET", "/api/kore/whoami?block=block:00000000000000000000")
        self.assertEqual(st2, 200)
        self.assertTrue(w2["in_kore_terminal"])
        self.assertFalse(w2["pane_known"])

        # 2. POST /api/kore/resolve (wb_read: works with ?token= too!)
        # Full block:<hex> resolves its owning session even when kinds=["session"]!
        st_r, r_blk, _ = self._http(
            "POST",
            f"/api/kore/resolve?token={self.srv.TOKEN}",
            {"queries": [ids["b_api"]], "kinds": ["session"]},
            auth=False,
        )
        self.assertEqual(st_r, 200)
        self.assertTrue(r_blk["ok"])
        self.assertEqual(r_blk["resolved"][0]["session_id"], ids["s_api"])
        self.assertEqual(r_blk["resolved"][0]["block_id"], ids["b_api"])
        self.assertEqual(r_blk["resolved"][0]["session_key"], f"{self_ip}/kore-api")

        # Short name `api` -> `kore-api`, `<ip>/api` -> `<ip>/kore-api`, hex suffix
        suffix = ids["b_api"].split(":", 1)[1][-8:]
        st_m, r_multi, _ = self._http(
            "POST",
            "/api/kore/resolve",
            {"queries": ["api", f"{self_ip}/api", suffix]},
        )
        self.assertEqual(st_m, 200)
        self.assertEqual(len(r_multi["resolved"]), 3)
        for item in r_multi["resolved"]:
            self.assertEqual(item["session_key"], f"{self_ip}/kore-api")

        # Ambiguity -> 409 with candidates
        st_amb, r_amb, _ = self._http("POST", "/api/kore/resolve", {"queries": ["worker"]})
        self.assertEqual(st_amb, 409)
        self.assertEqual(r_amb["code"], "ambiguous")
        self.assertEqual(len(r_amb["candidates"]), 2)

        # Context node_ip disambiguates `worker`!
        st_ctx, r_ctx, _ = self._http(
            "POST",
            "/api/kore/resolve",
            {"queries": ["worker"], "context": {"node_ip": "10.9.9.9"}},
        )
        self.assertEqual(st_ctx, 200)
        self.assertEqual(r_ctx["resolved"][0]["session_key"], "10.9.9.9/kore-worker")

        # Not found -> 404
        st_nf, r_nf, _ = self._http("POST", "/api/kore/resolve", {"queries": ["nonexistent-xyz"]})
        self.assertEqual(st_nf, 404)
        self.assertEqual(r_nf["code"], "not_found")

        # 3. GET /api/kore/entities
        st_e, ents, _ = self._http("GET", f"/api/kore/entities?kind=block&node_ip={self_ip}")
        self.assertEqual(st_e, 200)
        self.assertTrue(ents["ok"])
        eids = {e["entity_id"] for e in ents["entities"]}
        self.assertIn(ids["b_api"], eids)

    def test_hosts_crud_dedup_check_pause_resume(self) -> None:
        # Add two hosts sharing same server_id -> dedup annotation
        st1, r1, _ = self._http(
            "POST",
            "/api/kore/hosts",
            {"op": "add", "alias": "gpu-a", "endpoints": ["http://127.0.0.1:9"], "node_ip": "10.8.0.1", "server_id": "srv_shared_1"},
        )
        self.assertEqual(st1, 200)
        self.assertTrue(r1["ok"])
        st2, _, _ = self._http(
            "POST",
            "/api/kore/hosts",
            {"op": "add", "alias": "gpu-b", "endpoints": ["http://127.0.0.1:9"], "node_ip": "10.8.0.2", "server_id": "srv_shared_1"},
        )
        self.assertEqual(st2, 200)

        st_g, g, _ = self._http("GET", "/api/kore/hosts")
        self.assertEqual(st_g, 200)
        by_alias = {h["alias"]: h for h in g["hosts"]}
        self.assertIn("gpu-a", by_alias)
        self.assertIn("gpu-b", by_alias)
        self.assertEqual(by_alias["gpu-b"]["duplicate_of"], "gpu-a")
        self.assertIn("Same server as gpu-a", by_alias["gpu-b"]["note"])

        # Pause & resume
        st_p, rp, _ = self._http("POST", "/api/kore/hosts", {"op": "pause", "target": "gpu-a"})
        self.assertEqual(st_p, 200)
        self.assertTrue(rp["changed"])
        st_res, rr, _ = self._http("POST", "/api/kore/hosts", {"op": "resume", "target": "gpu-a"})
        self.assertEqual(st_res, 200)
        self.assertTrue(rr["changed"])

        # Check (mocked probe)
        with mock.patch("kore.multihost.ssh_bootstrap.resolve_best_endpoint", return_value=("http://127.0.0.1:9", [{"endpoint": "http://127.0.0.1:9", "ok": True, "detail": "ok"}])):
            st_ck, rck, _ = self._http("POST", "/api/kore/hosts", {"op": "check", "aliases": ["gpu-a"]})
            self.assertEqual(st_ck, 200)
            self.assertTrue(rck["results"][0]["ok"])

        # DELETE /api/kore/hosts
        st_d, rd, _ = self._http("DELETE", "/api/kore/hosts?alias=gpu-b")
        self.assertEqual(st_d, 200)
        self.assertTrue(rd["removed"])
        # Remove via POST
        st_d2, rd2, _ = self._http("POST", "/api/kore/hosts", {"op": "remove", "alias": "gpu-a"})
        self.assertEqual(st_d2, 200)
        self.assertTrue(rd2["removed"])

    def test_layout_op_endpoint_and_ws_layout_sync_broadcast(self) -> None:
        self._seed_entities_and_roster()
        ws = _WsClient("127.0.0.1", self.port, f"/ws?token={self.srv.TOKEN}")
        try:
            _hello = ws.recv_json()
            ws.send_json({"t": "session.bootstrap", "req_id": "lay-1"})
            self.assertEqual(ws.recv_json()["t"], "session.bootstrap_ok")

            st, res, _ = self._http(
                "POST",
                "/api/kore/layout/op",
                {"op": "split", "direction": "right", "ratio": 55, "profile": "p2test"},
            )
            self.assertEqual(st, 200)
            self.assertTrue(res["ok"])
            self.assertTrue(res["changed"])
            self.assertGreaterEqual(res["revision"], 1)

            sync = ws.recv_until_type("layout_sync")
            self.assertEqual(sync["profile"], "p2test")
            self.assertEqual(sync["revision"], res["revision"])
            self.assertEqual(sync["payload"]["activeWorkspaceId"], res["active_workspace_id"])
            ws.send_close(1000)
        finally:
            ws.close()

    def test_clients_actions_and_client_perform_ws_roundtrip(self) -> None:
        ids = self._seed_entities_and_roster()
        ws1 = _WsClient("127.0.0.1", self.port, f"/ws?token={self.srv.TOKEN}&kind=browser&label=MainTab")
        ws2 = _WsClient("127.0.0.1", self.port, f"/ws?token={self.srv.TOKEN}&kind=browser&label=SecondTab")
        try:
            h1 = ws1.recv_json()
            h2 = ws2.recv_json()
            cid1 = h1["client_id"]
            cid2 = h2["client_id"]

            ws1.send_json({
                "t": "client_hello",
                "protocol_version": 3,
                "kind": "browser",
                "label": "MainTab",
                "active_workspace_id": "ws-1",
                "focused_group_id": "g-1",
                "actions": ["pane.zoom", "custom.flash"],
            })
            self.assertEqual(ws1.recv_json()["t"], "welcome")
            ws1.send_json({"t": "session.bootstrap", "req_id": "c1"})
            self.assertEqual(ws1.recv_json()["t"], "session.bootstrap_ok")

            ws2.send_json({"t": "client_hello", "protocol_version": 3, "kind": "browser", "label": "SecondTab"})
            self.assertEqual(ws2.recv_json()["t"], "welcome")
            ws2.send_json({"t": "session.bootstrap", "req_id": "c2"})
            self.assertEqual(ws2.recv_json()["t"], "session.bootstrap_ok")

            # GET /api/kore/clients lists both with metadata
            st_c, cli_res, _ = self._http("GET", "/api/kore/clients?all=1")
            self.assertEqual(st_c, 200)
            by_cid = {c["client_id"]: c for c in cli_res["clients"]}
            self.assertIn(cid1, by_cid)
            self.assertEqual(by_cid[cid1]["label"], "MainTab")
            self.assertEqual(by_cid[cid1]["active_workspace_id"], "ws-1")
            self.assertIn("custom.flash", by_cid[cid1]["actions"])

            # GET /api/kore/actions includes server_actions, block_methods, and advertised custom.flash
            st_a, act_res, _ = self._http("GET", f"/api/kore/actions?client_id={cid1}")
            self.assertEqual(st_a, 200)
            self.assertEqual(act_res["client_id"], cid1)
            self.assertIn("layout.split", {a["id"] for a in act_res["server_actions"]})
            self.assertIn("terminal.ports", {a["id"] for a in act_res["block_methods"]})
            self.assertIn("custom.flash", {a["id"] for a in act_res["client_actions"]})

            # POST /api/kore/client/perform — 1) Server action
            st_sv, r_sv, _ = self._http(
                "POST",
                "/api/kore/client/perform",
                {"action": "layout.window.new", "args": {"label": "PerformedWin", "profile": "perf_prof"}},
            )
            self.assertEqual(st_sv, 200)
            self.assertEqual(r_sv["scope"], "server")
            self.assertEqual(r_sv["performed_by"], "server")
            self.assertTrue(r_sv["result"]["changed"])

            # POST /api/kore/client/perform — 2) Block method (`terminal.ports` & `terminal.process`)
            st_bm, r_bm, _ = self._http(
                "POST",
                "/api/kore/client/perform",
                {"action": "terminal.ports", "block_id": ids["b_api"]},
            )
            self.assertEqual(st_bm, 200)
            self.assertEqual(r_bm["scope"], "block")
            self.assertTrue(r_bm["result"]["ok"])

            # POST /api/kore/client/perform — 3) Browser client action targeted to cid1 over WS!
            perf_box: list[tuple[int, object]] = []

            def _call_perform() -> None:
                st_p, d_p, _ = self._http(
                    "POST",
                    "/api/kore/client/perform",
                    {
                        "client_id": cid1,
                        "action": "chrome.toggle_sidebar",
                        "args": {"open": False},
                        "timeout_ms": 5000,
                    },
                )
                perf_box.append((st_p, d_p))

            th = threading.Thread(target=_call_perform, daemon=True)
            th.start()

            req_frame = ws1.recv_until_type("client_action")
            self.assertEqual(req_frame["target_client_id"], cid1)
            self.assertEqual(req_frame["action"], "chrome.toggle_sidebar")
            self.assertEqual(req_frame["args"], {"open": False})
            ws1.send_json({
                "t": "client_action_reply",
                "call_id": req_frame["call_id"],
                "ok": True,
                "result": {"leftOpen": False},
            })

            th.join(timeout=4.0)
            self.assertEqual(len(perf_box), 1)
            st_p, d_p = perf_box[0]
            self.assertEqual(st_p, 200)
            self.assertTrue(d_p["ok"])
            self.assertEqual(d_p["scope"], "client")
            self.assertEqual(d_p["performed_by"], cid1)
            self.assertEqual(d_p["result"], {"leftOpen": False})

            # Abrupt drop of ws2 -> remains visible as 60s-grace 'lost' with all=1, hidden with all=0
            ws2.close()
            time.sleep(0.15)
            st_all, c_all, _ = self._http("GET", "/api/kore/clients?all=1")
            st_live, c_live, _ = self._http("GET", "/api/kore/clients?all=0")
            self.assertEqual(st_all, 200)
            self.assertEqual(st_live, 200)
            self.assertIn(cid2, {c["client_id"] for c in c_all["clients"]})
            self.assertNotIn(cid2, {c["client_id"] for c in c_live["clients"]})

            ws1.send_close(1000)
        finally:
            ws1.close()
            ws2.close()

    def test_fs_tar_roundtrip_and_strict_traversal_rejection(self) -> None:
        src_dir = os.path.join(self._td.name, "tar_src")
        dst_dir = os.path.join(self._td.name, "tar_dst")
        os.makedirs(os.path.join(src_dir, "nested"), exist_ok=True)
        with open(os.path.join(src_dir, "hello.txt"), "w", encoding="utf-8") as fh:
            fh.write("kore-tar-hello")
        with open(os.path.join(src_dir, "nested", "data.bin"), "wb") as fh:
            fh.write(b"\x00\x01\x02\x03kore")

        # 1. GET /api/kore/fs/tar (gzip=1) -> POST /api/kore/fs/tar
        st_g, tar_gz, hdrs = self._http("GET", f"/api/kore/fs/tar?path={src_dir}&gzip=1", raw_response=True)
        self.assertEqual(st_g, 200)
        self.assertIn("gzip", hdrs.get("Content-Type", ""))

        st_p, res_p, _ = self._http(
            "POST",
            f"/api/kore/fs/tar?dest={dst_dir}",
            tar_gz,
            headers={"Content-Type": "application/gzip"},
        )
        self.assertEqual(st_p, 200)
        self.assertTrue(res_p["ok"])
        with open(os.path.join(dst_dir, "hello.txt"), encoding="utf-8") as fh:
            self.assertEqual(fh.read(), "kore-tar-hello")
        with open(os.path.join(dst_dir, "nested", "data.bin"), "rb") as fh:
            self.assertEqual(fh.read(), b"\x00\x01\x02\x03kore")

        # 2. Malicious tar archives MUST be rejected BEFORE extracting ANY benign entry!
        def _make_evil_tar(evil_fn) -> bytes:
            bio = io.BytesIO()
            with tarfile.open(fileobj=bio, mode="w") as tf:
                # Add a benign file FIRST so we verify ZERO files get extracted when later entry is evil!
                ok_data = b"should-never-be-written"
                ti_ok = tarfile.TarInfo(name="benign.txt")
                ti_ok.size = len(ok_data)
                tf.addfile(ti_ok, io.BytesIO(ok_data))
                evil_fn(tf)
            return bio.getvalue()

        cases = [
            ("dotdot", lambda tf: tf.addfile(tarfile.TarInfo(name="../escape.txt"), io.BytesIO(b"x"))),
            ("absolute", lambda tf: tf.addfile(tarfile.TarInfo(name="/etc/evil.txt"), io.BytesIO(b"x"))),
            ("symlink_escape", lambda tf: tf.addfile(self._sym_info("lnk", "../../etc/passwd"))),
            ("hardlink_escape", lambda tf: tf.addfile(self._lnk_info("hlnk", "../outside"))),
            ("fifo_device", lambda tf: tf.addfile(self._fifo_info("badfifo"))),
            ("symlink_chain", lambda tf: (
                tf.addfile(self._sym_info("sub", ".")),
                tf.addfile(self._reg_info("sub/payload.txt", b"x"), io.BytesIO(b"x")),
            )),
            ("secret_file", lambda tf: tf.addfile(self._reg_info("authorized_keys", b"ssh-rsa AAA"), io.BytesIO(b"ssh-rsa AAA"))),
        ]
        for label, builder in cases:
            bad_dst = os.path.join(self._td.name, f"evil_dst_{label}")
            raw_evil = _make_evil_tar(builder)
            st_e, body_e, _ = self._http(
                "POST",
                f"/api/kore/fs/tar?dest={bad_dst}",
                raw_evil,
                headers={"Content-Type": "application/x-tar"},
            )
            self.assertEqual(st_e, 403, f"expected 403 for {label}, got {st_e}: {body_e}")
            self.assertFalse(
                os.path.exists(os.path.join(bad_dst, "benign.txt")),
                f"atomic pre-validation violated for {label}: benign.txt was extracted!",
            )

    @staticmethod
    def _sym_info(name: str, target: str) -> tarfile.TarInfo:
        ti = tarfile.TarInfo(name=name)
        ti.type = tarfile.SYMTYPE
        ti.linkname = target
        return ti

    @staticmethod
    def _lnk_info(name: str, target: str) -> tarfile.TarInfo:
        ti = tarfile.TarInfo(name=name)
        ti.type = tarfile.LNKTYPE
        ti.linkname = target
        return ti

    @staticmethod
    def _fifo_info(name: str) -> tarfile.TarInfo:
        ti = tarfile.TarInfo(name=name)
        ti.type = tarfile.FIFOTYPE
        return ti

    @staticmethod
    def _reg_info(name: str, data: bytes) -> tarfile.TarInfo:
        ti = tarfile.TarInfo(name=name)
        ti.size = len(data)
        return ti

    def test_help_schema_and_gen_contracts_check(self) -> None:
        st, doc, _ = self._http("GET", "/api/help")
        self.assertEqual(st, 200)
        self.assertEqual(doc["api_revision"], 43)
        paths = {ep["path"] for ep in doc["endpoints"]}
        for required in (
            "/api/kore/whoami",
            "/api/kore/resolve",
            "/api/kore/hosts",
            "/api/kore/clients",
            "/api/kore/entities",
            "/api/kore/layout/op",
            "/api/kore/actions",
            "/api/kore/client/perform",
            "/api/kore/fs/tar",
        ):
            self.assertIn(required, paths)
        ws_types = {f["t"] for f in doc["ws_frames"]}
        self.assertIn("client_action", ws_types)
        self.assertIn("client_action_reply", ws_types)

        st_l, llms, _ = self._http("GET", "/llms.txt", auth=False)
        self.assertEqual(st_l, 200)
        self.assertIn("/api/kore/layout/op", llms)
        self.assertIn("/api/kore/fs/tar", llms)

        proc = subprocess.run(
            [sys.executable, os.path.join(_ROOT, "scripts", "gen_contracts.py"), "--check"],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, f"gen_contracts --check failed: {proc.stderr}")

    def test_bug2_start_wait_ready_resolve_and_whoami_zero_lag(self) -> None:
        """BUG-2: /0 block keys, session:<hex> with kinds=['block'], live PTY merge, whoami, and start wait_ready."""
        self_ip = self.srv.state_mod.bridge()._local_node_ip()
        ereg = self.srv._get_entity_registry()
        sid = ereg.ensure("session", f"{self_ip}/kore-e2e-pty", label="kore-e2e-pty", block_type="terminal")
        bid = ereg.ensure("block", f"{self_ip}/kore-e2e-pty/0", label="kore-e2e-pty", block_type="terminal")

        # Live NativePtyBackend session NOT yet in BROKER.latest_roster()!
        live_pty_rows = [{
            "name": "kore-e2e-pty",
            "node_ip": self_ip,
            "entity_id": sid,
            "block_id": bid,
            "provider": "shell",
            "status": "running",
            "exit_code": None,
            "cwd": "/tmp",
        }]
        self.srv.BROKER.publish_roster({"ok": True, "nodes": [{"node_ip": self_ip}], "sessions": [], "labels": {}}, force=True)

        with mock.patch.object(self.srv, "_local_pty_list_sessions", return_value=live_pty_rows):
            # 1) Resolve session:<hex> when kinds=["block"] (as used by `kore send` / `kore swap`) -> 200, NOT 404!
            st_sb, doc_sb, _ = self._http("POST", "/api/kore/resolve", {"queries": [sid], "kinds": ["block"]})
            self.assertEqual(st_sb, 200, doc_sb)
            hit_sb = doc_sb["resolved"][0]
            self.assertEqual(hit_sb["session_id"], sid)
            self.assertEqual(hit_sb["block_id"], bid)
            self.assertEqual(hit_sb["name"], "kore-e2e-pty")
            self.assertEqual(hit_sb["session_key"], f"{self_ip}/kore-e2e-pty")

            # 2) Resolve block:<hex> (registered with /0 suffix!) -> clean name without /0, exact session_id!
            st_bs, doc_bs, _ = self._http("POST", "/api/kore/resolve", {"queries": [bid], "kinds": ["session"]})
            self.assertEqual(st_bs, 200, doc_bs)
            hit_bs = doc_bs["resolved"][0]
            self.assertEqual(hit_bs["name"], "kore-e2e-pty")
            self.assertEqual(hit_bs["session_id"], sid)
            self.assertEqual(hit_bs["block_id"], bid)
            self.assertEqual(hit_bs["session_key"], f"{self_ip}/kore-e2e-pty")

            # 3) Resolve by name `kore-e2e-pty` immediately even when roster cache is empty (zero lag!)
            st_nm, doc_nm, _ = self._http("POST", "/api/kore/resolve", {"queries": ["kore-e2e-pty"]})
            self.assertEqual(st_nm, 200, doc_nm)
            self.assertEqual(doc_nm["resolved"][0]["session_id"], sid)
            self.assertEqual(doc_nm["resolved"][0]["block_id"], bid)

            # 4) GET /api/kore/whoami with real KORE_BLOCK verifies cleanly!
            st_w, doc_w, _ = self._http("GET", f"/api/kore/whoami?block={bid}&session=kore-e2e-pty&node_ip={self_ip}")
            self.assertEqual(st_w, 200, doc_w)
            self.assertTrue(doc_w["in_kore_terminal"])
            self.assertTrue(doc_w["pane_known"])
            self.assertEqual(doc_w["session_id"], sid)
            self.assertEqual(doc_w["block_id"], bid)
            self.assertEqual(doc_w["session_name"], "kore-e2e-pty")
            self.assertEqual(doc_w["backend"], "native-pty")

        # 5) POST /api/kore/start with wait_ready=True waits for job completion, returns 200 + real IDs,
        # and GET /api/kore/jobs/<id> returns the job!
        fake_job = {
            "id": "j-wait-1",
            "ok": True,
            "state": "done",
            "node_ip": self_ip,
            "name": "kore-e2e-pty",
            "result": {"ok": True, "session": {"entity_id": sid, "block_id": bid, "node_ip": self_ip, "name": "kore-e2e-pty"}},
        }
        with mock.patch.object(self.srv.koreops, "submit", return_value={"id": "j-wait-1", "state": "queued", "ok": None, "node_ip": self_ip, "name": "kore-e2e-pty"}), \
             mock.patch.object(self.srv.koreops, "job", return_value=fake_job), \
             mock.patch.object(self.srv, "_trigger_roster_broadcast"):
            st_st, doc_st, _ = self._http("POST", "/api/kore/start", {
                "node_ip": self_ip,
                "name": "kore-e2e-pty",
                "confirm": f"start:{self_ip}:kore-e2e-pty",
                "runtime": "native-pty",
                "provider": "shell",
                "wait_ready": True,
            })
            self.assertEqual(st_st, 200, doc_st)
            self.assertTrue(doc_st["ok"])
            self.assertEqual(doc_st["session_id"], sid)
            self.assertEqual(doc_st["block_id"], bid)

            st_j, doc_j, _ = self._http("GET", "/api/kore/jobs/j-wait-1")
            self.assertEqual(st_j, 200, doc_j)
            self.assertEqual(doc_j["state"], "done")

        # Session was upserted into BROKER roster cache -> immediately resolvable without PTY patch!
        st_r2, doc_r2, _ = self._http("POST", "/api/kore/resolve", {"queries": ["kore-e2e-pty"]})
        self.assertEqual(st_r2, 200, doc_r2)
        self.assertEqual(doc_r2["resolved"][0]["block_id"], bid)

    def test_bug4_status_fresh_exit_code_and_undo_close_endpoints(self) -> None:
        """BUG-4: GET /api/kore/status fresh PTY exit_code enrichment + POST/GET /api/kore/undo-close."""
        self_ip = self.srv.state_mod.bridge()._local_node_ip()
        with mock.patch.object(self.srv.koreops, "read_verb", return_value={"ok": True, "state": "idle", "alive": True, "tmux": False}), \
             mock.patch.object(self.srv, "_local_pty_session_info", return_value={
                 "name": "kore-run-e7", "status": "exited", "exit_code": 7,
                 "entity_id": "session:1111aaaa2222bbbb3333", "block_id": "block:4444cccc5555dddd6666",
             }):
            st_s, doc_s, _ = self._http("GET", f"/api/kore/status?node_ip={self_ip}&name=kore-run-e7&fresh=1")
            self.assertEqual(st_s, 200, doc_s)
            self.assertFalse(doc_s["alive"])
            self.assertEqual(doc_s["state"], "exited")
            self.assertEqual(doc_s["exit_code"], 7)

        # Undo-close hold + list + restore roundtrip with ttl_remaining/id/session_key fields
        with mock.patch.object(self.srv.koreops, "policy", return_value={"enabled": True, "verbs": ["stop", "start"], "max_per_minute": 120}), \
             mock.patch.object(self.srv.koreops, "_validate", return_value={}), \
             mock.patch.object(self.srv.koreops, "validate_node_gate", return_value=None):
            st_c, doc_c, _ = self._http("POST", "/api/kore/undo-close", {
                "action": "close",
                "node_ip": self_ip,
                "name": "kore-uc-test",
                "undoable_for_secs": 30,
                "confirm": f"undo-close:{self_ip}:kore-uc-test",
            })
            self.assertEqual(st_c, 200, doc_c)
            self.assertTrue(doc_c["ok"])
            uid = doc_c["entry"]["undo_id"]
            self.assertEqual(doc_c["entry"]["id"], uid)
            self.assertEqual(doc_c["entry"]["session_key"], f"{self_ip}/kore-uc-test")

            st_l, doc_l, _ = self._http("GET", "/api/kore/undo-close")
            self.assertEqual(st_l, 200, doc_l)
            found = [e for e in doc_l["entries"] if e.get("undo_id") == uid]
            self.assertEqual(len(found), 1)
            self.assertGreater(found[0]["ttl_remaining"], 0)

            st_r, doc_r, _ = self._http("POST", "/api/kore/undo-close", {"action": "restore", "id": uid})
            self.assertEqual(st_r, 200, doc_r)
            self.assertTrue(doc_r["ok"])

    def test_bug6_server_layout_op_preresolves_and_stamps_tabs(self) -> None:
        """BUG-6: POST /api/kore/layout/op pre-resolves block:/session: IDs even when tabs only have (node_ip, name)."""
        self_ip = self.srv.state_mod.bridge()._local_node_ip()
        ereg = self.srv._get_entity_registry()
        sid1 = ereg.ensure("session", f"{self_ip}/kore-lay-a", label="kore-lay-a")
        bid1 = ereg.ensure("block", f"{self_ip}/kore-lay-a/0", label="kore-lay-a")
        sid2 = ereg.ensure("session", f"{self_ip}/kore-lay-b", label="kore-lay-b")
        bid2 = ereg.ensure("block", f"{self_ip}/kore-lay-b/0", label="kore-lay-b")

        self.srv.BROKER.publish_roster({
            "ok": True,
            "nodes": [{"node_ip": self_ip}],
            "sessions": [
                {"node_ip": self_ip, "name": "kore-lay-a", "runtime": "native-pty"},
                {"node_ip": self_ip, "name": "kore-lay-b", "runtime": "native-pty"},
            ],
            "labels": {},
        }, force=True)

        # Save a bare layout where tab t-1 ONLY has (node_ip, name) and NO block_id / session_id!
        bare_layout = {
            "workspaces": {
                "ws-1": {
                    "id": "ws-1",
                    "title": "Bare",
                    "node_ip": self_ip,
                    "cwd": "~",
                    "layout": {
                        "root": {"type": "group", "groupId": "g-1"},
                        "groups": {"g-1": {"id": "g-1", "tabIds": ["t-1"], "activeTabId": "t-1"}},
                        "tabs": {"t-1": {"id": "t-1", "kind": "terminal", "node_ip": self_ip, "name": "kore-lay-a", "writable": True}},
                        "focusedGroupId": "g-1",
                        "zoomedGroupId": None,
                    },
                    "createdAt": 1,
                    "updatedAt": 1,
                }
            },
            "workspaceOrder": ["ws-1"],
            "activeWorkspaceId": "ws-1",
        }
        self.srv.EVENT_STORE.save_layout(bare_layout, profile="bug6_prof", updated_by="test")

        # 1) Split using anchor_block_id=bid1 (NOT present on t-1!) -> server pre-resolves to (self_ip, kore-lay-a)
        #    and stamps bid2/sid2 onto newly created tab!
        st_sp, doc_sp, _ = self._http("POST", "/api/kore/layout/op", {
            "op": "split",
            "profile": "bug6_prof",
            "direction": "right",
            "anchor_block_id": bid1,
            "tab": {"kind": "terminal", "node_ip": self_ip, "name": "kore-lay-b"},
        })
        self.assertEqual(st_sp, 200, doc_sp)
        self.assertTrue(doc_sp["ok"])
        ws_lay = doc_sp["payload"]["workspaces"]["ws-1"]["layout"]
        new_tab = ws_lay["tabs"][doc_sp["tab_id"]]
        self.assertEqual(new_tab["block_id"], bid2)
        self.assertEqual(new_tab["session_id"], sid2)

        # 2) Swap using session IDs (sid1, sid2) -> pre-resolved & swapped cleanly!
        st_sw, doc_sw, _ = self._http("POST", "/api/kore/layout/op", {
            "op": "swap",
            "profile": "bug6_prof",
            "a_block_id": sid1,
            "b_block_id": sid2,
        })
        self.assertEqual(st_sw, 200, doc_sw)
        self.assertTrue(doc_sw["ok"])
        self.assertTrue(doc_sw["changed"])

        # 3) Split with NO anchor -> defaults to focusedGroupId and succeeds!
        st_sp2, doc_sp2, _ = self._http("POST", "/api/kore/layout/op", {
            "op": "split",
            "profile": "bug6_prof",
            "direction": "below",
        })
        self.assertEqual(st_sp2, 200, doc_sp2)
        self.assertTrue(doc_sp2["ok"])


if __name__ == "__main__":
    unittest.main()
