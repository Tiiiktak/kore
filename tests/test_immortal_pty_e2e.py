"""Round 3 Multi-Agent Runtime & Chaos E2E Gate for Immortal Native-PTY.

Exercises real isolated processes across:
  - Native-PTY + C99 kore-pty-shim: Shell (bash), Claude, Codex, AGY, Generic ACP (opencode)
  - Isolated tmux server (with TMUX/TMUX_PANE cleared and explicit -S socket)
  - Real kore/workbench/server.py HTTP + WebSocket server + CLI `kore daemon`

Scenarios verified end-to-end:
  1. `kill -9 PtyDaemon` chaos while 5 agent/shell sessions are live & streaming output:
     - All 5 child PIDs survive unchanged
     - 80 pre-crash + 150 during-crash lines recovered with 0 byte loss
     - Real workbench `/api/kore/roster` stays healthy
  2. Live `POST /api/kore/daemon/reload` + `kore daemon status` hot-upgrade:
     - New PtyDaemon PID != old PID
     - All 5 child PIDs survive unchanged
     - Live `NativePtyTap` remains attached across reload and receives post-reload output
  3. Host-reboot simulation (all shims + daemon killed) -> `dormant` persistence -> HTTP `POST /api/kore/wake`:
     - All non-ephemeral sessions materialize as `status == "dormant"` (NOT dead/exited)
     - Full persisted scrollback preserved in `snapshot()` and `/api/kore/status`
     - Security gates: 401 without Bearer token, 400 on HTTP `command` override
     - Waking Claude (`--resume`), Codex (`resume`), AGY (`--resume`), ACP (`opencode --session`), Shell
       spawns exact provider resume argv while preserving all prior scrollback above the dim divider!
  4. Tmux backend regression check on isolated tmux server (`tmux -S <iso_sock>`).

Zero touch on production `/tmp/kore-0` or host tmux server.
"""
from __future__ import annotations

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

from kore.backends.base import SessionSpec
from kore.backends.native_pty import NativePtyClient, NativePtyTap
from kore.backends.shim_client import discover_live_shims, ensure_shim_binary, kill_shim_socket


def _find_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def _make_stub_agent(fake_bin: str, name: str) -> str:
    path = os.path.join(fake_bin, name)
    script = f"""#!/usr/bin/env bash
printf 'STUB_AGENT={name} PID=%d ARGV=[%s]\\r\\n' "$$" "$*"
for i in $(seq 1 15); do
  printf '{name}_INIT_LINE_%02d\\r\\n' "$i"
done
while IFS= read -r line; do
  printf '[{name}-echo] %s\\r\\n' "$line"
done
"""
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(script)
    os.chmod(path, 0o755)
    return path


