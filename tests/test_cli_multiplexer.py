"""Comprehensive unit & in-process HTTP/WS integration tests for the unified `kore` multiplexer CLI."""
from __future__ import annotations

import base64
import hashlib
import http.server
import io
import json
import os
import struct
import tarfile
import tempfile
import threading
import unittest
import urllib.parse
from typing import Any
from unittest import mock

from kore import cli as cli_mod
from kore.cli_runtime import (
    EXIT_ERR,
    EXIT_NOT_FOUND,
    EXIT_OK,
    EXIT_UNREACHABLE,
    EXIT_USAGE,
    encode_key_chord,
    extract_global_flags,
    load_json_arg,
    parse_duration,
    parse_kv_args,
)

_WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"


class _MockKoreState:
    """In-memory mock Kore cluster backing our real ThreadingHTTPServer."""

    def __init__(self) -> None:
        self.token = "test-wb-token-123"
        self.requests: list[dict[str, Any]] = []
        self.auth_fail = False
        self.wait_status_polls = 0
        self.wait_exit_code = 42
        self.wait_alive = False
        self.activity_state_after_polls = "idle"
        self.ws_events: list[dict[str, Any]] = [
            {"t": "activity_update", "seq": 10, "session_key": "10.0.0.1/kore-main", "records": [{"state": "working"}]},
            {"t": "layout_sync", "seq": 11, "revision": 5, "profile": "default"},
        ]
        self.hosts: list[dict[str, Any]] = [
            {"label": "local-ctrl", "node_ip": "10.0.0.1", "hostname": "ctrl01", "state": "online", "source": "cluster", "server_id": "srv_aaa111222333"},
            {"label": "gpu-02", "node_ip": "10.0.0.2", "hostname": "gpu02", "state": "online", "source": "cluster", "server_id": "srv_aaa111222333"},
            {"label": "ext-box", "endpoints": ["http://127.0.0.1:9999"], "state": "online", "source": "registry", "server_id": "srv_bbb999"},
        ]
        self.sessions: list[dict[str, Any]] = [
            {
                "node_ip": "10.0.0.1",
                "name": "kore-main",
                "session_key": "10.0.0.1/kore-main",
                "session_id": "session:11112222333344445555",
                "block_id": "block:aaaa1111bbbb2222cccc",
                "window_id": "ws-1",
                "provider": "claude",
                "runtime": "native-pty",
                "cwd": "/workspace/app",
                "state": "working",
                "alive": True,
            },
            {
                "node_ip": "10.0.0.2",
                "name": "kore-train",
                "session_key": "10.0.0.2/kore-train",
                "session_id": "session:99998888777766665555",
                "block_id": "block:dddd3333eeee4444ffff",
                "window_id": "ws-2",
                "provider": "shell",
                "runtime": "tmux",
                "cwd": "/data/train",
                "state": "idle",
                "alive": True,
            },
        ]
        self.files: dict[str, bytes] = {"/remote/hello.txt": b"hello-from-remote\n"}
        self.tar_uploads: list[tuple[str, str, bytes]] = []
        self.tunnels: list[dict[str, Any]] = [
            {"id": "tun:1234567890abcdef", "state": "active", "direction": "local", "listen": "127.0.0.1:3000", "connect": "127.0.0.1:3000"},
        ]
        self.config: dict[str, Any] = {"theme": "dark", "max_sessions": 64}
        self.jobs: dict[str, dict[str, Any]] = {}
        self.async_start_mode: bool = False
        self.async_start_done_after: int = 2
        self.async_start_final_state: str = "done"
        self.async_start_error: str = ""
        self.wait_alive_polls_before_exit: int = 0
        self.layout: dict[str, Any] = {
            "activeWorkspaceId": "ws-1",
            "workspaceOrder": ["ws-1", "ws-2"],
            "workspaces": {
                "ws-1": {"label": "Main", "focusedGroupId": "grp-1", "zoomedGroupId": None, "groups": {"grp-1": {}, "grp-2": {}}},
                "ws-2": {"label": "Train", "focusedGroupId": "grp-3", "zoomedGroupId": None, "groups": {"grp-3": {}}},
            },
        }


