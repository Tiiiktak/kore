"""Real-Agent TUI + Real Multi-Node Reverse-WS + Packaging/Deploy Immortal PTY E2E.

Zero mocks on the core E2E paths:
  1. Packaging & deploy safety:
     - `pyproject.toml` wheel artifacts include `**/*.c` (`kore_pty_shim.c`)
     - `PtyDaemon._resolve_reload_script()` upgrades `versions/<sha>` -> `current`
     - `scripts/deploy` `reload_live_pty_daemon()` skips legacy daemons and reloads immortal ones
  2. Real Multi-Node (`workbench/server.py` <-> real `kore-agent.py --reverse` on 127.0.0.2):
     - Separate runtime dirs, separate PtyDaemon + C99 kore-pty-shim on worker node
     - Remote `POST /api/kore/daemon/reload` hot-swaps worker PtyDaemon PID with child intact
     - Remote reboot simulation -> `dormant` over `/api/kore/roster` & `/api/kore/status`
     - Remote persisted scrollback readable over reverse-WS
     - Remote `POST /api/kore/wake` wakes worker session in place preserving scrollback & resume argv
  3. Real installed Agent binary (`claude` / `codex` / `agy`) inside C99 kore-pty-shim + PtyDaemon:
     - Launches real binary in isolated PTY, captures real ANSI/TUI output in StdlibVtEngine
     - Survives `kill -9 PtyDaemon` and live `reload()` with unchanged child PID
     - Survives simulated reboot into `dormant` with real VT snapshot preserved and clean `wake()`

Strictly isolated: NEVER touches production `/tmp/kore-0` or host tmux.
"""
from __future__ import annotations

import importlib.machinery
import importlib.util
import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.error
import urllib.request
from unittest import mock

from kore.backends.base import SessionSpec
from kore.backends.native_pty import NativePtyClient, PtyDaemon
from kore.backends.shim_client import discover_live_shims, ensure_shim_binary, kill_shim_socket


