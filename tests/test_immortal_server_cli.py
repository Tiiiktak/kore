"""Slice-3 tests: Immortal native-PTY server, bridge, node_runtime & CLI wiring.

Covers:
- `node_runtime.pty_list()` returns `daemon_reloading` (not empty `ok=True`) during reload markers
- `status == "dormant"` preservation across node_runtime / kore-bridge / koreops / server / CLI colors
- `kore daemon status` CLI output in an isolated KORE_RUNTIME_DIR
- `/api/kore/status` dormant projection, `POST /api/kore/wake`, `POST /api/kore/daemon/reload`
"""
from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import math
import os
import subprocess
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


def _load_bridge():
    path = os.path.join(_SRC, "kore", "kore-bridge.py")
    spec = importlib.util.spec_from_file_location("test_s3_kore_bridge", path)
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class TestDormantAndReloadPropagation(unittest.TestCase):
    def setUp(self) -> None:
        self._td = tempfile.TemporaryDirectory()
        self.rt = os.path.join(self._td.name, "runtime")
        self.state = os.path.join(self._td.name, "state")
        os.makedirs(os.path.join(self.rt, "pty"), mode=0o700, exist_ok=True)
        os.makedirs(self.state, mode=0o700, exist_ok=True)
        self._env_patch = mock.patch.dict(
            os.environ,
            {
                "KORE_RUNTIME_DIR": self.rt,
                "KORE_STATE_HOME": self.state,
            },
        )
        self._env_patch.start()

    def tearDown(self) -> None:
        self._env_patch.stop()
        self._td.cleanup()

    # ---- node_runtime reload marker ------------------------------------------------

    def test_pty_list_daemon_reloading_marker_and_stale_marker(self) -> None:
        from kore import node_runtime as nr

        marker = os.path.join(self.rt, "pty", "daemon.reloading")
        with open(marker, "w", encoding="utf-8") as fh:
            fh.write("t")
        res = nr.pty_list()
        self.assertFalse(res["ok"])
        self.assertEqual(res.get("error"), "daemon_reloading")
        self.assertEqual(res.get("sessions"), [])

        # Stale reload marker (> 15s) must not poison the roster.
        old = time.time() - 60.0
        os.utime(marker, (old, old))
        res2 = nr.pty_list()
        self.assertTrue(res2["ok"])
        self.assertEqual(res2["sessions"], [])

    def test_pty_list_daemon_alive_lock_without_socket_reports_reloading(self) -> None:
        from kore import node_runtime as nr

        try:
            from kore.backends import native_pty as npty
        except Exception:  # pragma: no cover
            self.skipTest("native_pty unavailable")
        if not hasattr(npty, "_probe_existing_daemon"):
            self.skipTest("probe helper not present")
        with mock.patch.object(npty, "_probe_existing_daemon", return_value=(True, 4242, "flock")):
            res = nr.pty_list()
        self.assertFalse(res["ok"])
        self.assertEqual(res.get("error"), "daemon_reloading")

    # ---- node_runtime list_all_extra_sessions dormant passthrough -------------------

    def test_list_all_extra_sessions_preserves_dormant_and_metadata(self) -> None:
        from kore import node_runtime as nr

        dormant_row = {
            "name": "claude-dorm1",
            "status": "dormant",
            "dormant": True,
            "provider": "claude",
            "detected_provider": "claude",
            "bound_session_id": "sid-abc-123",
            "bound_transcript_path": "/tmp/u/.claude/projects/x/sid-abc-123.jsonl",
            "first_prompt": "refactor the scheduler",
            "generated_title": "Refactor the scheduler",
            "title_source": "first_prompt",
            "fg_process": "claude",
            "cwd": "/work/proj",
            "live_cwd": "/work/proj",
            "role": "worker",
            "title": "Refactor the scheduler",
        }
        stale_binder = {
            "native_pty": {
                "claude-dorm1": {
                    "session": "claude-dorm1",
                    "detected_provider": "shell",
                    "provider": "shell",
                    "fg_process": "bash",
                    "live_cwd": "/work/proj",
                    "bound_session_id": "",
                    "bound_transcript_path": "",
                    "first_prompt": "",
                    "generated_title": "",
                    "title_source": "cwd",
                    "state": "idle",
                }
            }
        }
        with mock.patch.object(nr, "pty_list", return_value={"ok": True, "sessions": [dormant_row]}), \
             mock.patch.object(nr, "list_bound_terminals", return_value=stale_binder):
            res = nr.list_all_extra_sessions({})
        self.assertTrue(res["ok"])
        self.assertEqual(len(res["native_pty"]), 1)
        row = res["native_pty"][0]
        self.assertEqual(row["status"], "dormant")
        self.assertTrue(row["dormant"])
        self.assertEqual(row["state"], "dormant")
        self.assertFalse(row["alive"])
        # Persisted daemon checkpoint metadata must beat stale binder defaults.
        self.assertEqual(row["provider"], "claude")
        self.assertEqual(row["detected_provider"], "claude")
        self.assertEqual(row["bound_session_id"], "sid-abc-123")
        self.assertEqual(row["bound_transcript_path"], "/tmp/u/.claude/projects/x/sid-abc-123.jsonl")
        self.assertEqual(row["first_prompt"], "refactor the scheduler")
        self.assertEqual(row["generated_title"], "Refactor the scheduler")
        self.assertEqual(row["title_source"], "first_prompt")
        self.assertEqual(row["fg_process"], "claude")
        self.assertEqual(row["cwd"], "/work/proj")

    # ---- kore-bridge dormant preservation -----------------------------------------

    def test_kore_bridge_list_read_status_preserve_dormant(self) -> None:
        bridge = _load_bridge()
        fake_extra = {
            "ok": True,
            "structured": [],
            "native_pty": [
                {
                    "name": "kore-dorm1",
                    "status": "dormant",
                    "dormant": True,
                    "alive": False,
                    "provider": "claude",
                    "detected_provider": "claude",
                    "fg_process": "claude",
                    "cwd": "/work/proj",
                    "live_cwd": "/work/proj",
                    "bound_session_id": "sid-abc-123",
                    "bound_transcript_path": "/tmp/sid-abc-123.jsonl",
                    "first_prompt": "refactor the scheduler",
                    "generated_title": "Refactor the scheduler",
                    "title_source": "first_prompt",
                }
            ],
        }
        calls: list[str] = []

        def _rt_call(ip, op, params=None, timeout=10):
            calls.append(op)
            return fake_extra

        with mock.patch.object(bridge, "sh", return_value={"stdout": "NONE\n", "stderr": "", "rc": 0}), \
             mock.patch.object(bridge, "node_runtime_call", side_effect=_rt_call), \
             mock.patch.object(bridge, "load_registry", return_value={}), \
             mock.patch.object(bridge, "job_map", return_value={"127.0.0.1": {"job_name": "", "gpus": 0}}):
            listed = bridge.kore_list(node_ip="127.0.0.1", with_summary=True)
        self.assertTrue(listed["ok"])
        self.assertEqual(listed["session_count"], 1)
        row = listed["sessions"][0]
        self.assertEqual(row["state"], "dormant")
        self.assertTrue(row["dormant"])
        self.assertEqual(row["status"], "dormant")
        self.assertFalse(row["alive"])
        self.assertEqual(row["detected_provider"], "claude")
        self.assertEqual(row["bound_session_id"], "sid-abc-123")
        self.assertEqual(row["bound_transcript_path"], "/tmp/sid-abc-123.jsonl")
        self.assertEqual(row["first_prompt"], "refactor the scheduler")
        self.assertEqual(row["generated_title"], "Refactor the scheduler")
        # Dormant rows must not trigger live pty_read summary probing.
        self.assertNotIn("pty_read", calls)

        # kore_read
        class _Router:
            def read_pty(self, *a, **kw):
                return {"ok": True, "status": "dormant", "text": "last frame"}

        with mock.patch.object(bridge, "_load_router", return_value=_Router()):
            rd = bridge.kore_read("127.0.0.1", "kore-dorm1")
        self.assertTrue(rd["ok"])
        self.assertEqual(rd["state"], "dormant")

        # kore_status
        with mock.patch.object(bridge, "has_session", return_value=False), \
             mock.patch.object(bridge, "node_runtime_call", side_effect=_rt_call):
            st = bridge.kore_status("127.0.0.1", "kore-dorm1")
        self.assertTrue(st["ok"])
        self.assertEqual(st["state"], "dormant")
        self.assertTrue(st["dormant"])
        self.assertFalse(st["alive"])
        self.assertEqual(st["runtime"], "native-pty")
        self.assertEqual(st["bound_session_id"], "sid-abc-123")

    # ---- koreops dormant state + wake routing -------------------------------------

    def test_koreops_term_read_dormant_state(self) -> None:
        from kore import koreops

        class _Br:
            def validate_ip(self, ip):
                return ip

            def norm_name(self, name):
                return name

        with mock.patch.object(koreops, "policy", return_value={"term_max_bytes": 65536}), \
             mock.patch("kore.backends.router.default_router") as router_mock:
            router_mock.read_pty.return_value = {
                "ok": True, "status": "dormant", "text": "hello", "cols": 120, "rows": 36,
            }
            res = koreops._term_read(_Br(), "10.0.0.1", "kore-dorm1", 20, False)
        self.assertTrue(res["ok"])
        self.assertEqual(res["state"], "dormant")

    def test_koreops_wake_session_local_and_remote(self) -> None:
        from kore import koreops

        calls: list[tuple] = []

        class _FakeClient:
            def __init__(self, **kw):
                pass

            def wake(self, name, **kw):
                calls.append(("local_wake", name, kw))
                return {"ok": True, "session": name, "pid": 777, "resumed": True}

        class _LocalBr:
            def _local_node_ip(self):
                return "10.0.0.1"

            def node_runtime_call(self, *a, **kw):
                calls.append(("remote", a, kw))
                return {"ok": True, "session": a[2].get("session"), "pid": 888}

        with mock.patch.object(koreops, "bridge", return_value=_LocalBr()), \
             mock.patch.object(koreops, "alive_ips", return_value=["10.0.0.1", "10.0.0.2"]), \
             mock.patch.object(koreops, "_audit"), \
             mock.patch("kore.backends.native_pty.NativePtyClient", _FakeClient):
            local_res = koreops.wake_session("10.0.0.1", "kore-dorm1")
            remote_res = koreops.wake_session("10.0.0.2", "kore-dorm2")
            cmd_list = ["bash", "-lc", "echo hi"]
            local_res_cmd = koreops.wake_session("10.0.0.1", "kore-dorm3", command=cmd_list)
        self.assertTrue(local_res["ok"])
        self.assertEqual(local_res["pid"], 777)
        self.assertTrue(remote_res["ok"])
        self.assertEqual(remote_res["pid"], 888)
        self.assertTrue(local_res_cmd["ok"])
        self.assertEqual(calls[0][0], "local_wake")
        self.assertEqual(calls[0][1], "kore-dorm1")
        self.assertEqual(calls[1][0], "remote")
        self.assertEqual(calls[1][1][1], "pty_wake")
        self.assertEqual(calls[2][0], "local_wake")
        self.assertEqual(calls[2][2]["command"], cmd_list)

    # ---- CLI state colors ----------------------------------------------------------

    def test_cli_dormant_state_color_is_cyan_not_red(self) -> None:
        from kore import cli_runtime
        from kore.cli_cmds import cluster, common

        cyan = cli_runtime.colorize_state("dormant", True)
        self.assertEqual(cyan, "\x1b[36mdormant\x1b[0m")
        self.assertNotIn("\x1b[31m", cyan)
        self.assertEqual(common._FallbackStyle(enabled=True).state("dormant"), "\x1b[36mdormant\x1b[0m")
        self.assertEqual(cluster._FallbackStyle(enabled=True).state("dormant"), "\x1b[36mdormant\x1b[0m")

    # ---- kore daemon status CLI ----------------------------------------------------

    def test_kore_daemon_status_isolated(self) -> None:
        from kore import cli as cli_mod

        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = cli_mod.main(["daemon", "status"])
        out = buf.getvalue()
        self.assertIn(rc, (0, 1))
        self.assertIn("PtyDaemon:", out)
        self.assertIn("kore-pty-shim:", out)
        self.assertIn("vt_store=", out)
        self.assertIn("libghostty-vt=", out)
        self.assertIn("sessions=", out)

        jbuf = io.StringIO()
        with contextlib.redirect_stdout(jbuf):
            rc_j = cli_mod.main(["daemon", "status", "--json"])
        payload = json.loads(jbuf.getvalue())
        self.assertIn(rc_j, (0, 1))
        self.assertTrue(payload["ok"])
        self.assertIn("running", payload)
        self.assertIn("sessions_active", payload)
        self.assertIn("sessions_dormant", payload)
        self.assertIn("shim_mode", payload)
        self.assertIn("libghostty_vt", payload)
        self.assertIn("vt_store_checkpoints", payload)
        self.assertEqual(payload["runtime_dir"], os.path.join(self.rt, "pty"))

    def test_kore_doctor_and_status_surface_native_pty_health(self) -> None:
        env = dict(os.environ)
        env["PYTHONPATH"] = _SRC + (os.pathsep + env["PYTHONPATH"] if env.get("PYTHONPATH") else "")
        env["KORE_RUNTIME_DIR"] = self.rt
        env["KORE_STATE_HOME"] = self.state
        env["HOME"] = self._td.name
        doctor = subprocess.run(
            [sys.executable, "-m", "kore", "doctor"],
            capture_output=True, text=True, timeout=30, env=env,
        )
        self.assertIn("PtyDaemon", doctor.stdout)
        self.assertIn("kore-pty-shim", doctor.stdout)
        self.assertIn("vt_store", doctor.stdout)
        self.assertIn("libghostty-vt", doctor.stdout)
        status = subprocess.run(
            [sys.executable, "-m", "kore", "status"],
            capture_output=True, text=True, timeout=30, env=env,
        )
        self.assertIn("PtyDaemon:", status.stdout)

    # ---- server.py: /api/kore/status, /api/kore/wake, /api/kore/daemon/reload -------

    def test_server_status_wake_reload_endpoints(self) -> None:
        from kore.workbench import server as wb_server
        import http.client

        td = tempfile.TemporaryDirectory()
        orig_env = {
            k: os.environ.get(k)
            for k in (
                "KORE_EVENTS_DB", "KORE_EVENTS_DB_BACKUP", "WB_TOKEN_FILE",
                "KORE_STATE_HOME", "KORE_RUNTIME_DIR", "KORE_AGENTS_FILE",
                "KORE_HOSTS_FILE", "KORE_REGISTRY", "KORE_SERVER_URL",
                "KORE_WB_TOKEN", "KORE_AGENT_TOKEN",
            )
        }
        os.environ["KORE_STATE_HOME"] = os.path.join(td.name, "state")
        os.environ["KORE_RUNTIME_DIR"] = os.path.join(td.name, "runtime")
        os.environ["KORE_AGENTS_FILE"] = os.path.join(td.name, "runtime", "agents.json")
        os.environ["KORE_HOSTS_FILE"] = os.path.join(td.name, "state", "hosts.json")
        os.environ["KORE_REGISTRY"] = os.path.join(td.name, "runtime", "registry.json")
        os.environ["KORE_EVENTS_DB"] = os.path.join(td.name, "events.db")
        os.environ["KORE_EVENTS_DB_BACKUP"] = "0"
        os.environ["WB_TOKEN_FILE"] = os.path.join(td.name, ".token")
        os.environ["KORE_AGENT_TOKEN"] = "agent-secret-domain-token"
        os.makedirs(os.path.join(td.name, "runtime", "pty"), mode=0o700, exist_ok=True)
        httpd = None
        orig_agents = wb_server.KORE_AGENTS_FILE
        try:
            wb_server.KORE_AGENTS_FILE = os.environ["KORE_AGENTS_FILE"]
            wb_server.KORE_AGENT_TOKEN = "agent-secret-domain-token"
            httpd = wb_server.Server(("127.0.0.1", 0), wb_server.Handler)
            port = httpd.server_address[1]
            th = threading.Thread(target=httpd.serve_forever, daemon=True)
            th.start()
            os.environ["KORE_SERVER_URL"] = f"http://127.0.0.1:{port}"
            os.environ["KORE_WB_TOKEN"] = wb_server.TOKEN

            def _req(method, path, body=None, auth=True):
                conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
                hdrs = {}
                if auth:
                    hdrs["Authorization"] = f"Bearer {wb_server.TOKEN}"
                raw = None
                if body is not None:
                    raw = json.dumps(body).encode("utf-8")
                    hdrs["Content-Type"] = "application/json"
                conn.request(method, path, body=raw, headers=hdrs)
                resp = conn.getresponse()
                data = resp.read()
                conn.close()
                return resp.status, json.loads(data.decode("utf-8"))

            local_ip = str(wb_server.state_mod.bridge()._local_node_ip() or "127.0.0.1")

            # GET /api/kore/status dormant projection
            dormant_info = {
                "name": "kore-dorm1", "status": "dormant", "dormant": True,
                "provider": "claude", "detected_provider": "claude",
                "bound_session_id": "sid-abc-123", "cwd": "/work/proj",
                "first_prompt": "refactor", "generated_title": "Refactor",
                "entity_id": "ent-1", "block_id": "blk-1",
            }
            with mock.patch.object(wb_server, "_local_pty_session_info", return_value=dormant_info), \
                 mock.patch.object(wb_server.koreops, "read_verb", return_value={
                     "ok": True, "name": "kore-dorm1", "state": "idle", "output": "",
                 }):
                code, res = _req(
                    "GET",
                    f"/api/kore/status?node_ip={local_ip}&name=kore-dorm1",
                )
            self.assertEqual(code, 200)
            self.assertFalse(res["alive"])
            self.assertTrue(res["dormant"])
            self.assertEqual(res["state"], "dormant")
            self.assertNotEqual(res["state"], "exited")
            self.assertEqual(res["bound_session_id"], "sid-abc-123")

            # POST /api/kore/wake — auth gated + success path
            code_u, _ = _req("POST", "/api/kore/wake", {"name": "kore-dorm1"}, auth=False)
            self.assertEqual(code_u, 401)
            with mock.patch.object(wb_server.koreops, "wake_session", return_value={
                "ok": True, "session": "kore-dorm1", "pid": 4321, "resumed": True,
            }) as wake_mock, \
                 mock.patch.object(wb_server, "_trigger_roster_broadcast"):
                code_w, res_w = _req("POST", "/api/kore/wake", {"name": "kore-dorm1"})
            self.assertEqual(code_w, 200)
            self.assertTrue(res_w["ok"])
            self.assertEqual(res_w["pid"], 4321)
            wake_mock.assert_called_once()
            self.assertEqual(wake_mock.call_args.args[0], local_ip)
            self.assertEqual(wake_mock.call_args.args[1], "kore-dorm1")

            # POST /api/kore/daemon/reload
            pty_dir = os.path.join(td.name, "runtime", "pty")
            with open(os.path.join(pty_dir, "daemon.pid"), "w", encoding="utf-8") as fh:
                fh.write("111")

            class _FakeCli:
                def __init__(self, **kw):
                    pass

                def reload(self, timeout=10.0):
                    with open(os.path.join(pty_dir, "daemon.pid"), "w", encoding="utf-8") as fh:
                        fh.write("222")
                    return {"ok": True, "reloading": True}

                def ping(self, timeout=1.0):
                    return {"ok": True, "pid": 222}

            with mock.patch("kore.backends.native_pty.NativePtyClient", _FakeCli):
                code_r, res_r = _req("POST", "/api/kore/daemon/reload", {"timeout": 2})
            self.assertEqual(code_r, 200)
            self.assertTrue(res_r["ok"])
            self.assertEqual(res_r["old_pid"], 111)
            self.assertEqual(res_r["new_pid"], 222)

            # P0-1: HTTP wake rejects command overrides, invalid cwd/resume_id, and policy blocks
            code_cmd, _ = _req(
                "POST", "/api/kore/wake",
                {"name": "kore-dorm1", "command": "bash -c id"},
            )
            self.assertEqual(code_cmd, 400)
            code_cwd, _ = _req(
                "POST", "/api/kore/wake",
                {"name": "kore-dorm1", "cwd": "../etc"},
            )
            self.assertEqual(code_cwd, 400)
            code_rid, _ = _req(
                "POST", "/api/kore/wake",
                {"name": "kore-dorm1", "resume_id": "bad;rm -rf /"},
            )
            self.assertEqual(code_rid, 400)
            with mock.patch.object(wb_server.koreops, "policy", return_value={"enabled": False}):
                code_dis, _ = _req("POST", "/api/kore/wake", {"name": "kore-dorm1"})
            self.assertEqual(code_dis, 403)
            prot_pol = {
                "enabled": True,
                "verbs": {"start": True, "send": True},
                "nodes": ["*"],
                "deny_nodes": [],
                "protected_sessions": ["kore-dorm1"],
            }
            with mock.patch.object(wb_server.koreops, "policy", return_value=prot_pol), \
                 mock.patch.object(wb_server.koreops, "alive_ips", return_value=[local_ip]):
                code_prot, _ = _req("POST", "/api/kore/wake", {"name": "kore-dorm1"})
            self.assertEqual(code_prot, 403)
            susp_pol = {
                "enabled": True,
                "verbs": {"start": True, "send": True},
                "nodes": ["*"],
                "deny_nodes": [],
                "protected_sessions": [],
            }
            with mock.patch.object(wb_server.koreops, "policy", return_value=susp_pol), \
                 mock.patch.object(wb_server.koreops, "alive_ips", return_value=["10.0.0.9"]), \
                 mock.patch.object(wb_server.koreops, "_suspended_node_ips", return_value={"10.0.0.9"}):
                code_susp, _ = _req(
                    "POST", "/api/kore/wake",
                    {"name": "kore-dorm1", "node_ip": "10.0.0.9"},
                )
            self.assertEqual(code_susp, 403)

            # P0-2: reload policy gate -> 403
            with mock.patch.object(wb_server.koreops, "policy", return_value={"enabled": False}):
                code_rd, _ = _req("POST", "/api/kore/daemon/reload", {"timeout": 2})
            self.assertEqual(code_rd, 403)
            with mock.patch.object(
                wb_server.koreops, "policy",
                return_value={
                    "enabled": True,
                    "node_actions": {"enabled": False},
                    "verbs": {"start": True},
                },
            ):
                code_rd2, _ = _req("POST", "/api/kore/daemon/reload", {"timeout": 2})
            self.assertEqual(code_rd2, 403)

            # P0-2: timeout clamp [1, 30], finite, and immediate return on final new_pid
            recorded_timeouts: list[float] = []

            class _ReloadFinalCli:
                def __init__(self, **kw):
                    pass

                def reload(self, timeout=10.0):
                    recorded_timeouts.append(timeout)
                    return {"ok": True, "new_pid": 333}

                def ping(self, timeout=1.0):
                    raise AssertionError("ping must not run after final reload result")

            with mock.patch("kore.backends.native_pty.NativePtyClient", _ReloadFinalCli):
                t0 = time.monotonic()
                code_t, res_t = _req("POST", "/api/kore/daemon/reload", {"timeout": "1e9"})
                elapsed = time.monotonic() - t0
            self.assertEqual(code_t, 200)
            self.assertLess(elapsed, 2.0)
            self.assertEqual(recorded_timeouts[-1], 30.0)
            self.assertEqual(res_t["new_pid"], 333)
            with mock.patch("kore.backends.native_pty.NativePtyClient", _ReloadFinalCli):
                code_t2, _ = _req("POST", "/api/kore/daemon/reload", {"timeout": "inf"})
            self.assertEqual(code_t2, 200)
            self.assertTrue(math.isfinite(recorded_timeouts[-1]))
            self.assertGreaterEqual(recorded_timeouts[-1], 1.0)
            self.assertLessEqual(recorded_timeouts[-1], 30.0)
            with mock.patch("kore.backends.native_pty.NativePtyClient", _ReloadFinalCli):
                code_t3, _ = _req("POST", "/api/kore/daemon/reload", {"timeout": "nan"})
            self.assertEqual(code_t3, 200)
            self.assertTrue(math.isfinite(recorded_timeouts[-1]))
            self.assertGreaterEqual(recorded_timeouts[-1], 1.0)
            self.assertLessEqual(recorded_timeouts[-1], 30.0)

            class _ReloadFailCli:
                def __init__(self, **kw):
                    pass

                def reload(self, timeout=10.0):
                    return {"ok": False, "error": "boom"}

                def ping(self, timeout=1.0):
                    raise AssertionError("ping must not run after reload ok=False")

            with mock.patch("kore.backends.native_pty.NativePtyClient", _ReloadFailCli):
                t0 = time.monotonic()
                code_f, res_f = _req("POST", "/api/kore/daemon/reload", {"timeout": 5})
                elapsed_f = time.monotonic() - t0
            self.assertEqual(code_f, 500)
            self.assertFalse(res_f["ok"])
            self.assertLess(elapsed_f, 2.0)

            class _RpcOnlyCli:
                def __init__(self, **kw):
                    self.pings = 0

                def _raw_rpc(self, req, timeout=5.0):
                    return {"ok": True, "reloading": True}

                def ping(self, timeout=0.8):
                    self.pings += 1
                    if self.pings == 1:
                        return {"ok": True, "pid": 222}  # dying old daemon
                    return {"ok": True, "pid": 444}

            with mock.patch("kore.backends.native_pty.NativePtyClient", _RpcOnlyCli):
                code_rp, res_rp = _req("POST", "/api/kore/daemon/reload", {"timeout": 2})
            self.assertEqual(code_rp, 200)
            self.assertEqual(res_rp["new_pid"], 444)
        finally:
            if httpd is not None:
                httpd.shutdown()
                httpd.server_close()
            try:
                wb_server.KORE_AGENTS_FILE = orig_agents
            except Exception:
                pass
            for k, v in orig_env.items():
                if v is None:
                    os.environ.pop(k, None)
                else:
                    os.environ[k] = v
            td.cleanup()

    def test_forward_pty_bindings_to_daemon_debounced_and_skips_dormant(self) -> None:
        from kore.workbench import server as wb_server

        sent: list[dict] = []

        class _FakeCli:
            def __init__(self, **kw):
                pass

            def update_binding(self, name, **kw):
                sent.append({"session": name, **kw})
                return {"ok": True}

        class _Br:
            def _local_node_ip(self):
                return "10.0.0.1"

        sessions = [
            {
                "name": "kore-live1", "node_ip": "10.0.0.1", "runtime": "native-pty",
                "status": "running", "detected_provider": "claude",
                "bound_session_id": "sid-live-1", "bound_transcript_path": "/tmp/t.jsonl",
                "first_prompt": "fix it", "generated_title": "Fix it",
                "title_source": "first_prompt", "fg_process": "claude", "cwd": "/w",
            },
            {
                "name": "kore-dorm1", "node_ip": "10.0.0.1", "runtime": "native-pty",
                "status": "dormant", "dormant": True, "detected_provider": "codex",
                "bound_session_id": "sid-dorm", "first_prompt": "old",
            },
        ]
        with mock.patch.object(wb_server.state_mod, "bridge", return_value=_Br()), \
             mock.patch.object(wb_server.threading, "Timer") as timer_mock:
            # Prevent timer thread from firing asynchronously.
            wb_server._PTY_BIND_FWD_PENDING.clear()
            wb_server._PTY_BIND_FWD_LAST.clear()
            wb_server._PTY_BIND_FWD_LOCAL.clear()
            wb_server._PTY_BIND_FWD_TIMER = None
            wb_server._forward_pty_bindings_to_daemon(sessions)
            timer_mock.assert_called_once()
        self.assertIn("10.0.0.1/kore-live1", wb_server._PTY_BIND_FWD_PENDING)
        self.assertNotIn("10.0.0.1/kore-dorm1", wb_server._PTY_BIND_FWD_PENDING)
        rec = wb_server._PTY_BIND_FWD_PENDING["10.0.0.1/kore-live1"]
        self.assertEqual(rec["detected_provider"], "claude")
        self.assertEqual(rec["bound_session_id"], "sid-live-1")
        self.assertEqual(rec["first_prompt"], "fix it")

        with mock.patch("kore.backends.native_pty.NativePtyClient", _FakeCli):
            wb_server._pty_bind_fwd_flush()
        self.assertEqual(len(sent), 1)
        self.assertEqual(sent[0]["session"], "kore-live1")
        self.assertEqual(sent[0]["bound_session_id"], "sid-live-1")
        self.assertEqual(sent[0]["detected_provider"], "claude")
        self.assertEqual(wb_server._PTY_BIND_FWD_PENDING, {})