def _make_handler(state: _MockKoreState):
    class Handler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, fmt: str, *args: Any) -> None:
            return

        def _send_json(self, code: int, obj: Any) -> None:
            raw = json.dumps(obj).encode("utf-8")
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

        def _send_bytes(self, code: int, data: bytes, ctype: str = "application/octet-stream") -> None:
            self.send_response(code)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def _check_auth(self) -> bool:
            if state.auth_fail:
                self._send_json(401, {"ok": False, "error": "unauthorized"})
                return False
            return True

        def _read_body(self) -> bytes:
            clen = int(self.headers.get("Content-Length") or "0")
            return self.rfile.read(clen) if clen > 0 else b""

        def _record(self, method: str, path: str, query: dict[str, list[str]], body: Any = None, raw: bytes = b"") -> None:
            state.requests.append({
                "method": method,
                "path": path,
                "query": query,
                "body": body,
                "raw_len": len(raw),
                "headers": {k.lower(): v for k, v in self.headers.items()},
            })

        def _handle_ws_upgrade(self) -> None:
            key = self.headers.get("Sec-WebSocket-Key", "")
            accept = base64.b64encode(hashlib.sha1((key + _WS_GUID).encode("ascii")).digest()).decode("ascii")
            resp = (
                "HTTP/1.1 101 Switching Protocols\r\n"
                "Upgrade: websocket\r\n"
                "Connection: Upgrade\r\n"
                f"Sec-WebSocket-Accept: {accept}\r\n\r\n"
            ).encode("ascii")
            self.connection.sendall(resp)
            for ev in state.ws_events:
                payload = json.dumps(ev).encode("utf-8")
                hdr = bytearray([0x81])
                if len(payload) < 126:
                    hdr.append(len(payload))
                else:
                    hdr.append(126)
                    hdr.extend(struct.pack("!H", len(payload)))
                self.connection.sendall(bytes(hdr) + payload)
            # Send clean close frame
            self.connection.sendall(b"\x88\x00")
            self.close_connection = True

        def do_GET(self) -> None:  # noqa: N802
            sp = urllib.parse.urlsplit(self.path)
            qs = urllib.parse.parse_qs(sp.query)
            if self.headers.get("Upgrade", "").lower() == "websocket":
                self._record("WS", sp.path, qs)
                self._handle_ws_upgrade()
                return
            if not self._check_auth():
                return
            self._record("GET", sp.path, qs)

            if sp.path == "/api/health":
                self._send_json(200, {"ok": True})
                return
            if sp.path == "/api/kore/whoami":
                blk = (qs.get("block") or [""])[0]
                sess = (qs.get("session") or [""])[0]
                nip = (qs.get("node_ip") or ["10.0.0.1"])[0]
                in_term = bool(blk or sess)
                self._send_json(200, {
                    "ok": True,
                    "server_url": f"http://127.0.0.1:{self.server.server_port}",
                    "server_id": "srv_aaa111222333",
                    "version": "0.8.0",
                    "protocol_version": 3,
                    "api_revision": 43,
                    "local_node_ip": "10.0.0.1",
                    "target_node_ip": nip,
                    "node_label": "gpu-02" if nip == "10.0.0.2" else "local-ctrl",
                    "hostname": "ctrl01",
                    "principal": "root",
                    "in_kore_terminal": in_term,
                    "pane_known": in_term,
                    "session_id": "session:11112222333344445555" if in_term else "",
                    "window_id": "ws-1" if in_term else "",
                    "block_id": blk,
                    "session_key": "10.0.0.1/kore-main" if in_term else "",
                    "cluster_nodes_online": 2,
                })
                return
            if sp.path == "/api/kore/hosts":
                self._send_json(200, {"ok": True, "hosts": state.hosts})
                return
            if sp.path == "/api/kore/roster":
                self._send_json(200, {
                    "ok": True,
                    "nodes": [
                        {"node_ip": "10.0.0.1", "hostname": "ctrl01", "status": "online"},
                        {"node_ip": "10.0.0.2", "hostname": "gpu02", "status": "online"},
                    ],
                    "labels": {"10.0.0.1": "local-ctrl", "10.0.0.2": "gpu-02"},
                    "sessions": state.sessions,
                })
                return
            if sp.path == "/api/kore/sysinfo":
                self._send_json(200, {
                    "ok": True,
                    "nodes": {
                        "10.0.0.1": {"cpu_pct": 18.0, "mem_used_gb": 12.5, "mem_total_gb": 64.0, "gpus": []},
                        "10.0.0.2": {
                            "cpu_pct": 64.0,
                            "mem_used_gb": 48.0,
                            "mem_total_gb": 256.0,
                            "gpus": [{"index": 0, "name": "NVIDIA H100", "util_pct": 92, "mem_used_mb": 65000, "mem_total_mb": 81920, "temp_c": 67}],
                        },
                    },
                })
                return
            if sp.path == "/api/kore/activity":
                state.wait_status_polls += 1
                st = state.activity_state_after_polls if state.wait_status_polls >= 2 else "working"
                self._send_json(200, {
                    "ok": True,
                    "records": [
                        {"id": "a1", "session_key": "10.0.0.1/kore-main", "block_id": "block:aaaa1111bbbb2222cccc", "state": st, "updated_at": 100.0},
                        {"id": "a2", "session_key": "10.0.0.2/kore-train", "block_id": "block:dddd3333eeee4444ffff", "state": "idle", "updated_at": 101.0},
                    ],
                })
                return
            if sp.path == "/api/kore/status":
                name = (qs.get("name") or [""])[0]
                if "missing" in name:
                    self._send_json(404, {"ok": False, "code": "not_found", "error": f"session not found: {name}"})
                    return
                state.wait_status_polls += 1
                if state.wait_alive or (state.wait_alive_polls_before_exit > 0 and state.wait_status_polls <= state.wait_alive_polls_before_exit):
                    self._send_json(200, {"ok": True, "state": "running", "alive": True, "tmux": False})
                else:
                    self._send_json(200, {"ok": True, "state": "exited", "alive": False, "tmux": False, "exit_code": state.wait_exit_code})
                return
            if sp.path == "/api/kore/read":
                self._send_json(200, {"ok": True, "output": "line1\\\ncont\nline2\n\n\n", "cols": 80, "rows": 24})
                return
            if sp.path == "/api/kore/pty/format":
                fmt = (qs.get("format") or ["text"])[0]
                self._send_json(200, {"ok": True, "format": fmt, "output": f"<{fmt}>captured</{fmt}>\n"})
                return
            if sp.path == "/api/kore/layout":
                self._send_json(200, {"ok": True, "revision": 3, "payload": state.layout})
                return
            if sp.path == "/api/kore/clients":
                self._send_json(200, {
                    "ok": True,
                    "clients": [
                        {"client_id": "cli_abcdef123456", "kind": "browser", "label": "chrome-main", "ip": "10.0.0.9", "active_workspace_id": "ws-1", "actions": ["pane.split", "session.select"]},
                    ],
                })
                return
            if sp.path == "/api/kore/entities":
                self._send_json(200, {
                    "ok": True,
                    "entities": [
                        {"id": "block:aaaa1111bbbb2222cccc", "kind": "terminal", "node_ip": "10.0.0.1", "session_key": "10.0.0.1/kore-main", "label": "main"},
                    ],
                })
                return
            if sp.path == "/api/kore/actions":
                self._send_json(200, {
                    "ok": True,
                    "server_actions": [{"name": "session.rename", "description": "Rename session", "args": {"type": "object", "properties": {"label": {"type": "string"}, "force": {"type": "boolean"}}, "required": ["label"]}}],
                    "client_actions": [{"name": "pane.split", "description": "Split pane", "args": {"type": "object", "properties": {"direction": {"type": "string"}, "ratio": {"type": "integer"}}}}],
                    "block_methods": [{"name": "terminal.clear", "description": "Clear screen", "args": {"type": "object", "properties": {}}}],
                })
                return
            if sp.path == "/api/kore/ports":
                self._send_json(200, {"ok": True, "ports": [{"host": "127.0.0.1", "port": 5173, "pid": 999}]})
                return
            if sp.path == "/api/kore/tunnels":
                self._send_json(200, {"ok": True, "tunnels": state.tunnels})
                return
            if sp.path == "/api/kore/undo-close":
                self._send_json(200, {"ok": True, "entries": [{"id": "undo-1", "session_key": "10.0.0.1/kore-old", "ttl_remaining": 45}]})
                return
            if sp.path == "/api/kore/config":
                self._send_json(200, {"ok": True, "config": state.config})
                return
            if sp.path == "/api/kore/fs/readb":
                p = (qs.get("path") or [""])[0]
                data = state.files.get(p)
                if data is None:
                    self._send_json(404, {"ok": False, "code": "not_found", "error": "file not found"})
                    return
                self._send_json(200, {"ok": True, "data": base64.b64encode(data).decode("ascii"), "eof": True})
                return
            if sp.path == "/api/kore/fs/tar":
                buf = io.BytesIO()
                with tarfile.open(fileobj=buf, mode="w:gz") as tf:
                    info = tarfile.TarInfo(name="pkg/sub.txt")
                    payload = b"tar-download-ok\n"
                    info.size = len(payload)
                    tf.addfile(info, io.BytesIO(payload))
                self._send_bytes(200, buf.getvalue(), "application/gzip")
                return
            if sp.path == "/api/kore/events":
                self._send_json(200, {"ok": True, "events": [{"seq": 5, "type": "output", "text": "hi"}]})
                return
            if sp.path == "/api/kore/job":
                jid = (qs.get("id") or [""])[0]
                if jid in state.jobs:
                    j = state.jobs[jid]
                    polls = j.get("_polls", 0) + 1
                    j["_polls"] = polls
                    if polls >= int(j.get("_done_after", 1)):
                        j["state"] = j.get("_final_state", "done")
                        if j["state"] == "failed":
                            j["ok"] = False
                            if j.get("_error"):
                                j["error"] = j["_error"]
                    self._send_json(200, {k: v for k, v in j.items() if not k.startswith("_")})
                    return
                self._send_json(404, {"ok": False, "error": "no such job"})
                return
            if sp.path.startswith("/api/kore/jobs/"):
                jid = sp.path[len("/api/kore/jobs/"):]
                if jid in state.jobs:
                    j = state.jobs[jid]
                    self._send_json(200, {k: v for k, v in j.items() if not k.startswith("_")})
                    return
                self._send_json(404, {"ok": False, "error": "no such job"})
                return
            if sp.path == "/api/help":
                self._send_json(200, {"ok": True, "protocol_version": 3, "api_revision": 43, "endpoints": [{"method": "GET", "path": "/api/kore/whoami", "auth": "wb_read", "summary": "Verify identity"}]})
                return
            self._send_json(404, {"ok": False, "code": "not_found", "error": f"unknown path {sp.path}"})

        def do_POST(self) -> None:  # noqa: N802
            if not self._check_auth():
                return
            sp = urllib.parse.urlsplit(self.path)
            qs = urllib.parse.parse_qs(sp.query)
            raw = self._read_body()
            body = None
            if self.headers.get("Content-Type", "").startswith("application/json") and raw:
                body = json.loads(raw.decode("utf-8"))
            self._record("POST", sp.path, qs, body=body, raw=raw)

            if sp.path == "/api/kore/resolve":
                queries = (body or {}).get("queries") or []
                ctx_node = ((body or {}).get("context") or {}).get("node_ip", "")
                resolved = []
                for q in queries:
                    matched = None
                    for s in state.sessions:
                        if ctx_node and s["node_ip"] != ctx_node and "/" not in q and not q.startswith(("block:", "session:")):
                            continue
                        if q in (s["block_id"], s["session_id"], s["name"], s["session_key"]) or s["name"] == f"kore-{q}":
                            matched = s
                            break
                        if len(q) >= 4 and (s["block_id"].endswith(q) or s["session_id"].endswith(q)):
                            matched = s
                            break
                    if matched is None:
                        self._send_json(404, {"ok": False, "code": "not_found", "error": f"target not found: {q}"})
                        return
                    resolved.append(dict(matched))
                self._send_json(200, {"ok": True, "resolved": resolved})
                return

            if sp.path == "/api/kore/start":
                name = (body or {}).get("name", "kore-new")
                nip = (body or {}).get("node_ip", "10.0.0.1")
                if state.async_start_mode:
                    jid = f"j-async-{len(state.jobs) + 1}"
                    state.jobs[jid] = {
                        "id": jid,
                        "ok": True,
                        "state": "running",
                        "node_ip": nip,
                        "name": name,
                        "result": {
                            "ok": True,
                            "session": {
                                "entity_id": "session:a1b2c3d4e5f60718293a",
                                "block_id": "block:9a8b7c6d5e4f30211223",
                                "node_ip": nip,
                                "name": name,
                            },
                        },
                        "_polls": 0,
                        "_done_after": state.async_start_done_after,
                        "_final_state": state.async_start_final_state,
                        "_error": state.async_start_error,
                    }
                    self._send_json(202, {
                        "ok": True,
                        "id": jid,
                        "state": "running",
                        "node_ip": nip,
                        "name": name,
                        "session_id": "",
                        "block_id": "",
                    })
                    return
                self._send_json(200, {
                    "ok": True,
                    "session_id": "session:feedface001122334455",
                    "block_id": "block:cafe0011223344556677",
                    "session_key": f"{nip}/{name}",
                })
                return
            if sp.path == "/api/kore/input":
                self._send_json(200, {"ok": True})
                return
            if sp.path == "/api/kore/stop":
                self._send_json(200, {"ok": True, "stopped": (body or {}).get("name")})
                return
            if sp.path == "/api/kore/undo-close":
                self._send_json(200, {"ok": True, "held": True, "id": "undo-99"})
                return
            if sp.path == "/api/kore/layout/op":
                op = (body or {}).get("op", "")
                self._send_json(200, {"ok": True, "op": op, "revision": 4, "workspace_id": "ws-1", "focused_group_id": "grp-2", "zoomed_group_id": "grp-1" if (body or {}).get("mode") != "off" else None})
                return
            if sp.path == "/api/kore/resize":
                self._send_json(200, {"ok": True, "cols": (body or {}).get("cols"), "rows": (body or {}).get("rows")})
                return
            if sp.path == "/api/kore/client/perform":
                self._send_json(200, {"ok": True, "performed_by": (body or {}).get("client_id") or "server", "action": (body or {}).get("action"), "args": (body or {}).get("args"), "result": {"done": True}})
                return
            if sp.path == "/api/kore/session/title":
                self._send_json(200, {"ok": True, "title": (body or {}).get("title")})
                return
            if sp.path == "/api/kore/hosts":
                op = (body or {}).get("op")
                if op == "check":
                    self._send_json(200, {"ok": True, "results": [{"label": "gpu-02", "status": "reachable", "endpoint": "10.0.0.2", "latency_ms": 3}]})
                    return
                self._send_json(200, {"ok": True, "op": op})
                return
            if sp.path == "/api/kore/tunnels":
                self._send_json(200, {"ok": True, "id": "tun:new123", "local_port": 18080, "remote_port": 19090})
                return
            if sp.path == "/api/kore/open-url":
                self._send_json(200, {"ok": True, "opened": True})
                return
            if sp.path == "/api/kore/ssh-agent":
                self._send_json(200, {"ok": True, "virtual_sock": "/tmp/v.sock"})
                return
            if sp.path == "/api/kore/upload":
                self._send_json(200, {"ok": True, "bytes": len(raw)})
                return
            if sp.path == "/api/kore/fs/tar":
                dest = (qs.get("dest") or [""])[0]
                nip = (qs.get("node_ip") or [""])[0]
                state.tar_uploads.append((nip, dest, raw))
                self._send_json(200, {"ok": True, "dest": dest, "bytes": len(raw)})
                return
            if sp.path == "/api/kore/ui-prompt":
                kind = (body or {}).get("kind")
                val = True if kind == "confirm" else ("opt1" if kind == "pick" else "typed-answer")
                self._send_json(200, {"ok": True, "confirmed": True, "value": val})
                return
            if sp.path == "/api/kore/config":
                self._send_json(200, {"ok": True, "updated": body})
                return
            if sp.path == "/api/kore/host/pause":
                self._send_json(200, {"ok": True, "action": (body or {}).get("action")})
                return
            if sp.path == "/api/kore/adopt":
                self._send_json(200, {"ok": True, "adopted": (body or {}).get("names")})
                return
            self._send_json(404, {"ok": False, "code": "not_found", "error": f"unknown POST {sp.path}"})

    return Handler