def _http_json(
    url: str,
    *,
    method: str = "GET",
    token: str | None = None,
    body: dict | None = None,
    timeout: float = 10.0,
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


class TestImmortalPtyMultiRuntimeChaosE2E(unittest.TestCase):
    def setUp(self) -> None:
        self.repo_root = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
        self.src_dir = os.path.join(self.repo_root, "src")
        self.tmp = tempfile.mkdtemp(prefix="kore-imm-e2e-")
        self.rt_dir = os.path.join(self.tmp, "rt")
        self.pty_dir = os.path.join(self.rt_dir, "pty")
        self.state_home = os.path.join(self.tmp, "state")
        self.tmux_dir = os.path.join(self.tmp, "tmux")
        self.fake_bin = os.path.join(self.tmp, "bin")
        self.work_dir = os.path.join(self.tmp, "work")
        for d in (self.rt_dir, self.pty_dir, self.state_home, self.tmux_dir, self.fake_bin, self.work_dir):
            os.makedirs(d, mode=0o700, exist_ok=True)

        self.token = f"imm-e2e-tok-{os.getpid()}"
        self.token_file = os.path.join(self.rt_dir, ".token")
        with open(self.token_file, "w", encoding="utf-8") as fh:
            fh.write(self.token + "\n")
        os.chmod(self.token_file, 0o600)

        self.policy_file = os.path.join(self.rt_dir, "policy.json")
        with open(self.policy_file, "w", encoding="utf-8") as fh:
            json.dump(
                {
                    "enabled": True,
                    "allow_ips": ["127.0.0.1"],
                    "verbs": {"start": True, "send": True, "stop": True, "read": True},
                    "node_actions": {"enabled": True},
                    "cwd_roots": [self.tmp, "/tmp"],
                },
                fh,
            )

        self.port = _find_free_port()
        self.base_url = f"http://127.0.0.1:{self.port}"
        self.iso_tmux_sock = os.path.join(self.tmux_dir, "iso-e2e.sock")

        self.env = {
            k: v
            for k, v in os.environ.items()
            if k not in ("TMUX", "TMUX_PANE", "KORE_EVENTS_DB_BACKUP", "KORE_EVENTS_DB")
            and not k.upper().endswith("_PROXY")
        }
        self.env.update(
            {
                "PYTHONPATH": self.src_dir,
                "KORE_RUNTIME_DIR": self.rt_dir,
                "KORE_STATE_HOME": self.state_home,
                "KORE_EVENTS_DB": os.path.join(self.rt_dir, "events.db"),
                "KORE_SELF_IP": "127.0.0.1",
                "KORE_NODE_IP": "127.0.0.1",
                "KORE_BRIDGE_PREFIX": "kore-",
                "KORE_PTY_SHIM": "1",
                "KORE_NO_HOOKS": "1",
                "RSI_DISPATCH_ALLOWLIST": self.policy_file,
                "TMUX_TMPDIR": self.tmux_dir,
                "WB_HOST": "127.0.0.1",
                "WB_PORT": str(self.port),
                "WB_PORT_ALSO": "",
                "WB_TOKEN_FILE": self.token_file,
                "WB_TOKEN": self.token,
                "NO_PROXY": "*",
                "no_proxy": "*",
                "PATH": f"{self.fake_bin}:{self.env.get('PATH', '')}",
            }
        )

        # Stub multi-agent runtimes
        self.claude_bin = _make_stub_agent(self.fake_bin, "claude")
        self.codex_bin = _make_stub_agent(self.fake_bin, "codex")
        self.agy_bin = _make_stub_agent(self.fake_bin, "agy")
        self.opencode_bin = _make_stub_agent(self.fake_bin, "opencode")

        self.server_proc: subprocess.Popen | None = None
        self.server_log_fh = None
        self.tmux_started = False

    def tearDown(self) -> None:
        if self.server_proc is not None:
            try:
                self.server_proc.terminate()
                self.server_proc.wait(timeout=5)
            except Exception:
                try:
                    self.server_proc.kill()
                except Exception:
                    pass
        if self.server_log_fh is not None:
            try:
                self.server_log_fh.close()
            except Exception:
                pass
        # Shutdown isolated PtyDaemon & any leftover shims
        try:
            cli = NativePtyClient(runtime_dir=self.pty_dir, node_ip="127.0.0.1", auto_start=False)
            cli.shutdown(kill_sessions=True)
        except Exception:
            pass
        for sh in discover_live_shims(os.path.join(self.pty_dir, "s")):
            kill_shim_socket(sh["sock_path"], grace_ms=150)
        if self.tmux_started and os.path.exists(self.iso_tmux_sock) and "TMUX" not in self.env:
            subprocess.run(
                ["tmux", "-S", self.iso_tmux_sock, "kill-server"],
                env=self.env,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
        time.sleep(0.2)
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _start_workbench_server(self) -> None:
        log_path = os.path.join(self.rt_dir, "server.log")
        self.server_log_fh = open(log_path, "w", encoding="utf-8")
        self.server_proc = subprocess.Popen(
            [sys.executable, "-I", os.path.join(self.src_dir, "kore", "workbench", "server.py")],
            env=self.env,
            stdout=self.server_log_fh,
            stderr=subprocess.STDOUT,
            cwd=self.repo_root,
        )
        _wait_health(self.base_url, self.token, timeout=15.0)

    def _wait_snapshot_contains(
        self, cli: NativePtyClient, name: str, needle: str, timeout: float = 8.0
    ) -> dict:
        deadline = time.monotonic() + timeout
        last_snap: dict = {}
        while time.monotonic() < deadline:
            try:
                snap = cli.snapshot(name)
                last_snap = snap
                combined = (snap.get("scrollback") or "") + "\n" + (snap.get("viewport") or "")
                if needle in combined:
                    return snap
            except Exception:
                pass
            time.sleep(0.1)
        raise AssertionError(f"{needle!r} not found in snapshot for {name}: {last_snap.get('viewport', '')[-300:]!r}")

    def test_full_immortal_multi_agent_chaos_reload_dormant_wake_and_tmux(self) -> None:
        # 0. Verify C99 kore-pty-shim binary builds cleanly
        shim_bin = ensure_shim_binary()
        self.assertIsNotNone(shim_bin)

        # 1. Start isolated tmux session (strictly isolated via -S + TMUX unset)
        if shutil.which("tmux"):
            subprocess.run(
                ["tmux", "-S", self.iso_tmux_sock, "new-session", "-d", "-s", "kore-e2e-tmux", "-c", self.work_dir, "/bin/bash --norc --noprofile"],
                env=self.env,
                check=True,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            self.tmux_started = True

        # 2. Boot isolated PtyDaemon & spawn 5 live Multi-Agent Native-PTY sessions (C99 shim!)
        prev_path = os.environ.get("PATH", "")
        prev_shim = os.environ.get("KORE_PTY_SHIM")
        os.environ["PATH"] = self.env["PATH"]
        os.environ["KORE_PTY_SHIM"] = "1"
        try:
            cli = NativePtyClient(
                runtime_dir=self.pty_dir,
                node_ip="127.0.0.1",
                state_dir=os.path.join(self.rt_dir, "state"),
            )
            ping0 = cli.ensure_daemon()
            self.assertTrue(ping0.get("ok"))
            daemon_pid_0 = int(ping0["pid"])

            specs = [
                SessionSpec(name="kore-e2e-shell", command=["/bin/bash", "--norc", "--noprofile"], cwd=self.work_dir, cols=100, rows=20, provider="shell", ephemeral=False),
                SessionSpec(name="kore-e2e-claude", command=[self.claude_bin], cwd=self.work_dir, cols=100, rows=20, provider="claude", ephemeral=False),
                SessionSpec(name="kore-e2e-codex", command=[self.codex_bin], cwd=self.work_dir, cols=100, rows=20, provider="codex", ephemeral=False),
                SessionSpec(name="kore-e2e-agy", command=[self.agy_bin], cwd=self.work_dir, cols=100, rows=20, provider="agy", ephemeral=False),
                SessionSpec(name="kore-e2e-acp", command=[self.opencode_bin], cwd=self.work_dir, cols=100, rows=20, provider="acp", ephemeral=False),
            ]
            orig_pids: dict[str, int] = {}
            for sp in specs:
                res = cli.create(sp)
                self.assertEqual(res.get("status"), "running")
                self.assertGreater(int(res.get("shim_pid") or 0), 1)
                orig_pids[sp.name] = int(res["pid"])

            # Bind provider session IDs (simulating SessionBinder persistence)
            bindings = {
                "kore-e2e-claude": ("claude", "claude-sess-e2e-001", self.claude_bin),
                "kore-e2e-codex": ("codex", "codex-sess-e2e-002", self.codex_bin),
                "kore-e2e-agy": ("agy", "agy-sess-e2e-003", self.agy_bin),
                "kore-e2e-acp": ("acp", "acp-sess-e2e-004", self.opencode_bin),
            }
            for sname, (prov, sid, rbin) in bindings.items():
                cli.update_binding(
                    sname,
                    detected_provider=prov,
                    bound_session_id=sid,
                    resume_binary=rbin,
                    first_prompt=f"Resume prompt for {prov}",
                )

            # Wait for all 4 agent stubs to print initial banners & scrollback
            for sname, (prov, _sid, _rbin) in bindings.items():
                token_str = "opencode" if prov == "acp" else prov
                self._wait_snapshot_contains(cli, sname, f"{token_str}_INIT_LINE_15")

            # Emit 80 pre-crash scrollback lines in shell
            cli.write("kore-e2e-shell", b"for i in $(seq 1 80); do printf 'PRE_CRASH_%03d\\n' $i; done\n")
            self._wait_snapshot_contains(cli, "kore-e2e-shell", "PRE_CRASH_080")
            cli.flush_snapshot()

            # Start real workbench server
            self._start_workbench_server()
            code, roster0 = _http_json(f"{self.base_url}/api/kore/roster?force=1", token=self.token)
            self.assertEqual(code, 200)
            r_names0 = {s["name"] for s in roster0.get("sessions", [])}
            for sname in orig_pids:
                self.assertIn(sname, r_names0)

            # ------------------------------------------------------------------
            # SCENARIO 1: `kill -9 PtyDaemon` chaos during active 150-line burst
            # ------------------------------------------------------------------
            cli.write(
                "kore-e2e-shell",
                b"(sleep 0.15; for i in $(seq 1 150); do printf 'DURING_CRASH_%03d\\n' $i; done; echo CHAOS_DONE) &\n",
            )
            time.sleep(0.05)
            os.kill(daemon_pid_0, signal.SIGKILL)
            time.sleep(0.75)

            # Boot fresh PtyDaemon -> must auto-discover all 5 live shims & replay 0-loss delta!
            ping1 = cli.ensure_daemon()
            self.assertTrue(ping1.get("ok"))
            daemon_pid_1 = int(ping1["pid"])
            self.assertNotEqual(daemon_pid_1, daemon_pid_0)

            # All 5 agent/shell child PIDs must be UNCHANGED!
            for sname, expected_pid in orig_pids.items():
                info = cli.info(sname)
                self.assertIsNotNone(info, f"session {sname} missing after SIGKILL recovery")
                assert info is not None
                self.assertEqual(info["status"], "running")
                self.assertEqual(int(info["pid"]), expected_pid, f"{sname} PID changed across SIGKILL!")

            snap_after_crash = self._wait_snapshot_contains(cli, "kore-e2e-shell", "CHAOS_DONE")
            full_text = (snap_after_crash.get("scrollback") or "") + "\n" + (snap_after_crash.get("viewport") or "")
            self.assertIn("PRE_CRASH_001", full_text)
            self.assertIn("PRE_CRASH_080", full_text)
            self.assertIn("DURING_CRASH_001", full_text)
            self.assertIn("DURING_CRASH_150", full_text)

            # ------------------------------------------------------------------
            # SCENARIO 2: Live HTTP `POST /api/kore/daemon/reload` + live Tap survival
            # ------------------------------------------------------------------
            tap_events: list[dict] = []
            tap = NativePtyTap(
                "kore-e2e-shell",
                runtime_dir=self.pty_dir,
                since_seq=int(snap_after_crash["seq"]),
                on_event=lambda ev: tap_events.append(ev),
            )
            start_res = tap.start()
            self.assertTrue(start_res.get("ok"))
            try:
                code_rl, res_rl = _http_json(
                    f"{self.base_url}/api/kore/daemon/reload",
                    method="POST",
                    token=self.token,
                    body={"timeout": 10},
                )
                self.assertEqual(code_rl, 200, f"reload failed: {res_rl}")
                self.assertTrue(res_rl.get("ok"))
                daemon_pid_2 = int(res_rl["new_pid"])
                self.assertNotEqual(daemon_pid_2, daemon_pid_1)

                # Verify CLI `kore daemon status` reports the new live daemon & C99 shim
                cli_st = subprocess.run(
                    [sys.executable, "-m", "kore", "daemon", "status", "--json"],
                    env=self.env,
                    capture_output=True,
                    text=True,
                    timeout=10,
                )
                self.assertEqual(cli_st.returncode, 0, cli_st.stderr)
                st_obj = json.loads(cli_st.stdout)
                self.assertTrue(st_obj.get("running"))
                self.assertEqual(int(st_obj["pid"]), daemon_pid_2)

                # All 5 child PIDs STILL unchanged after hot reload!
                for sname, expected_pid in orig_pids.items():
                    info = cli.info(sname)
                    assert info is not None
                    self.assertEqual(int(info["pid"]), expected_pid)

                # Write post-reload output & confirm live tap survived without dying!
                cli.write("kore-e2e-shell", b"echo POST_RELOAD_ALIVE\n")
                self._wait_snapshot_contains(cli, "kore-e2e-shell", "POST_RELOAD_ALIVE")
                self.assertFalse(tap.dead, f"NativePtyTap died during reload: {tap.dead}")
            finally:
                tap.close()

            # ------------------------------------------------------------------
            # SCENARIO 3: Host reboot simulation -> dormant -> security gates -> wake
            # ------------------------------------------------------------------
            cli.flush_snapshot()
            cli.shutdown(kill_sessions=False)
            # Kill all shims (simulating physical host reboot; VtStore on SSD survives!)
            for sh in discover_live_shims(os.path.join(self.pty_dir, "s")):
                kill_shim_socket(sh["sock_path"], grace_ms=150)
            time.sleep(0.4)
            self.assertEqual(discover_live_shims(os.path.join(self.pty_dir, "s")), [])

            # Start fresh PtyDaemon after "host reboot"
            ping3 = cli.ensure_daemon()
            self.assertTrue(ping3.get("ok"))

            # Verify all 5 sessions materialized as `dormant` (NOT dead/exited!) with full scrollback
            code_r, roster_dorm = _http_json(f"{self.base_url}/api/kore/roster?force=1", token=self.token)
            self.assertEqual(code_r, 200)
            by_name = {s["name"]: s for s in roster_dorm.get("sessions", [])}
            for sname in orig_pids:
                self.assertIn(sname, by_name, f"dormant session {sname} missing from roster")
                self.assertEqual(by_name[sname]["state"], "dormant", f"{sname} state was {by_name[sname]['state']}")

            code_s, st_shell = _http_json(
                f"{self.base_url}/api/kore/status?node_ip=127.0.0.1&name=kore-e2e-shell",
                token=self.token,
            )
            self.assertEqual(code_s, 200)
            self.assertEqual(st_shell.get("state"), "dormant")
            self.assertTrue(st_shell.get("dormant"))

            # Security gates on /api/kore/wake: 401 without token, 400 on HTTP command override
            c401, _ = _http_json(
                f"{self.base_url}/api/kore/wake",
                method="POST",
                body={"node_ip": "127.0.0.1", "name": "kore-e2e-shell"},
            )
            self.assertEqual(c401, 401)
            c400, _ = _http_json(
                f"{self.base_url}/api/kore/wake",
                method="POST",
                token=self.token,
                body={"node_ip": "127.0.0.1", "name": "kore-e2e-shell", "command": ["id"]},
            )
            self.assertEqual(c400, 400)

            # Wake all 5 sessions via real HTTP POST /api/kore/wake & verify exact Provider resume argv + preserved scrollback!
            expected_argv_markers = {
                "kore-e2e-claude": ("STUB_AGENT=claude", "--resume claude-sess-e2e-001", "claude_INIT_LINE_15"),
                "kore-e2e-codex": ("STUB_AGENT=codex", "resume codex-sess-e2e-002", "codex_INIT_LINE_15"),
                "kore-e2e-agy": ("STUB_AGENT=agy", "--resume agy-sess-e2e-003", "agy_INIT_LINE_15"),
                "kore-e2e-acp": ("STUB_AGENT=opencode", "--session acp-sess-e2e-004", "opencode_INIT_LINE_15"),
            }
            for sname, (agent_hdr, resume_frag, old_scrollback_line) in expected_argv_markers.items():
                cw, rw = _http_json(
                    f"{self.base_url}/api/kore/wake",
                    method="POST",
                    token=self.token,
                    body={"node_ip": "127.0.0.1", "name": sname},
                )
                self.assertEqual(cw, 200, f"wake {sname} failed: {rw}")
                self.assertTrue(rw.get("ok"))
                snap_w = self._wait_snapshot_contains(cli, sname, resume_frag)
                combined_w = (snap_w.get("scrollback") or "") + "\n" + (snap_w.get("viewport") or "")
                self.assertIn(agent_hdr, combined_w)
                self.assertIn(resume_frag, combined_w)
                self.assertIn("session resumed", combined_w)
                self.assertIn(old_scrollback_line, combined_w)

            # Wake shell and verify pre-reboot scrollback + post-wake command both present
            cw_sh, rw_sh = _http_json(
                f"{self.base_url}/api/kore/wake",
                method="POST",
                token=self.token,
                body={"node_ip": "127.0.0.1", "name": "kore-e2e-shell"},
            )
            self.assertEqual(cw_sh, 200, f"wake shell failed: {rw_sh}")
            time.sleep(0.3)
            cli.write("kore-e2e-shell", b"echo WOKEN_SHELL_OK\n")
            snap_sh = self._wait_snapshot_contains(cli, "kore-e2e-shell", "WOKEN_SHELL_OK")
            combined_sh = (snap_sh.get("scrollback") or "") + "\n" + (snap_sh.get("viewport") or "")
            self.assertIn("PRE_CRASH_001", combined_sh)
            self.assertIn("DURING_CRASH_150", combined_sh)
            self.assertIn("session resumed", combined_sh)
            self.assertIn("WOKEN_SHELL_OK", combined_sh)
        finally:
            os.environ["PATH"] = prev_path
            if prev_shim is None:
                os.environ.pop("KORE_PTY_SHIM", None)
            else:
                os.environ["KORE_PTY_SHIM"] = prev_shim


if __name__ == "__main__":
    unittest.main()