class TestFixCSecurityAndCliFixes(unittest.TestCase):
    def setUp(self) -> None:
        self._td = tempfile.TemporaryDirectory()
        self.rt = os.path.join(self._td.name, "runtime")
        self.state = os.path.join(self._td.name, "state")
        os.makedirs(os.path.join(self.rt, "pty"), mode=0o700, exist_ok=True)
        os.makedirs(self.state, mode=0o700, exist_ok=True)
        self._env_patch = mock.patch.dict(
            os.environ,
            {"KORE_RUNTIME_DIR": self.rt, "KORE_STATE_HOME": self.state},
        )
        self._env_patch.start()

    def tearDown(self) -> None:
        self._env_patch.stop()
        self._td.cleanup()

    # ---- P0-1: wake policy gate & argument validation ------------------------------

    def test_wake_policy_gate_and_validators(self) -> None:
        from kore import koreops

        class _Br:
            TMUX_PREFIX = "kore-"

            def _local_node_ip(self):
                return "10.0.0.1"

        with mock.patch.object(koreops, "bridge", return_value=_Br()), \
             mock.patch.object(koreops, "alive_ips", return_value=["10.0.0.1", "10.0.0.2"]), \
             mock.patch.object(koreops, "_audit") as audit_mock:
            # disabled policy
            with mock.patch.object(koreops, "policy", return_value={"enabled": False}):
                with self.assertRaises(koreops.KoreOpsError):
                    koreops.wake_session("10.0.0.1", "kore-d1")
            # verbs start/send disabled
            with mock.patch.object(
                koreops, "policy",
                return_value={
                    "enabled": True,
                    "verbs": {"start": False, "send": False},
                    "nodes": ["*"],
                },
            ):
                with self.assertRaises(koreops.KoreOpsError):
                    koreops.wake_session("10.0.0.1", "kore-d1")
            # protected_sessions
            prot_pol = {
                "enabled": True,
                "verbs": {"start": True, "send": True},
                "nodes": ["*"],
                "protected_sessions": ["kore-kore-d1", "kore-d1"],
            }
            with mock.patch.object(koreops, "policy", return_value=prot_pol):
                with self.assertRaises(koreops.KoreOpsError):
                    koreops.wake_session("10.0.0.1", "kore-d1")
            # suspended remote node
            susp_pol = {
                "enabled": True,
                "verbs": {"start": True, "send": True},
                "nodes": ["*"],
                "protected_sessions": [],
            }
            with mock.patch.object(koreops, "policy", return_value=susp_pol), \
                 mock.patch.object(koreops, "_suspended_node_ips", return_value={"10.0.0.2"}):
                with self.assertRaises(koreops.KoreOpsError):
                    koreops.wake_session("10.0.0.2", "kore-d2")
            self.assertTrue(audit_mock.called)

        pol = {"cwd_roots": ["/tmp", "/home"]}
        for bad_cwd in ("../etc", "/opt/nope", "/tmp/../etc", "relative/path", "/tmp/a b"):
            with self.subTest(cwd=bad_cwd):
                with self.assertRaises(ValueError):
                    koreops.validate_wake_cwd(pol, bad_cwd)
        for good_cwd in ("", "~", "~/work", "/tmp/x"):
            with self.subTest(cwd=good_cwd):
                self.assertEqual(koreops.validate_wake_cwd(pol, good_cwd), good_cwd)
        for bad_rid in ("bad;rm -rf /", "-rf", "../etc", "a b"):
            with self.subTest(rid=bad_rid):
                with self.assertRaises(ValueError):
                    koreops.validate_wake_resume_id(bad_rid)
        self.assertEqual(koreops.validate_wake_resume_id("sess-123"), "sess-123")

    # ---- P0-3: kore-bridge ValueError propagation ----------------------------------

    def test_bridge_driver_start_command_propagates_value_error(self) -> None:
        bridge = _load_bridge()
        with self.assertRaises(ValueError):
            bridge._driver_start_command(
                provider="claude",
                target="~",
                env_prefix="",
                binary="",
                resume_id="bad;rm -rf /",
                extra_args=[],
                model="",
                permission_mode="",
                command=None,
            )
        with mock.patch.object(bridge, "_build_propagated_cluster_env", return_value={}):
            with self.assertRaises(ValueError):
                bridge.kore_start(
                    "127.0.0.1", "kore-x", provider="shell", runtime="tmux",
                    resume_id="bad;id",
                )

    # ---- P1-5: update_binding forwarder retry / provider_session_id / remote -------

    def test_update_binding_forwarder_retry_provider_sid_and_remote(self) -> None:
        from kore.workbench import server as wb_server

        wb_server._PTY_BIND_FWD_PENDING.clear()
        wb_server._PTY_BIND_FWD_LAST.clear()
        wb_server._PTY_BIND_FWD_LOCAL.clear()
        wb_server._PTY_BIND_FWD_TIMER = None

        sent: list[tuple] = []

        class _FailCli:
            def __init__(self, **kw):
                pass

            def update_binding(self, name, **kw):
                sent.append((name, kw))
                return {"ok": False}

        class _OkCli:
            def __init__(self, **kw):
                pass

            def update_binding(self, name, **kw):
                sent.append((name, kw))
                return {"ok": True}

        class _Br:
            def __init__(self, ip="10.0.0.1"):
                self.ip = ip
                self.rt_calls: list[tuple] = []

            def _local_node_ip(self):
                return self.ip

            def node_runtime_call(self, node_ip, op, params=None, timeout=30):
                self.rt_calls.append((node_ip, op, params))
                return {"ok": True}

        sessions = [{
            "name": "kore-p1", "node_ip": "10.0.0.1", "runtime": "native-pty",
            "status": "running", "detected_provider": "claude",
            "provider_session_id": "sid-prov-1",
            "bound_transcript_path": "/tmp/t.jsonl",
            "first_prompt": "hi", "generated_title": "Hi",
        }]
        br = _Br()
        with mock.patch.object(wb_server.state_mod, "bridge", return_value=br), \
             mock.patch.object(wb_server.threading, "Timer") as timer_mock:
            wb_server._forward_pty_bindings_to_daemon(sessions)
            timer_mock.assert_called_once()
        rec = wb_server._PTY_BIND_FWD_PENDING["10.0.0.1/kore-p1"]
        self.assertEqual(rec["bound_session_id"], "sid-prov-1")
        with mock.patch("kore.backends.native_pty.NativePtyClient", _FailCli):
            wb_server._pty_bind_fwd_flush()
        self.assertEqual(sent[0][0], "kore-p1")
        self.assertEqual(sent[0][1]["bound_session_id"], "sid-prov-1")
        # Failed RPC must NOT mark the fingerprint as forwarded -> next sweep retries.
        wb_server._PTY_BIND_FWD_TIMER = None
        with mock.patch.object(wb_server.state_mod, "bridge", return_value=br), \
             mock.patch.object(wb_server.threading, "Timer") as timer_mock:
            wb_server._forward_pty_bindings_to_daemon(sessions)
            timer_mock.assert_called_once()
            self.assertIn("10.0.0.1/kore-p1", wb_server._PTY_BIND_FWD_PENDING)
            with mock.patch("kore.backends.native_pty.NativePtyClient", _OkCli):
                wb_server._pty_bind_fwd_flush()
        # After a successful RPC identical bindings are not re-sent.
        wb_server._PTY_BIND_FWD_TIMER = None
        with mock.patch.object(wb_server.state_mod, "bridge", return_value=br), \
             mock.patch.object(wb_server.threading, "Timer") as timer_mock:
            wb_server._forward_pty_bindings_to_daemon(sessions)
            timer_mock.assert_not_called()
            self.assertEqual(wb_server._PTY_BIND_FWD_PENDING, {})

        # Remote native-pty node is forwarded through node_runtime_call.
        wb_server._PTY_BIND_FWD_LAST.clear()
        wb_server._PTY_BIND_FWD_LOCAL.clear()
        wb_server._PTY_BIND_FWD_TIMER = None
        remote = [{
            "name": "kore-r1", "node_ip": "10.0.0.2", "runtime": "native-pty",
            "status": "running", "detected_provider": "codex",
            "bound_session_id": "sid-r1", "first_prompt": "remote",
        }]
        br2 = _Br("10.0.0.1")
        with mock.patch.object(wb_server.state_mod, "bridge", return_value=br2), \
             mock.patch.object(wb_server.threading, "Timer"):
            wb_server._forward_pty_bindings_to_daemon(remote)
        with mock.patch.object(wb_server.state_mod, "bridge", return_value=br2):
            wb_server._pty_bind_fwd_flush()
        self.assertEqual(len(br2.rt_calls), 1)
        self.assertEqual(br2.rt_calls[0][0], "10.0.0.2")
        self.assertEqual(br2.rt_calls[0][1], "pty_update_binding")
        self.assertEqual(br2.rt_calls[0][2]["session"], "kore-r1")
        self.assertEqual(br2.rt_calls[0][2]["bound_session_id"], "sid-r1")

        # Multi-node same session name must NOT collide across nodes.
        wb_server._PTY_BIND_FWD_PENDING.clear()
        wb_server._PTY_BIND_FWD_LAST.clear()
        wb_server._PTY_BIND_FWD_LOCAL.clear()
        wb_server._PTY_BIND_FWD_TIMER = None
        sent_multi: list[tuple] = []

        class _MultiOkCli:
            def __init__(self, **kw):
                pass

            def update_binding(self, name, **kw):
                sent_multi.append((name, kw))
                return {"ok": True}

        br3 = _Br("10.0.0.1")
        same_name_sessions = [
            {
                "name": "kore-shared", "node_ip": "10.0.0.1", "runtime": "native-pty",
                "status": "running", "detected_provider": "claude",
                "bound_session_id": "sid-local-shared",
            },
            {
                "name": "kore-shared", "node_ip": "10.0.0.2", "runtime": "native-pty",
                "status": "running", "detected_provider": "codex",
                "bound_session_id": "sid-remote-shared",
            },
        ]
        with mock.patch.object(wb_server.state_mod, "bridge", return_value=br3), \
             mock.patch.object(wb_server.threading, "Timer"):
            wb_server._forward_pty_bindings_to_daemon(same_name_sessions)
        self.assertIn("10.0.0.1/kore-shared", wb_server._PTY_BIND_FWD_PENDING)
        self.assertIn("10.0.0.2/kore-shared", wb_server._PTY_BIND_FWD_PENDING)
        with mock.patch.object(wb_server.state_mod, "bridge", return_value=br3), \
             mock.patch("kore.backends.native_pty.NativePtyClient", _MultiOkCli):
            wb_server._pty_bind_fwd_flush()
        self.assertEqual(len(sent_multi), 1)
        self.assertEqual(sent_multi[0][0], "kore-shared")
        self.assertEqual(sent_multi[0][1]["bound_session_id"], "sid-local-shared")
        self.assertEqual(len(br3.rt_calls), 1)
        self.assertEqual(br3.rt_calls[0][0], "10.0.0.2")
        self.assertEqual(br3.rt_calls[0][2]["session"], "kore-shared")
        self.assertEqual(br3.rt_calls[0][2]["bound_session_id"], "sid-remote-shared")
        # Both fingerprints cached independently -> second poll is a no-op.
        wb_server._PTY_BIND_FWD_TIMER = None
        with mock.patch.object(wb_server.state_mod, "bridge", return_value=br3), \
             mock.patch.object(wb_server.threading, "Timer") as timer_mock2:
            wb_server._forward_pty_bindings_to_daemon(same_name_sessions)
            timer_mock2.assert_not_called()

    def test_node_runtime_pty_update_binding_ignores_empty_strings(self) -> None:
        from kore import node_runtime as nr

        captured: dict = {}

        class _FakeClient:
            def update_binding(self, session, **kw):
                captured["session"] = session
                captured["kw"] = kw
                return {"ok": True}

        with mock.patch.object(nr, "_pty_sock_exists", return_value=True), \
             mock.patch.object(nr, "_pty_client", return_value=_FakeClient()):
            out = nr.pty_update_binding({
                "session": "kore-e1",
                "bound_session_id": "sid-1",
                "bound_transcript_path": "/tmp/t.jsonl",
                "first_prompt": "",
                "generated_title": "",
            })
        self.assertTrue(out["ok"])
        self.assertEqual(captured["session"], "kore-e1")
        self.assertEqual(captured["kw"]["bound_session_id"], "sid-1")
        self.assertEqual(captured["kw"]["bound_transcript_path"], "/tmp/t.jsonl")
        self.assertNotIn("first_prompt", captured["kw"])
        self.assertNotIn("generated_title", captured["kw"])

    # ---- P1-7 / P2-1: daemon CLI ---------------------------------------------------

    def test_daemon_cli_help_status_newline_and_stop_failure(self) -> None:
        from kore import cli as cli_mod
        from kore.cli_cmds import ALL_COMMANDS, cluster

        self.assertIn("daemon", ALL_COMMANDS)
        hbuf = io.StringIO()
        with contextlib.redirect_stdout(hbuf):
            rc = cli_mod.main(["help", "daemon"])
        self.assertEqual(rc, 0)
        self.assertIn("kore daemon", hbuf.getvalue())
        rbuf = io.StringIO()
        with contextlib.redirect_stdout(rbuf):
            rc_root = cli_mod.main(["--help"])
        self.assertEqual(rc_root, 0)
        self.assertIn("daemon", rbuf.getvalue())

        info = {
            "ok": True, "running": True, "pid": 111,
            "runtime_dir": os.path.join(self.rt, "pty"),
            "pid_path": os.path.join(self.rt, "pty", "daemon.pid"),
            "probe": "ping", "lock_held": True, "reloading": False,
            "shim_mode": "python-fallback", "shim_binary": "",
            "shim_compiler": "", "libghostty_vt": False,
            "libghostty_vt_path": "", "sessions_dormant": 0,
            "sessions_active": 0, "vt_store_checkpoints": 0,
            "socket_path": os.path.join(self.rt, "pty", "daemon.sock"),
        }
        sbuf = io.StringIO()
        with mock.patch.object(cluster, "_daemon_status_info", return_value=info), \
             contextlib.redirect_stdout(sbuf):
            rc_s = cli_mod.main(["daemon", "status"])
        self.assertEqual(rc_s, 0)
        self.assertTrue(sbuf.getvalue().endswith("\n"))
        self.assertIn("libghostty-vt:", sbuf.getvalue())

        class _StopCli:
            def __init__(self, ret):
                self.ret = ret

            def shutdown(self, *, kill_sessions=True):
                return self.ret

        for ret, expect_ok in ((False, False), (True, True)):
            with self.subTest(ret=ret):
                with mock.patch.object(cluster, "_daemon_status_info", return_value=info), \
                     mock.patch.object(cluster, "_local_pty_client", return_value=_StopCli(ret)):
                    buf = io.StringIO()
                    with contextlib.redirect_stdout(buf):
                        rc_stop = cli_mod.main(["daemon", "stop", "--json"])
                payload = json.loads(buf.getvalue())
                self.assertEqual(payload["ok"], expect_ok)
                self.assertEqual(rc_stop == 0, expect_ok)

    def test_wait_daemon_ready_excludes_old_pid(self) -> None:
        from kore.cli_cmds import cluster

        class _Cli:
            def __init__(self, seq):
                self.seq = list(seq)

            def ping(self, timeout=0.8):
                return self.seq.pop(0) if self.seq else {"ok": False}

        cli = _Cli([
            {"ok": True, "pid": 111},
            {"ok": True, "pid": 222},
        ])
        ready, pid = cluster._wait_daemon_ready(cli, 1.0, exclude_pid=111)
        self.assertTrue(ready)
        self.assertEqual(pid, 222)

        cli_old = _Cli([{"ok": True, "pid": 111}] * 20)
        ready2, _pid2 = cluster._wait_daemon_ready(cli_old, 0.5, exclude_pid=111)
        self.assertFalse(ready2)

    # ---- P0-4: kore-agent forwards native-pty lifecycle tap events -----------------

    def test_agent_tap_event_sink_filters_and_serializes(self) -> None:
        path = os.path.join(_SRC, "kore", "kore-agent.py")
        spec = importlib.util.spec_from_file_location("test_s3_kore_agent_events", path)
        assert spec and spec.loader
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        events, lock, cb = mod._make_tap_event_sink()
        cb({"type": "output", "bytes": b"x"})
        cb({"type": "session_dormant", "session": "kore-d1"})
        cb({"type": "session_woken", "session": "kore-d1"})
        cb({"type": "daemon_reloading", "old_pid": 1})
        out = mod._drain_tap_events(events, lock)
        self.assertEqual(len(out), 3)
        self.assertEqual(
            [json.loads(x)["type"] for x in out],
            ["session_dormant", "session_woken", "daemon_reloading"],
        )


if __name__ == "__main__":
    unittest.main()