def _find_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def _http_json(
    url: str,
    *,
    method: str = "GET",
    token: str | None = None,
    body: dict | None = None,
    timeout: float = 15.0,
) -> tuple[int, dict]:
    headers = {"Accept": "application/json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    data = None
    if body is not None:
        data = json.dumps(body).encode("utf-8")
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(url, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read().decode("utf-8", errors="replace")
            return resp.status, json.loads(raw) if raw.strip() else {}
    except urllib.error.HTTPError as exc:
        raw = exc.read().decode("utf-8", errors="replace")
        try:
            parsed = json.loads(raw) if raw.strip() else {}
        except ValueError:
            parsed = {"raw": raw}
        return exc.code, parsed


def _wait_health(base_url: str, token: str, timeout: float = 15.0) -> None:
    deadline = time.monotonic() + timeout
    last_err: Exception | None = None
    while time.monotonic() < deadline:
        try:
            code, obj = _http_json(f"{base_url}/api/health", token=token, timeout=2.0)
            if code == 200 and obj.get("ok", True):
                return
        except Exception as exc:  # noqa: BLE001
            last_err = exc
        time.sleep(0.15)
    raise RuntimeError(f"workbench server not ready at {base_url}: {last_err}")


def _pid_alive(pid: int) -> bool:
    if pid <= 1:
        return False
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True


def _clean_env() -> dict[str, str]:
    env = {
        k: v
        for k, v in os.environ.items()
        if k not in ("TMUX", "TMUX_PANE", "KORE_EVENTS_DB_BACKUP", "KORE_EVENTS_DB")
        and not k.upper().endswith("_PROXY")
    }
    env["NO_PROXY"] = "*"
    env["no_proxy"] = "*"
    return env


class TestPackagingAndDeployImmortalSafety(unittest.TestCase):
    def setUp(self) -> None:
        self.repo_root = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))

    def test_pyproject_wheel_includes_c_shim_source(self) -> None:
        pyproject = os.path.join(self.repo_root, "pyproject.toml")
        with open(pyproject, encoding="utf-8") as fh:
            text = fh.read()
        self.assertTrue(
            '"src/kore/backends/shim/*.c"' in text or '"**/*.c"' in text,
            "pyproject.toml wheel artifacts must include C99 shim source",
        )
        self.assertTrue(
            os.path.isfile(
                os.path.join(self.repo_root, "src", "kore", "backends", "shim", "kore_pty_shim.c")
            )
        )

    def test_resolve_reload_script_prefers_current_symlink(self) -> None:
        with tempfile.TemporaryDirectory(prefix="kore-rel-path-") as td:
            old_path = os.path.join(td, "versions", "abc123", "src", "kore", "backends", "native_pty.py")
            new_path = os.path.join(td, "versions", "def456", "src", "kore", "backends", "native_pty.py")
            os.makedirs(os.path.dirname(old_path), mode=0o755, exist_ok=True)
            os.makedirs(os.path.dirname(new_path), mode=0o755, exist_ok=True)
            for p in (old_path, new_path):
                with open(p, "w", encoding="utf-8") as fh:
                    fh.write("# stub\n")
                os.chmod(p, 0o644)
            os.symlink(os.path.join(td, "versions", "def456"), os.path.join(td, "current"))

            d = PtyDaemon(runtime_dir=os.path.join(td, "rt"), state_dir=os.path.join(td, "st"), use_shim=False)
            try:
                import kore.backends.native_pty as npty

                with mock.patch.object(npty, "__file__", old_path):
                    resolved = d._resolve_reload_script()
                self.assertEqual(
                    resolved,
                    os.path.join(td, "current", "src", "kore", "backends", "native_pty.py"),
                )
                # Escape attempt: `current` redirected outside `versions/` MUST be rejected!
                outside = os.path.join(td, "evil", "src", "kore", "backends", "native_pty.py")
                os.makedirs(os.path.dirname(outside), mode=0o755, exist_ok=True)
                with open(outside, "w", encoding="utf-8") as fh:
                    fh.write("# evil\n")
                os.chmod(outside, 0o644)
                os.unlink(os.path.join(td, "current"))
                os.symlink(os.path.join(td, "evil"), os.path.join(td, "current"))
                with mock.patch.object(npty, "__file__", old_path):
                    escaped = d._resolve_reload_script()
                self.assertEqual(escaped, old_path)
            finally:
                d.cleanup()

    def test_deploy_reload_skips_legacy_and_reloads_immortal(self) -> None:
        deploy_path = os.path.join(self.repo_root, "scripts", "deploy")
        loader = importlib.machinery.SourceFileLoader("kore_deploy_mod", deploy_path)
        spec = importlib.util.spec_from_loader("kore_deploy_mod", loader)
        assert spec is not None
        mod = importlib.util.module_from_spec(spec)
        loader.exec_module(mod)

        # 1. Legacy daemon (supports_reload=False) MUST NOT invoke reload
        calls: list[list[str]] = []

        def _fake_run_legacy(cmd, **kw):
            calls.append(list(cmd))
            if "status" in cmd:
                return subprocess.CompletedProcess(
                    cmd, 0, stdout=json.dumps({"running": True, "pid": 123, "supports_reload": False, "daemon_shim_mode": False}), stderr=""
                )
            return subprocess.CompletedProcess(cmd, 0, stdout="{}", stderr="")

        with mock.patch.object(mod.subprocess, "run", side_effect=_fake_run_legacy):
            mod.reload_live_pty_daemon("/tmp/fake-cur", sys.executable)
        self.assertEqual(len(calls), 1)
        self.assertIn("status", calls[0])

        # 2. Immortal daemon (supports_reload=True, daemon_shim_mode=True) MUST invoke reload
        calls.clear()

        def _fake_run_immortal(cmd, **kw):
            calls.append(list(cmd))
            if "status" in cmd:
                return subprocess.CompletedProcess(
                    cmd, 0, stdout=json.dumps({"running": True, "pid": 123, "supports_reload": True, "daemon_shim_mode": True}), stderr=""
                )
            return subprocess.CompletedProcess(
                cmd, 0, stdout=json.dumps({"ok": True, "old_pid": 123, "new_pid": 456}), stderr=""
            )

        with mock.patch.object(mod.subprocess, "run", side_effect=_fake_run_immortal):
            mod.reload_live_pty_daemon("/tmp/fake-cur", sys.executable)
        self.assertEqual(len(calls), 2)
        self.assertIn("reload", calls[1])