class TestCliMultiplexer(unittest.TestCase):
    def setUp(self) -> None:
        self.state = _MockKoreState()
        self.srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _make_handler(self.state))
        self.port = self.srv.server_address[1]
        self.base_url = f"http://127.0.0.1:{self.port}"
        self.thread = threading.Thread(target=self.srv.serve_forever, daemon=True)
        self.thread.start()
        self.td = tempfile.TemporaryDirectory()
        self.base_env = {
            "KORE_SERVER_URL": self.base_url,
            "KORE_WB_TOKEN": self.state.token,
            "KORE_STATE_HOME": os.path.join(self.td.name, "state"),
            "KORE_RUNTIME_DIR": os.path.join(self.td.name, "runtime"),
            "HOME": self.td.name,
            "XDG_CONFIG_HOME": os.path.join(self.td.name, ".config"),
            # Deliberately poison proxy vars to verify proxy bypass!
            "HTTP_PROXY": "http://127.0.0.1:1",
            "HTTPS_PROXY": "http://127.0.0.1:1",
        }

    def tearDown(self) -> None:
        self.srv.shutdown()
        self.srv.server_close()
        self.td.cleanup()

    def _run_cli(
        self,
        argv: list[str],
        *,
        extra_env: dict[str, str] | None = None,
        stdin_text: str = "",
    ) -> tuple[int, str, str]:
        env = dict(self.base_env)
        if extra_env:
            env.update(extra_env)
        out_buf = io.StringIO()
        err_buf = io.StringIO()
        in_buf = io.StringIO(stdin_text)
        # Clear any ambient KORE_BLOCK/KORE_SESSION/KORE_HOST/OSC7577_TOKEN from test runner's shell
        clean_patch = {
            "KORE_BLOCK": "",
            "KORE_SESSION": "",
            "KORE_SESSION_ID": "",
            "KORE_ENTITY_ID": "",
            "KORE_PTY_NAME": "",
            "KORE_HOST": "",
            "KORE_CLIENT": "",
            "KORE_JSON": "",
            "OSC7577_TOKEN": "",
            "KORE_OSC7577_TOKEN": "",
        }
        clean_patch.update(env)
        with mock.patch.dict(os.environ, clean_patch, clear=False), \
             mock.patch("sys.stdout", out_buf), \
             mock.patch("sys.stderr", err_buf), \
             mock.patch("sys.stdin", in_buf):
            rc = cli_mod.main(argv)
        return rc, out_buf.getvalue(), err_buf.getvalue()

    # ----------------------------------------------------------------- 1. Help & Global Flags & Exit Codes

    def test_grouped_help_and_version(self) -> None:
        rc, out, err = self._run_cli(["--help"])
        self.assertEqual(rc, EXIT_OK)
        self.assertEqual(err, "")
        for section in (
            "Common Commands:",
            "Layout Commands:",
            "Resource Commands:",
            "Automation & Introspection:",
            "Cluster, Host & Server:",
            "Agent Enablement & Tools:",
        ):
            self.assertIn(section, out)
        self.assertIn("Exit Codes: 0=ok  1=error  2=usage  3=not-found  4=unreachable/auth", out)

        rc_v, out_v, _ = self._run_cli(["version", "--json"])
        self.assertEqual(rc_v, EXIT_OK)
        vdata = json.loads(out_v)
        self.assertTrue(vdata["ok"])
        self.assertEqual(vdata["protocol_version"], 3)

    def test_five_tier_exit_codes(self) -> None:
        # 2 = usage error (aborts BEFORE writing any stdout JSON!)
        rc2, out2, err2 = self._run_cli(["--json", "not-a-real-cmd"])
        self.assertEqual(rc2, EXIT_USAGE)
        self.assertEqual(out2, "")
        self.assertIn("unknown command", err2)

        rc2b, out2b, _ = self._run_cli(["run", "--ratio", "200", "--json"])
        self.assertEqual(rc2b, EXIT_USAGE)
        self.assertEqual(out2b, "")

        # 3 = target not found
        rc3, _, _ = self._run_cli(["kill", "nonexistent-session"])
        self.assertEqual(rc3, EXIT_NOT_FOUND)

        # 4 = auth rejected (401)
        self.state.auth_fail = True
        rc4, _, _ = self._run_cli(["whoami", "--json"])
        self.assertEqual(rc4, EXIT_UNREACHABLE)
        self.state.auth_fail = False

        # 4 = unreachable server
        rc4b, _, _ = self._run_cli(["-S", "http://127.0.0.1:1", "--timeout", "1s", "whoami"])
        self.assertEqual(rc4b, EXIT_UNREACHABLE)

    def test_global_flags_parsing_and_helpers(self) -> None:
        opts, rem = extract_global_flags(["-S", "gpu-02", "-s", "block:abc", "--json", "-vv", "--timeout", "30s", "ls", "--", "-S", "ignored"])
        self.assertEqual(opts.host, "gpu-02")
        self.assertEqual(opts.session, "block:abc")
        self.assertTrue(opts.as_json)
        self.assertEqual(opts.verbose, 2)
        self.assertEqual(opts.timeout, 30.0)
        self.assertEqual(rem, ["ls", "--", "-S", "ignored"])

        self.assertAlmostEqual(parse_duration("500ms"), 0.5)
        self.assertAlmostEqual(parse_duration("2m"), 120.0)
        self.assertAlmostEqual(parse_duration("1h30m"), 5400.0)

        # @file & stdin JSON loader
        jf = os.path.join(self.td.name, "args.json")
        with open(jf, "w", encoding="utf-8") as fh:
            json.dump({"ratio": 35}, fh)
        self.assertEqual(load_json_arg(f"@{jf}"), {"ratio": 35})
        self.assertEqual(load_json_arg("-", stdin=io.StringIO('{"x": 1}')), {"x": 1})

        # Typed KV parser
        kv = parse_kv_args(
            ["direction=right", "ratio=30", "force=true"],
            schema={"properties": {"direction": {"type": "string"}, "ratio": {"type": "integer"}, "force": {"type": "boolean"}}},
        )
        self.assertEqual(kv, {"direction": "right", "ratio": 30, "force": True})

    # ----------------------------------------------------------------- 2. Identity-First Resolution & -S Clearing

    def test_identity_resolution_block_beats_session_and_host_clears_env(self) -> None:
        # KORE_BLOCK wins over KORE_SESSION
        rc, _, _ = self._run_cli(
            ["send", "hello"],
            extra_env={
                "KORE_BLOCK": "block:aaaa1111bbbb2222cccc",
                "KORE_SESSION": "kore-train",
            },
        )
        self.assertEqual(rc, EXIT_OK)
        inp = [r for r in self.state.requests if r["path"] == "/api/kore/input"][-1]
        self.assertEqual(inp["body"]["name"], "kore-main")
        self.assertEqual(inp["body"]["node_ip"], "10.0.0.1")

        # -S HOST explicitly CLEARS inherited KORE_BLOCK and KORE_SESSION!
        self.state.requests.clear()
        rc2, out2, _ = self._run_cli(
            ["-S", "gpu-02", "whoami", "--json"],
            extra_env={
                "KORE_BLOCK": "block:aaaa1111bbbb2222cccc",
                "KORE_SESSION": "kore-main",
            },
        )
        self.assertEqual(rc2, EXIT_OK)
        data = json.loads(out2)
        self.assertEqual(data["target_node_ip"], "10.0.0.2")
        self.assertFalse(data["in_kore_terminal"])
        who_req = [r for r in self.state.requests if r["path"] == "/api/kore/whoami"][-1]
        self.assertNotIn("block", who_req["query"])
        self.assertNotIn("session", who_req["query"])

        # Without -S, whoami passes inherited KORE_BLOCK
        rc3, out3, _ = self._run_cli(
            ["whoami", "--json"],
            extra_env={"KORE_BLOCK": "block:aaaa1111bbbb2222cccc"},
        )
        self.assertEqual(rc3, EXIT_OK)
        data3 = json.loads(out3)
        self.assertTrue(data3["in_kore_terminal"])
        self.assertEqual(data3["block_id"], "block:aaaa1111bbbb2222cccc")

    # ----------------------------------------------------------------- 3. send & send-key Encoding

    def test_send_vs_send_key_encoding(self) -> None:
        # Exhaustive key chord encoder checks
        self.assertEqual(encode_key_chord("enter"), b"\r")
        self.assertEqual(encode_key_chord("escape"), b"\x1b")
        self.assertEqual(encode_key_chord("esc"), b"\x1b")
        self.assertEqual(encode_key_chord("tab"), b"\t")
        self.assertEqual(encode_key_chord("shift+tab"), b"\x1b[Z")
        self.assertEqual(encode_key_chord("space"), b" ")
        self.assertEqual(encode_key_chord("backspace"), b"\x7f")
        self.assertEqual(encode_key_chord("delete"), b"\x1b[3~")
        self.assertEqual(encode_key_chord("insert"), b"\x1b[2~")
        self.assertEqual(encode_key_chord("home"), b"\x1b[H")
        self.assertEqual(encode_key_chord("end"), b"\x1b[F")
        self.assertEqual(encode_key_chord("pgup"), b"\x1b[5~")
        self.assertEqual(encode_key_chord("pagedown"), b"\x1b[6~")
        self.assertEqual(encode_key_chord("up"), b"\x1b[A")
        self.assertEqual(encode_key_chord("f1"), b"\x1bOP")
        self.assertEqual(encode_key_chord("f12"), b"\x1b[24~")
        self.assertEqual(encode_key_chord("ctrl+c"), b"\x03")
        self.assertEqual(encode_key_chord("ctrl+d"), b"\x04")
        self.assertEqual(encode_key_chord("alt+b"), b"\x1bb")
        self.assertEqual(encode_key_chord("G"), b"g")
        self.assertEqual(encode_key_chord("shift+g"), b"G")
        self.assertEqual(encode_key_chord("[KeyQ]"), b"q")
        self.assertEqual(encode_key_chord("ctrl+[KeyQ]"), b"\x11")
        self.assertEqual(encode_key_chord("ctrl+shift+p"), b"\x1b[112;6u")
        self.assertEqual(encode_key_chord("ctrl+[KeyQ]", action="release"), b"\x1b[113;5:3u")

        # `kore send` reads stdin when text omitted & sends NO trailing Enter without --submit
        rc, _, _ = self._run_cli(
            ["send", "-b", "block:aaaa1111bbbb2222cccc", "--raw"],
            stdin_text="raw-line-1\nraw-line-2",
        )
        self.assertEqual(rc, EXIT_OK)
        req = [r for r in self.state.requests if r["path"] == "/api/kore/input"][-1]
        decoded = "".join(chr(int(c, 16)) for c in req["body"]["hex"].split())
        self.assertEqual(decoded, "raw-line-1\nraw-line-2")

        # `kore send-key` sends encoded VT bytes
        rc2, out2, _ = self._run_cli(["send-key", "-b", "block:aaaa1111bbbb2222cccc", "--json", "ctrl+c", "enter"])
        self.assertEqual(rc2, EXIT_OK)
        parsed = json.loads(out2)
        self.assertEqual(parsed["bytes_hex"], "030d")

    # ----------------------------------------------------------------- 4. run --wait, split, capture, kill

    def test_run_wait_emits_creation_json_before_exit_code(self) -> None:
        self.state.wait_exit_code = 42
        rc, out, _ = self._run_cli([
            "run", "--split", "below", "--ratio", "30", "--label", "build",
            "--env", "FOO=bar", "--keep-open", "--wait", "--json", "--", "make", "test",
        ])
        self.assertEqual(rc, 42)
        created = json.loads(out.strip())
        self.assertTrue(created["ok"])
        self.assertEqual(created["command"], "make test")
        # Verify layout split op was issued
        ops = [r for r in self.state.requests if r["path"] == "/api/kore/layout/op"]
        self.assertTrue(any(o["body"]["op"] == "split" and o["body"]["direction"] == "below" and o["body"]["ratio"] == 30 for o in ops))

        # `kore split` defaults to right and optional shell
        self.state.requests.clear()
        rc_s, out_s, _ = self._run_cli(["split", "--json"])
        self.assertEqual(rc_s, EXIT_OK)
        self.assertTrue(json.loads(out_s)["ok"])
        ops_s = [r for r in self.state.requests if r["path"] == "/api/kore/layout/op"]
        self.assertEqual(ops_s[-1]["body"]["direction"], "right")

    def test_capture_trim_unwrap_and_formats(self) -> None:
        rc, out, _ = self._run_cli(["capture", "-b", "block:aaaa1111bbbb2222cccc", "--trim", "--unwrap"])
        self.assertEqual(rc, EXIT_OK)
        self.assertEqual(out, "line1cont\nline2\n")

        rc_h, out_h, _ = self._run_cli(["capture", "-b", "block:aaaa1111bbbb2222cccc", "--format", "html"])
        self.assertEqual(rc_h, EXIT_OK)
        self.assertIn("<html>captured</html>", out_h)

    def test_kill_atomic_pre_resolve_and_undoable(self) -> None:
        # 2nd target missing -> 1st target MUST NOT be killed!
        rc, _, _ = self._run_cli(["kill", "kore-main", "does-not-exist"])
        self.assertEqual(rc, EXIT_NOT_FOUND)
        stops = [r for r in self.state.requests if r["path"] == "/api/kore/stop"]
        self.assertEqual(len(stops), 0)

        # --undoable holds PTY via /api/kore/undo-close (canonical action="close" + undoable_for_secs + confirm)
        rc_u, out_u, _ = self._run_cli(["kill", "--undoable", "90", "--json", "kore-main"])
        self.assertEqual(rc_u, EXIT_OK)
        parsed = json.loads(out_u)
        self.assertTrue(parsed["killed"][0]["undoable"])
        holds = [r for r in self.state.requests if r["path"] == "/api/kore/undo-close"]
        self.assertEqual(holds[-1]["body"]["action"], "close")
        self.assertEqual(holds[-1]["body"]["undoable_for_secs"], 90)
        self.assertEqual(holds[-1]["body"]["confirm"], "undo-close:10.0.0.1:kore-main")
        stops_after = [r for r in self.state.requests if r["path"] == "/api/kore/stop"]
        self.assertEqual(len(stops_after), 0)

        # --undoable without SECS defaults to 60 and does NOT swallow target name as int!
        rc_u2, out_u2, _ = self._run_cli(["kill", "--undoable", "kore-main", "--json"])
        self.assertEqual(rc_u2, EXIT_OK)
        self.assertTrue(json.loads(out_u2)["killed"][0]["undoable"])
        holds2 = [r for r in self.state.requests if r["path"] == "/api/kore/undo-close"]
        self.assertEqual(holds2[-1]["body"]["undoable_for_secs"], 60)

        # session undo-close restore sends both undo_id and id
        rc_ur, _, _ = self._run_cli(["session", "undo-close", "restore", "undo-99", "--json"])
        self.assertEqual(rc_ur, EXIT_OK)
        restores = [r for r in self.state.requests if r["path"] == "/api/kore/undo-close"]
        self.assertEqual(restores[-1]["body"]["action"], "restore")
        self.assertEqual(restores[-1]["body"]["undo_id"], "undo-99")

    def test_bug1_new_run_split_window_flag_parsing(self) -> None:
        # Repro: `kore new e2e-pty --runtime native-pty --json` MUST NOT swallow flags into command!
        self.state.requests.clear()
        rc, out, err = self._run_cli(["new", "e2e-pty", "--runtime", "native-pty", "--json"])
        self.assertEqual(rc, EXIT_OK, err)
        data = json.loads(out)
        self.assertTrue(data["ok"])
        self.assertEqual(data["name"], "kore-e2e-pty")
        self.assertEqual(data["runtime"], "native-pty")
        self.assertEqual(data["command"], "")
        start_req = [r for r in self.state.requests if r["path"] == "/api/kore/start"][-1]
        self.assertEqual(start_req["body"]["runtime"], "native-pty")
        self.assertNotIn("command", start_req["body"])
        self.assertTrue(start_req["body"]["wait_ready"])

        # Options before `--` parsed anywhere; ONLY tokens after `--` become CMD
        self.state.requests.clear()
        rc2, out2, err2 = self._run_cli([
            "new", "--runtime", "tmux", "e2e-tmux", "--window", "dev", "--json",
            "--", "sh", "-c", "echo hi --runtime native-pty --json",
        ])
        self.assertEqual(rc2, EXIT_OK, err2)
        d2 = json.loads(out2)
        self.assertEqual(d2["runtime"], "tmux")
        self.assertEqual(d2["name"], "kore-e2e-tmux")
        self.assertEqual(d2["command"], "sh -c 'echo hi --runtime native-pty --json'")
        start_req2 = [r for r in self.state.requests if r["path"] == "/api/kore/start"][-1]
        self.assertEqual(start_req2["body"]["window"], "dev")
        self.assertEqual(start_req2["body"]["runtime"], "tmux")

        # Extra positional args before `--` are rejected as usage error (not silently treated as CMD)
        rc3, out3, _ = self._run_cli(["new", "foo", "bar", "--json"])
        self.assertEqual(rc3, EXIT_USAGE)
        self.assertEqual(out3, "")

        # `kore window new` parses options before `--` cleanly
        self.state.requests.clear()
        rc4, _, err4 = self._run_cli(["window", "new", "BuildWin", "--focus=false", "--json", "--", "--bogus-flag"])
        self.assertEqual(rc4, EXIT_OK, err4)
        wops = [r for r in self.state.requests if r["path"] == "/api/kore/layout/op"]
        self.assertEqual(wops[-1]["body"]["op"], "window.new")
        self.assertEqual(wops[-1]["body"]["label"], "BuildWin")
        self.assertFalse(wops[-1]["body"]["focus"])

    def test_bug2_and_bug4_async_start_poll_real_ids_and_run_wait_exit7(self) -> None:
        # 1) Async start job (202 running -> job poll -> done) returns REAL minted session_id & block_id
        self.state.async_start_mode = True
        self.state.jobs.clear()
        self.state.requests.clear()
        try:
            rc_n, out_n, err_n = self._run_cli(["new", "async-pty", "--runtime", "native-pty", "--json"])
            self.assertEqual(rc_n, EXIT_OK, err_n)
            dn = json.loads(out_n)
            self.assertEqual(dn["session_id"], "session:a1b2c3d4e5f60718293a")
            self.assertEqual(dn["block_id"], "block:9a8b7c6d5e4f30211223")
            job_polls = [r for r in self.state.requests if r["path"] == "/api/kore/job"]
            self.assertGreaterEqual(len(job_polls), 2)

            # 2) `kore run --wait --json -- sh -c 'echo E2E_RUN_OK; sleep 0.6; exit 7'`
            # emits creation JSON with real block_id/session_id AND returns exact child exit code 7!
            self.state.wait_status_polls = 0
            self.state.wait_alive = False
            self.state.wait_alive_polls_before_exit = 2
            self.state.wait_exit_code = 7
            self.state.requests.clear()
            rc_r, out_r, err_r = self._run_cli([
                "run", "--wait", "--json", "--", "sh", "-c", "echo E2E_RUN_OK; sleep 0.6; exit 7",
            ])
            self.assertEqual(rc_r, 7, err_r)
            dr = json.loads(out_r.strip())
            self.assertTrue(dr["ok"])
            self.assertEqual(dr["session_id"], "session:a1b2c3d4e5f60718293a")
            self.assertEqual(dr["block_id"], "block:9a8b7c6d5e4f30211223")
            status_reqs = [r for r in self.state.requests if r["path"] == "/api/kore/status"]
            self.assertGreaterEqual(len(status_reqs), 3)
            self.assertEqual(status_reqs[-1]["query"].get("fresh"), ["1"])
        finally:
            self.state.async_start_mode = False
            self.state.wait_alive_polls_before_exit = 0

    # ----------------------------------------------------------------- 5. Layout Commands

    def test_layout_commands(self) -> None:
        rc, _, _ = self._run_cli(["focus", "right", "--wrap", "--json"])
        self.assertEqual(rc, EXIT_OK)
        rc, _, _ = self._run_cli(["focus", "2", "--json"])
        self.assertEqual(rc, EXIT_OK)
        rc, _, _ = self._run_cli(["zoom", "--on", "--json"])
        self.assertEqual(rc, EXIT_OK)
        rc, _, _ = self._run_cli(["move", "kore-main", "below", "kore-train", "--ratio", "40", "--json"])
        self.assertEqual(rc, EXIT_OK)
        rc, _, _ = self._run_cli(["swap", "kore-main", "kore-train", "--json"])
        self.assertEqual(rc, EXIT_OK)
        rc, _, _ = self._run_cli(["resize", "right", "10", "--json"])
        self.assertEqual(rc, EXIT_OK)
        rc, _, _ = self._run_cli(["resize", "-b", "block:aaaa1111bbbb2222cccc", "--cols", "120", "--rows", "40", "--json"])
        self.assertEqual(rc, EXIT_OK)

        ops = [r["body"]["op"] for r in self.state.requests if r["path"] == "/api/kore/layout/op"]
        self.assertEqual(ops, ["focus", "window.focus", "zoom", "move", "swap", "resize"])
        resizes = [r["body"] for r in self.state.requests if r["path"] == "/api/kore/resize"]
        self.assertEqual((resizes[-1]["cols"], resizes[-1]["rows"]), (120, 40))

    # ----------------------------------------------------------------- 6. Resources & Legacy client Routing

    def test_resources_session_window_block_client(self) -> None:
        # session inspect / rename / undo-close
        rc, out, _ = self._run_cli(["session", "inspect", "kore-main", "--json"])
        self.assertEqual(rc, EXIT_OK)
        self.assertEqual(json.loads(out)["active_workspace_id"], "ws-1")

        rc, _, _ = self._run_cli(["session", "rename", "kore-main", "fix-login", "--json"])
        self.assertEqual(rc, EXIT_OK)

        rc, out_uc, _ = self._run_cli(["session", "undo-close", "ls", "--json"])
        self.assertEqual(rc, EXIT_OK)
        self.assertEqual(len(json.loads(out_uc)["entries"]), 1)

        # window ls / new / focus / rename / close
        rc, out_w, _ = self._run_cli(["window", "ls", "--json"])
        self.assertEqual(rc, EXIT_OK)
        self.assertEqual(len(json.loads(out_w)["windows"]), 2)

        rc, _, _ = self._run_cli(["window", "new", "Docs", "--json"])
        self.assertEqual(rc, EXIT_OK)

        # block ls / types / call
        rc, out_bt, _ = self._run_cli(["block", "types", "--json"])
        self.assertEqual(rc, EXIT_OK)
        self.assertIn("terminal", [t["type"] for t in json.loads(out_bt)["types"]])

        rc, out_bc, _ = self._run_cli(["block", "call", "-b", "block:aaaa1111bbbb2222cccc", "clear", "{}"])
        self.assertEqual(rc, EXIT_OK)
        self.assertEqual(json.loads(out_bc)["action"], "terminal.clear")

        # client ls / inspect (resource subcommand)
        rc, out_cl, _ = self._run_cli(["client", "ls", "--json"])
        self.assertEqual(rc, EXIT_OK)
        self.assertEqual(json.loads(out_cl)["clients"][0]["label"], "chrome-main")

        # Legacy worker-node join routing: `kore client --server ... --token ...` MUST still route to cli._client!
        with mock.patch.object(cli_mod, "_client", return_value=0) as m_legacy_client:
            rc_leg, _, _ = self._run_cli(["client", "--server", "10.0.0.7:8198", "--token", "secret", "--foreground"])
        self.assertEqual(rc_leg, EXIT_OK)
        m_legacy_client.assert_called_once_with(["--server", "10.0.0.7:8198", "--token", "secret", "--foreground"])

    # ----------------------------------------------------------------- 7. Automation: live WS events, wait --state, api, actions, do, prompt

    def test_live_ws_events_and_wait_state(self) -> None:
        rc, out, _ = self._run_cli(["events", "--follow", "--max-events", "2", "--json"])
        self.assertEqual(rc, EXIT_OK)
        lines = [json.loads(ln) for ln in out.strip().splitlines()]
        self.assertEqual(len(lines), 2)
        self.assertEqual(lines[0]["t"], "activity_update")
        self.assertEqual(lines[1]["t"], "layout_sync")

        # wait --state idle
        self.state.wait_status_polls = 0
        self.state.wait_alive = True
        self.state.activity_state_after_polls = "idle"
        rc_w, out_w, _ = self._run_cli(["wait", "kore-main", "--state", "idle", "--for", "5s", "--json"])
        self.state.wait_alive = False
        self.assertEqual(rc_w, EXIT_OK)
        self.assertEqual(json.loads(out_w)["state"], "idle")

        # actions & do with typed KEY=VALUE
        rc_a, out_a, _ = self._run_cli(["actions", "--json"])
        self.assertEqual(rc_a, EXIT_OK)
        self.assertIn("server_actions", json.loads(out_a))

        rc_d, out_d, _ = self._run_cli(["-C", "cli_abcdef123456", "do", "pane.split", "direction=right", "ratio=35", "--json"])
        self.assertEqual(rc_d, EXIT_OK)
        ddata = json.loads(out_d)
        self.assertEqual(ddata["performed_by"], "cli_abcdef123456")
        self.assertEqual(ddata["args"], {"direction": "right", "ratio": 35})

        # prompt pick
        rc_p, out_p, _ = self._run_cli(["prompt", "pick", "--title", "Deploy?", "--option", "opt1:Staging", "--option", "opt2:Prod", "--json"])
        self.assertEqual(rc_p, EXIT_OK)
        self.assertEqual(json.loads(out_p)["value"], "opt1")

    # ----------------------------------------------------------------- 8. Cluster: status --cluster --gpu, hosts, forward, cp -r

    def test_status_cluster_gpu_and_hosts(self) -> None:
        rc, out, _ = self._run_cli(["status", "--cluster", "--gpu"])
        self.assertEqual(rc, EXIT_OK)
        self.assertIn("gpu-02", out)
        self.assertIn("NVIDIA H100", out)
        self.assertIn("92%", out)

        rc_h, out_h, _ = self._run_cli(["hosts", "list", "--json"])
        self.assertEqual(rc_h, EXIT_OK)
        self.assertEqual(len(json.loads(out_h)["hosts"]), 3)

        rc_hc, out_hc, _ = self._run_cli(["hosts", "check", "--json"])
        self.assertEqual(rc_hc, EXIT_OK)
        self.assertEqual(json.loads(out_hc)["results"][0]["status"], "reachable")

        rc_ha, _, _ = self._run_cli(["hosts", "add", "devbox", "ssh://devbox", "--json"])
        self.assertEqual(rc_ha, EXIT_OK)

    def test_forward_auto_port_and_cp_recursive_tar(self) -> None:
        # forward open <BLOCK> auto-discovers port 5173 from /api/kore/ports!
        rc, out, _ = self._run_cli(["forward", "open", "kore-main", "--url-only", "--json"])
        self.assertEqual(rc, EXIT_OK)
        fdata = json.loads(out)
        self.assertEqual(fdata["target_port"], 5173)
        self.assertEqual(fdata["url"], "http://127.0.0.1:18080")

        # forward new -L & ls
        rc_fn, _, _ = self._run_cli(["forward", "new", "-L", "8080:127.0.0.1:8080", "--json"])
        self.assertEqual(rc_fn, EXIT_OK)
        rc_fl, out_fl, _ = self._run_cli(["forward", "ls", "--json"])
        self.assertEqual(rc_fl, EXIT_OK)
        self.assertEqual(len(json.loads(out_fl)["tunnels"]), 1)

        # cp -r upload using -S gpu-02 and `:dest` shorthand!
        src_dir = os.path.join(self.td.name, "upload_dir")
        os.makedirs(src_dir, exist_ok=True)
        with open(os.path.join(src_dir, "a.txt"), "wb") as fh:
            fh.write(b"hello-tar")
        rc_cu, out_cu, _ = self._run_cli(["-S", "gpu-02", "cp", "-r", src_dir, ":/remote/dst", "--json"])
        self.assertEqual(rc_cu, EXIT_OK)
        self.assertTrue(json.loads(out_cu)["ok"])
        self.assertEqual(self.state.tar_uploads[-1][0], "10.0.0.2")
        self.assertEqual(self.state.tar_uploads[-1][1], "/remote/dst")

        # cp -r download from host alias `gpu-02:/remote/pkg`
        dl_dir = os.path.join(self.td.name, "dl_dir")
        rc_cd, out_cd, _ = self._run_cli(["cp", "-r", "gpu-02:/remote/pkg", dl_dir, "--json"])
        self.assertEqual(rc_cd, EXIT_OK)
        self.assertEqual(json.loads(out_cd)["entries"], 1)
        with open(os.path.join(dl_dir, "pkg", "sub.txt"), "rb") as fh:
            self.assertEqual(fh.read(), b"tar-download-ok\n")

    # ----------------------------------------------------------------- 9. terminfo, config check, completion, __internal

    def test_terminfo_config_check_completion_and_internal(self) -> None:
        rc_ts, out_ts, _ = self._run_cli(["terminfo", "show"])
        self.assertEqual(rc_ts, EXIT_OK)
        self.assertIn("xterm-kore", out_ts)

        rc_tst, out_tst, _ = self._run_cli(["terminfo", "status", "--json"])
        self.assertEqual(rc_tst, EXIT_OK)
        self.assertIn("effective_term", json.loads(out_tst))

        # config check with valid JSONC file
        cfg_file = os.path.join(self.td.name, "config.jsonc")
        with open(cfg_file, "w", encoding="utf-8") as fh:
            fh.write("// comment\n{\"theme\": \"dark\",}\n")
        rc_cc, out_cc, _ = self._run_cli(["config", "check", cfg_file, "--json"])
        self.assertEqual(rc_cc, EXIT_OK)
        cc_data = json.loads(out_cc)
        self.assertTrue(cc_data["ok"])
        self.assertEqual(cc_data["keys"], ["theme"])

        # config check with broken JSONC -> exit 1
        bad_cfg = os.path.join(self.td.name, "bad.jsonc")
        with open(bad_cfg, "w", encoding="utf-8") as fh:
            fh.write("{not valid json")
        rc_cb, out_cb, _ = self._run_cli(["config", "check", bad_cfg, "--json"])
        self.assertEqual(rc_cb, EXIT_ERR)
        self.assertFalse(json.loads(out_cb)["ok"])

        # completion bash / zsh / fish
        for sh, marker in (("bash", "_kore_completions"), ("zsh", "#compdef kore"), ("fish", "complete -c kore")):
            rc_c, out_c, _ = self._run_cli(["completion", sh])
            self.assertEqual(rc_c, EXIT_OK)
            self.assertIn(marker, out_c)

        # __internal shell-init & session-start (zero noise outside Kore)
        rc_si, out_si, _ = self._run_cli(["__internal", "shell-init", "bash"])
        self.assertEqual(rc_si, EXIT_OK)
        self.assertIn("133;A", out_si)

        rc_ss, out_ss, _ = self._run_cli(["__internal", "session-start"])
        self.assertEqual(rc_ss, EXIT_OK)
        self.assertEqual(out_ss, "")

        # skill show / status / install --dry-run / uninstall --dry-run
        rc_sk0, out_sk0, _ = self._run_cli(["skill", "show"])
        self.assertEqual(rc_sk0, EXIT_OK)
        self.assertIn("kore", out_sk0.lower())

        rc_sk1, out_sk1, _ = self._run_cli(["skill", "status", "--json"])
        self.assertEqual(rc_sk1, EXIT_OK)
        self.assertTrue(json.loads(out_sk1)["ok"])

        rc_sk2, out_sk2, _ = self._run_cli(["skill", "install", "--dry-run", "--json"])
        self.assertEqual(rc_sk2, EXIT_OK)
        self.assertTrue(json.loads(out_sk2)["ok"])

        rc_sk3, out_sk3, _ = self._run_cli(["skill", "uninstall", "--dry-run", "--json"])
        self.assertEqual(rc_sk3, EXIT_OK)
        self.assertTrue(json.loads(out_sk3)["ok"])

    def test_runfile_token_file_single_source_of_truth(self) -> None:
        from kore import cli_runtime as rt  # noqa: PLC0415

        with tempfile.TemporaryDirectory() as td:
            home_dir = os.path.join(td, "fake_home")
            state_dir = os.path.join(home_dir, ".kore")
            server_dir = os.path.join(td, "live_server_state")
            run_dir = os.path.join(td, "runtime")
            os.makedirs(state_dir, exist_ok=True)
            os.makedirs(server_dir, exist_ok=True)
            os.makedirs(run_dir, exist_ok=True)

            # Stale token in $HOME/.kore/wb.token vs live token in runfile's token_file=
            stale_tok_file = os.path.join(state_dir, "wb.token")
            live_tok_file = os.path.join(server_dir, "wb.token")
            with open(stale_tok_file, "w", encoding="utf-8") as fh:
                fh.write("stale-home-token\n")
            with open(live_tok_file, "w", encoding="utf-8") as fh:
                fh.write("live-server-token-xyz\n")

            host = rt._short_hostname()
            runfile_path = os.path.join(run_dir, f"server-{host}.run")

            env_patch = {
                "HOME": home_dir,
                "KORE_STATE_HOME": state_dir,
                "KORE_RUNTIME_DIR": run_dir,
                "WB_TOKEN_FILE": stale_tok_file,
                "KORE_WB_TOKEN": "",
            }
            with mock.patch.dict(os.environ, env_patch, clear=False), \
                 mock.patch.object(cli_mod, "RUNFILE", runfile_path), \
                 mock.patch.object(cli_mod, "OLD_RUNFILE", os.path.join(state_dir, f"server-{host}.run")), \
                 mock.patch.object(cli_mod, "STATE_HOME", state_dir), \
                 mock.patch.object(cli_mod, "_detect_node_ip", return_value="10.0.0.7"):
                # 1. _runfile_write records token_file=<abs_path>
                cli_mod._runfile_write("0.0.0.0", "8198", "kore-", token_file=live_tok_file)
                cfg = cli_mod._runfile_read()
                self.assertEqual(cfg.get("token_file"), os.path.abspath(live_tok_file))

                # 2. discover_wb_token() follows runfile's token_file= over $HOME/.kore/wb.token & WB_TOKEN_FILE
                self.assertEqual(rt.discover_wb_token(), "live-server-token-xyz")

                # 3. cli._active_wb_token_file() and cli._link() follow runfile's token_file=
                self.assertEqual(cli_mod._active_wb_token_file(cfg), os.path.abspath(live_tok_file))
                primary, local = cli_mod._link("8198")
                self.assertIn("token=live-server-token-xyz", primary)
                self.assertIn("token=live-server-token-xyz", local)
                self.assertNotIn("stale-home-token", primary)

                primary2, local2 = cli_mod._link("8198", cfg)
                self.assertEqual((primary, local), (primary2, local2))

                # 4. Explicit KORE_WB_TOKEN env still takes highest precedence in discover_wb_token()
                with mock.patch.dict(os.environ, {"KORE_WB_TOKEN": "explicit-env-tok"}, clear=False):
                    self.assertEqual(rt.discover_wb_token(), "explicit-env-tok")

                # 5. Missing/unreadable runfile token_file falls back cleanly to WB_TOKEN_FILE
                missing_tok = os.path.join(td, "does_not_exist.token")
                cli_mod._runfile_write("0.0.0.0", "8198", "kore-", token_file=missing_tok)
                self.assertEqual(rt.discover_wb_token(), "stale-home-token")
                primary3, _ = cli_mod._link("8198")
                self.assertIn("token=stale-home-token", primary3)

    # ----------------------------------------------------------------- 10. Harness P1-A / P1-B / P1-C regressions

    def test_new_run_split_binary_and_profile_flags(self) -> None:
        # 1. `kore new --binary agy --provider acp --runtime structured` forwards binary
        rc, out, err = self._run_cli([
            "new", "acp-one", "--provider", "acp", "--runtime", "structured", "--binary", "agy", "--json",
        ])
        self.assertEqual(rc, EXIT_OK, err)
        start_req = [r for r in self.state.requests if r["path"] == "/api/kore/start"][-1]
        self.assertEqual(start_req["body"]["provider"], "acp")
        self.assertEqual(start_req["body"]["runtime"], "structured")
        self.assertEqual(start_req["body"]["binary"], "agy")

        # 2. `kore new --profile ducx` (without --provider/--runtime) sends profile_id without clobbering provider/runtime
        rc2, out2, err2 = self._run_cli(["new", "ducx-one", "--profile", "ducx", "--json"])
        self.assertEqual(rc2, EXIT_OK, err2)
        start_req2 = [r for r in self.state.requests if r["path"] == "/api/kore/start"][-1]
        self.assertEqual(start_req2["body"]["profile_id"], "ducx")
        self.assertNotIn("provider", start_req2["body"])
        self.assertNotIn("runtime", start_req2["body"])

        # 3. `kore run --profile ducx --binary /opt/ducx --runtime tmux` forwards all three
        rc3, _, err3 = self._run_cli([
            "run", "--profile", "ducx", "--binary", "/opt/ducx", "--runtime", "tmux", "--json",
        ])
        self.assertEqual(rc3, EXIT_OK, err3)
        start_req3 = [r for r in self.state.requests if r["path"] == "/api/kore/start"][-1]
        self.assertEqual(start_req3["body"]["profile_id"], "ducx")
        self.assertEqual(start_req3["body"]["binary"], "/opt/ducx")
        self.assertEqual(start_req3["body"]["runtime"], "tmux")
        self.assertNotIn("provider", start_req3["body"])

        # 4. `kore split --profile claude --binary claude-beta` forwards profile_id & binary
        rc4, _, err4 = self._run_cli([
            "split", "--profile", "claude", "--binary", "claude-beta", "--json",
        ])
        self.assertEqual(rc4, EXIT_OK, err4)
        start_req4 = [r for r in self.state.requests if r["path"] == "/api/kore/start"][-1]
        self.assertEqual(start_req4["body"]["profile_id"], "claude")
        self.assertEqual(start_req4["body"]["binary"], "claude-beta")

    def test_await_start_ready_fails_with_exit_1_on_failed_or_timed_out_job(self) -> None:
        # 1. Async start job transitions to failed -> exit 1 with real error, NO layout op emitted
        self.state.async_start_mode = True
        self.state.async_start_done_after = 2
        self.state.async_start_final_state = "failed"
        self.state.async_start_error = "Codex RPC 'initialize' timed out after 45.0s"
        before_layout = len([r for r in self.state.requests if r["path"] == "/api/kore/layout/op"])
        rc_fail, out_fail, err_fail = self._run_cli([
            "new", "codex-fail", "--provider", "codex", "--runtime", "structured", "--json",
        ])
        self.assertEqual(rc_fail, EXIT_ERR, (out_fail, err_fail))
        self.assertIn("Codex RPC 'initialize' timed out after 45.0s", err_fail)
        self.assertEqual(out_fail.strip(), "")
        after_layout = len([r for r in self.state.requests if r["path"] == "/api/kore/layout/op"])
        self.assertEqual(before_layout, after_layout)

        # 2. Async start job stays running past deadline -> exit 1 (NEVER false rc=0!), NO layout op emitted
        self.state.async_start_mode = True
        self.state.async_start_done_after = 99999
        self.state.async_start_final_state = "done"
        self.state.async_start_error = ""
        rc_to, out_to, err_to = self._run_cli([
            "--timeout", "250ms", "new", "codex-hang", "--provider", "codex", "--runtime", "structured", "--json",
        ])
        self.assertEqual(rc_to, EXIT_ERR, (out_to, err_to))
        self.assertIn("timed out", err_to.lower())
        self.assertEqual(out_to.strip(), "")
        after_layout2 = len([r for r in self.state.requests if r["path"] == "/api/kore/layout/op"])
        self.assertEqual(before_layout, after_layout2)

    def test_apply_env_defaults_merges_lowercase_and_uppercase_no_proxy(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            env_before = {
                "NO_PROXY": "",
                "no_proxy": "*.baidu-int.com,internal.corp",
                "http_proxy": "http://proxy.example:8080",
                "https_proxy": "http://proxy.example:8080",
            }
            with mock.patch.dict(os.environ, env_before, clear=False), \
                 mock.patch.object(cli_mod, "RUNTIME_DIR", os.path.join(td, "rt")), \
                 mock.patch.object(cli_mod, "STATE_HOME", os.path.join(td, "state")):
                os.environ.pop("NO_PROXY", None)
                cli_mod._apply_env_defaults()
                upper_np = os.environ.get("NO_PROXY", "")
                lower_np = os.environ.get("no_proxy", "")
                self.assertEqual(upper_np, lower_np)
                parts = [p.strip() for p in upper_np.split(",") if p.strip()]
                self.assertIn("*.baidu-int.com", parts)
                self.assertIn("internal.corp", parts)
                self.assertIn("127.0.0.1", parts)
                self.assertIn("localhost", parts)
                self.assertIn("10.0.0.0/8", parts)


if __name__ == "__main__":
    unittest.main()