class TestRealMultiNodeReverseAgentImmortalE2E(unittest.TestCase):
    """Real 2-process multi-node test: workbench/server.py <-> kore-agent.py --reverse on 127.0.0.2."""

    def setUp(self) -> None:
        self.repo_root = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
        self.src_dir = os.path.join(self.repo_root, "src")
        self.tmp = tempfile.mkdtemp(prefix="kore-mn-e2e-")
        self.srv_rt = os.path.join(self.tmp, "srv_rt")
        self.srv_state = os.path.join(self.tmp, "srv_state")
        self.wrk_rt = os.path.join(self.tmp, "wrk_rt")
        self.wrk_pty = os.path.join(self.wrk_rt, "pty")
        self.wrk_state = os.path.join(self.tmp, "wrk_state")
        self.wrk_bin = os.path.join(self.tmp, "wrk_bin")
        self.wrk_cwd = os.path.join(self.tmp, "wrk_cwd")
        for d in (
            self.srv_rt, os.path.join(self.srv_rt, "pty"), self.srv_state,
            self.wrk_rt, self.wrk_pty, self.wrk_state, self.wrk_bin, self.wrk_cwd,
        ):
            os.makedirs(d, mode=0o700, exist_ok=True)

        self.token = f"mn-e2e-tok-{os.getpid()}"
        self.token_file = os.path.join(self.srv_rt, ".token")
        with open(self.token_file, "w", encoding="utf-8") as fh:
            fh.write(self.token + "\n")
        os.chmod(self.token_file, 0o600)

        self.policy_file = os.path.join(self.srv_rt, "policy.json")
        with open(self.policy_file, "w", encoding="utf-8") as fh:
            json.dump(
                {
                    "enabled": True,
                    "allow_ips": ["127.0.0.1", "127.0.0.2"],
                    "nodes": ["*"],
                    "verbs": {"start": True, "send": True, "stop": True, "read": True},
                    "node_actions": {"enabled": True},
                    "cwd_roots": [self.tmp, "/tmp"],
                },
                fh,
            )

        # Stub claude binary on remote worker node
        self.remote_claude = os.path.join(self.wrk_bin, "claude")
        with open(self.remote_claude, "w", encoding="utf-8") as fh:
            fh.write(
                """#!/usr/bin/env bash
printf 'REMOTE_CLAUDE_PID=%d ARGV=[%s]\\r\\n' "$$" "$*"
for i in $(seq 1 50); do
  printf 'REMOTE_LINE_%02d_PERSISTED\\r\\n' "$i"
done
while IFS= read -r line; do
  printf '[remote-echo] %s\\r\\n' "$line"
done
"""
            )
        os.chmod(self.remote_claude, 0o755)

        self.port = _find_free_port()
        self.base_url = f"http://127.0.0.1:{self.port}"
        self.worker_ip = "127.0.0.2"

        base_env = _clean_env()
        self.srv_env = {
            **base_env,
            "PYTHONPATH": self.src_dir,
            "KORE_RUNTIME_DIR": self.srv_rt,
            "KORE_STATE_HOME": self.srv_state,
            "KORE_EVENTS_DB": os.path.join(self.srv_rt, "events.db"),
            "KORE_SELF_IP": "127.0.0.1",
            "KORE_NODE_IP": "127.0.0.1",
            "KORE_AGENT_TOKEN": self.token,
            "KORE_BRIDGE_PREFIX": "kore-",
            "KORE_PTY_SHIM": "1",
            "KORE_NO_HOOKS": "1",
            "RSI_DISPATCH_ALLOWLIST": self.policy_file,
            "WB_HOST": "127.0.0.1",
            "WB_PORT": str(self.port),
            "WB_PORT_ALSO": "",
            "WB_TOKEN_FILE": self.token_file,
            "WB_TOKEN": self.token,
        }
        self.wrk_env = {
            **base_env,
            "PYTHONPATH": self.src_dir,
            "KORE_RUNTIME_DIR": self.wrk_rt,
            "KORE_STATE_HOME": self.wrk_state,
            "KORE_EVENTS_DB": os.path.join(self.wrk_rt, "events.db"),
            "KORE_SELF_IP": self.worker_ip,
            "KORE_NODE_IP": self.worker_ip,
            "KORE_BRIDGE_URL": self.base_url,
            "KORE_AGENT_TOKEN": self.token,
            "KORE_AGENT_REVERSE": "1",
            "KORE_BRIDGE_PREFIX": "kore-",
            "KORE_PTY_SHIM": "1",
            "KORE_NO_HOOKS": "1",
            "PATH": f"{self.wrk_bin}:{base_env.get('PATH', '')}",
        }
        self.srv_proc: subprocess.Popen | None = None
        self.agent_proc: subprocess.Popen | None = None
        self._logs: list = []

    def tearDown(self) -> None:
        for p in (self.agent_proc, self.srv_proc):
            if p is not None:
                try:
                    p.terminate()
                    p.wait(timeout=5)
                except Exception:
                    try:
                        p.kill()
                    except Exception:
                        pass
        for fh in self._logs:
            try:
                fh.close()
            except Exception:
                pass
        for pty_dir in (self.wrk_pty, os.path.join(self.srv_rt, "pty")):
            try:
                NativePtyClient(runtime_dir=pty_dir, auto_start=False).shutdown(kill_sessions=True)
            except Exception:
                pass
            for sh in discover_live_shims(os.path.join(pty_dir, "s")):
                kill_shim_socket(sh["sock_path"], grace_ms=150)
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_real_reverse_agent_multinode_reload_dormant_read_and_wake(self) -> None:
        self.assertIsNotNone(ensure_shim_binary())

        srv_log = open(os.path.join(self.tmp, "server.log"), "w", encoding="utf-8")
        wrk_log = open(os.path.join(self.tmp, "agent.log"), "w", encoding="utf-8")
        self._logs.extend([srv_log, wrk_log])

        # 1. Start isolated workbench server (127.0.0.1)
        self.srv_proc = subprocess.Popen(
            [sys.executable, os.path.join(self.src_dir, "kore", "workbench", "server.py")],
            env=self.srv_env,
            stdout=srv_log,
            stderr=subprocess.STDOUT,
        )
        _wait_health(self.base_url, self.token)

        # 2. Start isolated REAL worker kore-agent.py --reverse (127.0.0.2)
        self.agent_proc = subprocess.Popen(
            [sys.executable, os.path.join(self.src_dir, "kore", "kore-agent.py"), "--reverse"],
            env=self.wrk_env,
            stdout=wrk_log,
            stderr=subprocess.STDOUT,
        )

        # Wait until workbench server sees reverse-agent node 127.0.0.2 online
        dl = time.monotonic() + 15.0
        seen_worker = False
        while time.monotonic() < dl:
            code, obj = _http_json(f"{self.base_url}/api/kore/roster?force=1", token=self.token)
            if code == 200:
                nodes = {n.get("node_ip"): n for n in (obj.get("nodes") or [])}
                if self.worker_ip in nodes:
                    seen_worker = True
                    break
            time.sleep(0.2)
        self.assertTrue(seen_worker, f"Worker {self.worker_ip} never registered over reverse-WS")

        # 3. Boot worker's PtyDaemon (isolated wrk_pty) and create a bound Claude session on worker
        prev_env = dict(os.environ)
        os.environ.update(self.wrk_env)
        try:
            wrk_cli = NativePtyClient(
                runtime_dir=self.wrk_pty,
                node_ip=self.worker_ip,
                state_dir=os.path.join(self.wrk_rt, "state"),
            )
            ping0 = wrk_cli.ensure_daemon()
            self.assertTrue(ping0.get("ok"))
            self.assertTrue(ping0.get("supports_reload"))
            old_wrk_pid = int(ping0["pid"])

            sess_name = "kore-mn-claude"
            wrk_cli.create(
                SessionSpec(
                    name=sess_name,
                    cwd=self.wrk_cwd,
                    command=[self.remote_claude],
                    provider="claude",
                    ephemeral=False,
                    cols=100,
                    rows=24,
                    env={"PATH": self.wrk_env["PATH"]},
                )
            )
            wrk_cli.update_binding(
                sess_name,
                provider="claude",
                provider_session_id="remote-claude-sid-99",
                cwd=self.wrk_cwd,
                launch_cmd=[self.remote_claude],
            )
            # Wait for all 50 scrollback lines on worker
            dl_s = time.monotonic() + 10.0
            while time.monotonic() < dl_s:
                snap = wrk_cli.snapshot(sess_name)
                if "REMOTE_LINE_50_PERSISTED" in ((snap.get("scrollback") or "") + (snap.get("viewport") or "")):
                    break
                time.sleep(0.1)
            else:
                self.fail("Remote worker session did not emit 50 scrollback lines")

            child_pid = int(wrk_cli.info(sess_name)["pid"])
            self.assertTrue(_pid_alive(child_pid))

            # 4. Remote hot-reload via workbench HTTP POST /api/kore/daemon/reload -> reverse-WS -> worker!
            rc_rel, body_rel = _http_json(
                f"{self.base_url}/api/kore/daemon/reload",
                method="POST",
                token=self.token,
                body={"node_ip": self.worker_ip, "timeout": 12.0},
            )
            self.assertEqual(rc_rel, 200, body_rel)
            self.assertTrue(body_rel.get("ok"), body_rel)
            # Confirm worker daemon PID changed while worker child PID survived!
            dl_p = time.monotonic() + 10.0
            new_wrk_pid = old_wrk_pid
            while time.monotonic() < dl_p:
                try:
                    pr = wrk_cli.ping(timeout=1.0)
                    if pr.get("ok") and int(pr.get("pid") or 0) != old_wrk_pid:
                        new_wrk_pid = int(pr["pid"])
                        break
                except Exception:
                    pass
                time.sleep(0.1)
            self.assertNotEqual(new_wrk_pid, old_wrk_pid)
            self.assertTrue(_pid_alive(child_pid))

            # 5. Simulate worker reboot (detach-shutdown worker daemon + kill worker shims + restart daemon)
            wrk_cli.shutdown(kill_sessions=False)
            for sh in discover_live_shims(os.path.join(self.wrk_pty, "s")):
                kill_shim_socket(sh["sock_path"], grace_ms=150)
            ping2 = wrk_cli.ensure_daemon()
            self.assertTrue(ping2.get("ok"))

            # Verify workbench server sees remote session as DORMANT (NOT dead!) over real reverse-WS!
            dl_d = time.monotonic() + 10.0
            remote_sess = None
            while time.monotonic() < dl_d:
                rc_r, obj_r = _http_json(f"{self.base_url}/api/kore/roster?force=1", token=self.token)
                if rc_r == 200:
                    for s in obj_r.get("sessions") or []:
                        if s.get("node_ip") == self.worker_ip and s.get("name") == sess_name:
                            remote_sess = s
                            break
                    if remote_sess and remote_sess.get("state") == "dormant":
                        break
                time.sleep(0.2)
            self.assertIsNotNone(remote_sess, "Remote dormant session missing from workbench roster")
            self.assertEqual(remote_sess.get("state"), "dormant", remote_sess)
            self.assertTrue(remote_sess.get("dormant"), remote_sess)

            # Verify /api/kore/status returns dormant + /api/kore/read returns persisted scrollback over reverse-WS!
            rc_st, obj_st = _http_json(
                f"{self.base_url}/api/kore/status?node_ip={self.worker_ip}&name={sess_name}",
                token=self.token,
            )
            self.assertEqual(rc_st, 200, obj_st)
            self.assertEqual(obj_st.get("state"), "dormant", obj_st)

            rc_rd, obj_rd = _http_json(
                f"{self.base_url}/api/kore/read?node_ip={self.worker_ip}&name={sess_name}&lines=80&ansi=0",
                token=self.token,
            )
            self.assertEqual(rc_rd, 200, obj_rd)
            self.assertIn("REMOTE_LINE_50_PERSISTED", obj_rd.get("text") or obj_rd.get("output") or "")

            # 6. Remote WAKE via workbench POST /api/kore/wake -> reverse-WS -> worker PtyDaemon!
            rc_wk, obj_wk = _http_json(
                f"{self.base_url}/api/kore/wake",
                method="POST",
                token=self.token,
                body={"node_ip": self.worker_ip, "name": sess_name},
            )
            self.assertEqual(rc_wk, 200, obj_wk)
            self.assertTrue(obj_wk.get("ok"), obj_wk)
            self.assertTrue(obj_wk.get("woken"), obj_wk)
            self.assertTrue(obj_wk.get("resumed"), obj_wk)

            # Verify worker session preserved lines 01..50 AND resumed with `--resume remote-claude-sid-99`!
            dl_w = time.monotonic() + 10.0
            combined = ""
            while time.monotonic() < dl_w:
                snap_w = wrk_cli.snapshot(sess_name)
                combined = (snap_w.get("scrollback") or "") + "\n" + (snap_w.get("viewport") or "")
                if "--resume remote-claude-sid-99" in combined:
                    break
                time.sleep(0.1)
            self.assertIn("REMOTE_LINE_01_PERSISTED", combined)
            self.assertIn("REMOTE_LINE_50_PERSISTED", combined)
            self.assertIn("--resume remote-claude-sid-99", combined)
        finally:
            os.environ.clear()
            os.environ.update(prev_env)


class TestRealInstalledAgentTuiImmortalE2E(unittest.TestCase):
    """Test real installed agent binaries (claude / codex / agy) inside C99 shim + PtyDaemon."""

    def setUp(self) -> None:
        self.tmp = tempfile.mkdtemp(prefix="kore-real-agent-e2e-")
        self.pty_dir = os.path.join(self.tmp, "pty")
        self.state_dir = os.path.join(self.tmp, "state")
        self.work_dir = os.path.join(self.tmp, "work")
        for d in (self.pty_dir, self.state_dir, self.work_dir):
            os.makedirs(d, mode=0o700, exist_ok=True)
        self.client = NativePtyClient(
            runtime_dir=self.pty_dir,
            node_ip="127.0.0.1",
            state_dir=self.state_dir,
        )

    def tearDown(self) -> None:
        try:
            self.client.shutdown(kill_sessions=True)
        except Exception:
            pass
        for sh in discover_live_shims(os.path.join(self.pty_dir, "s")):
            kill_shim_socket(sh["sock_path"], grace_ms=150)
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_real_installed_agents_tui_survive_kill9_reload_and_reboot_wake(self) -> None:
        self.assertIsNotNone(ensure_shim_binary())
        candidates = []
        for prov, bin_name in (("claude", "claude"), ("codex", "codex"), ("agy", "agy")):
            resolved = shutil.which(bin_name)
            if resolved:
                candidates.append((prov, resolved))
        if not candidates:
            self.skipTest("No real agent binary (claude/codex/agy) installed on host")

        prev_shim = os.environ.get("KORE_PTY_SHIM")
        os.environ["KORE_PTY_SHIM"] = "1"
        try:
            ping0 = self.client.ensure_daemon()
            self.assertTrue(ping0.get("ok"))
            d_pid0 = int(ping0["pid"])

            # Spawn real agent binary wrapped in an interactive shell running `<agent> --help`
            # followed by an interactive TUI/alt-screen hold (or direct real interactive binary for claude/codex)
            # AND also spawn one DIRECT real `claude` (or first available binary) interactive PTY!
            live_sessions: dict[str, int] = {}
            for prov, bin_path in candidates:
                sname = f"kore-real-{prov}"
                # Run the real binary (--version / --help produces real ANSI/stdout from the actual runtime),
                # then keep an interactive bash open so we also exercise real direct binary startup + TUI frame!
                if prov == "claude":
                    # Launch real claude interactive TUI directly inside C99 kore-pty-shim!
                    cmd = [bin_path, "--dangerously-skip-permissions"]
                else:
                    cmd = [
                        "/bin/bash",
                        "--norc",
                        "--noprofile",
                        "-c",
                        f'printf "REAL_BIN={prov} "; "{bin_path}" --version 2>&1 | head -n 3; '
                        f'printf "\\033[?1049h\\033[1;36mREAL_{prov.upper()}_TUI_FRAME\\033[0m\\r\\n"; '
                        f'exec /bin/bash --norc --noprofile',
                    ]
                self.client.create(
                    SessionSpec(
                        name=sname,
                        cwd=self.work_dir,
                        command=cmd,
                        provider=prov,
                        ephemeral=False,
                        cols=120,
                        rows=32,
                    )
                )
                info = self.client.info(sname)
                self.assertIsNotNone(info)
                self.assertGreater(int(info.get("shim_pid") or 0), 1)
                live_sessions[sname] = int(info["pid"])

            # Wait up to 8s for real binaries (including Node-based claude TUI!) to render output into StdlibVtEngine
            dl = time.monotonic() + 8.0
            while time.monotonic() < dl:
                all_have_output = True
                for sname in live_sessions:
                    snap = self.client.snapshot(sname)
                    txt = (snap.get("scrollback") or "") + (snap.get("viewport") or "")
                    if len(txt.strip()) < 8:
                        all_have_output = False
                        break
                if all_have_output:
                    break
                time.sleep(0.2)

            pre_snaps: dict[str, str] = {}
            for sname, pid in live_sessions.items():
                self.assertTrue(_pid_alive(pid), f"Real agent {sname} (pid={pid}) exited early")
                snap = self.client.snapshot(sname)
                pre_snaps[sname] = (snap.get("scrollback") or "") + "\n" + (snap.get("viewport") or "")
                self.assertGreater(len(pre_snaps[sname].strip()), 0, f"{sname} produced empty VT snapshot")

            # 1. CHAOS: kill -9 PtyDaemon while real Claude TUI + other agents are live!
            os.kill(d_pid0, signal.SIGKILL)
            dl_k = time.monotonic() + 5.0
            while _pid_alive(d_pid0) and time.monotonic() < dl_k:
                time.sleep(0.05)

            ping1 = self.client.ensure_daemon()
            self.assertTrue(ping1.get("ok"))
            d_pid1 = int(ping1["pid"])
            self.assertNotEqual(d_pid1, d_pid0)

            for sname, orig_pid in live_sessions.items():
                self.assertTrue(_pid_alive(orig_pid), f"{sname} died across PtyDaemon kill -9!")
                info = self.client.info(sname)
                self.assertEqual(int(info["pid"]), orig_pid)
                self.assertEqual(info["status"], "running")

            # 2. HOT RELOAD while real Claude TUI is live!
            rel = self.client.reload(timeout=10.0)
            self.assertTrue(rel.get("ok"), rel)
            dl_r = time.monotonic() + 8.0
            d_pid2 = d_pid1
            while time.monotonic() < dl_r:
                try:
                    pr = self.client.ping(timeout=1.0)
                    if pr.get("ok") and int(pr.get("pid") or 0) != d_pid1:
                        d_pid2 = int(pr["pid"])
                        break
                except Exception:
                    pass
                time.sleep(0.1)
            self.assertNotEqual(d_pid2, d_pid1)
            for sname, orig_pid in live_sessions.items():
                self.assertTrue(_pid_alive(orig_pid), f"{sname} died across PtyDaemon reload!")

            # 3. SIMULATED REBOOT -> DORMANT -> CLEAN WAKE (exiting alt-screen cleanly!)
            self.client.shutdown(kill_sessions=False)
            for sh in discover_live_shims(os.path.join(self.pty_dir, "s")):
                kill_shim_socket(sh["sock_path"], grace_ms=150)
            ping3 = self.client.ensure_daemon()
            self.assertTrue(ping3.get("ok"))

            for sname in live_sessions:
                info_d = self.client.info(sname)
                self.assertEqual(info_d["status"], "dormant", f"{sname} expected dormant, got {info_d}")
                snap_d = self.client.snapshot(sname)
                comb_d = (snap_d.get("scrollback") or "") + "\n" + (snap_d.get("viewport") or "")
                self.assertGreater(len(comb_d.strip()), 0, f"{sname} lost VT snapshot across reboot")

                # Wake cleanly into a shell (safe, no API calls) & verify alt-screen cleared + divider written!
                wk = self.client.wake(sname, command=["/bin/bash", "--norc", "--noprofile"])
                self.assertTrue(wk.get("ok"), wk)
                self.assertTrue(wk.get("woken"), wk)
                snap_w = self.client.snapshot(sname)
                self.assertFalse(snap_w.get("alt_screen"), f"{sname} stuck in alt-screen after wake!")
                comb_w = (snap_w.get("scrollback") or "") + "\n" + (snap_w.get("viewport") or "")
                self.assertIn("session resumed", comb_w)
        finally:
            if prev_shim is None:
                os.environ.pop("KORE_PTY_SHIM", None)
            else:
                os.environ["KORE_PTY_SHIM"] = prev_shim


if __name__ == "__main__":
    unittest.main()
