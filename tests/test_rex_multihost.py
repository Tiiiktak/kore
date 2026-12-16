"""Comprehensive stdlib unittest suite for Stream 3: Multihost (`REX-23` .. `REX-32`).

Zero third-party dependencies — runs cleanly under `python3 -m unittest` and `pytest`.
"""
from __future__ import annotations

import base64
import hashlib
import http.client
import importlib.util
import io
import json
import os
import shutil
import socket
import stat
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any

from kore import node_runtime
from kore.multihost.device_policy import (
    DevicePolicy,
    load_device_policy,
    merge_device_policies,
    render_ssh_term_downgrade_config,
    render_systemd_units,
    render_xterm_kore_terminfo,
    strip_jsonc_comments,
    version_meets_minimum,
)
from kore.multihost.kore_open import (
    AtomicUploadManager,
    MIN_FREE_DISK_BYTES,
    OAuthTunnelCoordinator,
    detect_oauth_localhost_callback,
    sanitize_filename,
)
from kore.multihost.port_tunnel import (
    PortDiscoveryTracker,
    PortTunnelManager,
    list_listening_ports_linux,
)
from kore.multihost.reverse_ws import (
    AgentHttpPool,
    ReverseAgentClient,
    ReverseAgentHub,
    ReverseAuthRejected,
    build_ssl_context,
    handle_agent_ws_upgrade,
    is_valid_host_header,
)
from kore.multihost.ssh_bootstrap import (
    HostRegistry,
    bootstrap_remote_host,
    build_bootstrap_plan,
    build_ssh_command,
    expand_bare_hostname,
    pack_offline_tarball,
    parse_ssh_config,
    resolve_best_endpoint,
    short_control_socket,
)
from kore.workbench.tunnel import RemoteTunnelManager

SRC_KORE = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src", "kore")


def _load_script_module(name: str, filename: str, env_overrides: dict[str, str] | None = None):
    saved: dict[str, str | None] = {}
    if env_overrides:
        for k, v in env_overrides.items():
            saved[k] = os.environ.get(k)
            os.environ[k] = v
    try:
        path = os.path.join(SRC_KORE, filename)
        spec = importlib.util.spec_from_file_location(name, path)
        assert spec is not None and spec.loader is not None
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        return mod
    finally:
        for k, old in saved.items():
            if old is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = old


# ========================================================================= REX-23


class TestReverseWsAgent(unittest.TestCase):
    """REX-23: Outbound persistent WS agent multiplexing exec, runtime, tap & TCP tunnels."""

    def setUp(self) -> None:
        self.hub = ReverseAgentHub()
        self.token = "agent-secret-token-rex23"
        hub = self.hub
        token = self.token

        class _WsServerHandler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, fmt, *args):
                return

            def do_GET(self):
                if self.path.startswith("/ws/agent"):
                    handle_agent_ws_upgrade(self, expected_token=token, hub=hub)
                    return
                self.send_response(404)
                self.end_headers()

        self.srv = ThreadingHTTPServer(("127.0.0.1", 0), _WsServerHandler)
        self.srv.daemon_threads = True
        self.port = self.srv.server_address[1]
        self.srv_thread = threading.Thread(target=self.srv.serve_forever, daemon=True)
        self.srv_thread.start()

    def tearDown(self) -> None:
        for node in self.hub.list_nodes():
            conn = self.hub.get_connection(node["node_ip"])
            if conn is not None:
                conn.close()
        self.srv.shutdown()
        self.srv.server_close()

    def test_auth_rejection_stops_bad_token(self) -> None:
        client = ReverseAgentClient(
            f"http://127.0.0.1:{self.port}",
            token="wrong-token",
            node_ip="10.0.0.9",
        )
        with self.assertRaises(ReverseAuthRejected):
            client.connect_once()
        self.assertFalse(self.hub.has_node("10.0.0.9"))

    def test_multiplexed_exec_runtime_tap_and_tcp_tunnel(self) -> None:
        # Start a local TCP echo server on the "remote" client side (no :8199 agent port!)
        echo_srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        echo_srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        echo_srv.bind(("127.0.0.1", 0))
        echo_port = echo_srv.getsockname()[1]
        echo_srv.listen(4)
        echo_stop = threading.Event()

        def _echo_loop() -> None:
            echo_srv.settimeout(0.3)
            while not echo_stop.is_set():
                try:
                    c, _ = echo_srv.accept()
                except socket.timeout:
                    continue
                except OSError:
                    break
                try:
                    data = c.recv(4096)
                    if data:
                        c.sendall(b"ECHO:" + data)
                finally:
                    c.close()

        threading.Thread(target=_echo_loop, daemon=True).start()

        def _rpc(op: str, params: dict[str, Any]) -> dict[str, Any]:
            if op == "exec":
                return {"stdout": f"ran:{params['cmd']}", "stderr": "", "rc": 0}
            if op == "runtime":
                return {"ok": True, "op": params.get("op"), "pong": True}
            return {"ok": False, "error": "unknown"}

        def _tap(_sid: str, req: dict[str, Any], emit, _stop_ev: threading.Event) -> None:
            since = int(req.get("since_seq") or 0)
            emit("r", since, "120x36")
            emit("o", since + 1, base64.b64encode(b"hello-from-reverse-tap").decode("ascii"))
            emit("e", since + 2, "eof")

        stop_ev = threading.Event()
        client = ReverseAgentClient(
            f"http://127.0.0.1:{self.port}",
            token=self.token,
            node_ip="10.0.0.7",
            hostname="nat-laptop",
            server_id="srv_nat_001",
            sessions_fn=lambda: ["kore-demo"],
            rpc_handler=_rpc,
            tap_handler=_tap,
            backoff_base_s=0.05,
            backoff_max_s=0.2,
        )
        ct = threading.Thread(target=client.run_forever, args=(stop_ev,), daemon=True)
        ct.start()
        try:
            deadline = time.time() + 5.0
            while not self.hub.has_node("10.0.0.7") and time.time() < deadline:
                time.sleep(0.02)
            self.assertTrue(self.hub.has_node("10.0.0.7"))

            # 1. Multiplexed /exec RPC
            res = self.hub.rpc("10.0.0.7", "exec", {"cmd": "uname -a", "timeout": 5})
            self.assertEqual(res["stdout"], "ran:uname -a")
            self.assertEqual(res["rc"], 0)

            # 2. Multiplexed /runtime RPC
            rt = self.hub.rpc("10.0.0.7", "runtime", {"op": "ports_list", "params": {}})
            self.assertTrue(rt["ok"])
            self.assertTrue(rt["pong"])

            # 3. Multiplexed /tap with since_seq
            frames = list(self.hub.open_tap("10.0.0.7", "kore-demo", since_seq=10))
            self.assertEqual(frames[0], ("r", 10, "120x36"))
            self.assertEqual(frames[1][0], "o")
            self.assertEqual(frames[1][1], 11)
            self.assertEqual(base64.b64decode(frames[1][2]), b"hello-from-reverse-tap")
            self.assertEqual(frames[2][0], "e")

            # 4. Multiplexed TCP tunnel over reverse WS
            with self.hub.open_tcp_tunnel("10.0.0.7", "127.0.0.1", echo_port, timeout=5.0) as st:
                st.sendall(b"ping-over-ws")
                reply = st.read(1024, timeout=5.0)
            self.assertEqual(reply, b"ECHO:ping-over-ws")

            # 5. Auto-reconnect after abrupt server-side drop
            old_conn = self.hub.get_connection("10.0.0.7")
            assert old_conn is not None
            old_conn.close()
            deadline = time.time() + 5.0
            while time.time() < deadline:
                new_conn = self.hub.get_connection("10.0.0.7")
                if new_conn is not None and new_conn is not old_conn:
                    break
                time.sleep(0.05)
            new_conn = self.hub.get_connection("10.0.0.7")
            self.assertIsNotNone(new_conn)
            self.assertIsNot(new_conn, old_conn)
            res2 = self.hub.rpc("10.0.0.7", "exec", {"cmd": "after-reconnect"})
            self.assertEqual(res2["stdout"], "ran:after-reconnect")
        finally:
            stop_ev.set()
            client.close()
            echo_stop.set()
            echo_srv.close()
            ct.join(timeout=3.0)

    def test_kore_bridge_routes_through_reverse_hub(self) -> None:
        from kore.multihost.reverse_ws import get_reverse_hub

        global_hub = get_reverse_hub()
        node_ip = "10.0.0.8"
        # Connect client to a server wired to global_hub
        class _GlobalWsHandler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"
            def log_message(self, fmt, *args):
                return
            def do_GET(self):
                if self.path.startswith("/ws/agent"):
                    handle_agent_ws_upgrade(self, expected_token="tok-global", hub=global_hub)

        srv = ThreadingHTTPServer(("127.0.0.1", 0), _GlobalWsHandler)
        srv.daemon_threads = True
        port = srv.server_address[1]
        threading.Thread(target=srv.serve_forever, daemon=True).start()

        stop_ev = threading.Event()
        client = ReverseAgentClient(
            f"http://127.0.0.1:{port}",
            token="tok-global",
            node_ip=node_ip,
            hostname="rev-worker",
            rpc_handler=lambda op, params: (
                {"stdout": "from-reverse-bridge", "stderr": "", "rc": 0}
                if op == "exec"
                else {"ok": True, "via": "reverse_ws"}
            ),
        )
        ct = threading.Thread(target=client.run_forever, args=(stop_ev,), daemon=True)
        ct.start()
        try:
            deadline = time.time() + 5.0
            while not global_hub.has_node(node_ip) and time.time() < deadline:
                time.sleep(0.02)
            self.assertTrue(global_hub.has_node(node_ip))

            with tempfile.TemporaryDirectory() as td:
                bridge = _load_script_module(
                    "t_bridge_rev",
                    "kore-bridge.py",
                    {
                        "KORE_NODE_IP": "10.1.1.1",
                        "KORE_AGENTS_FILE": os.path.join(td, "agents.json"),
                        "KORE_HOSTS_FILE": os.path.join(td, "hosts.json"),
                    },
                )
                self.assertIn(node_ip, bridge.agents_live())
                jm = bridge.job_map()
                self.assertEqual(jm[node_ip]["transport"], "reverse_ws")
                out = bridge.sh(node_ip, "echo hi", timeout=5)
                self.assertEqual(out["stdout"], "from-reverse-bridge")
                rt = bridge.node_runtime_call(node_ip, "ports_list", {}, timeout=5)
                self.assertEqual(rt.get("via"), "reverse_ws")
        finally:
            stop_ev.set()
            client.close()
            conn = global_hub.get_connection(node_ip)
            if conn is not None:
                conn.close()
            srv.shutdown()
            srv.server_close()
            ct.join(timeout=3.0)


# ========================================================================= REX-24


class TestHttpPoolTlsAndHostGuard(unittest.TestCase):
    """REX-24: AgentHttpPool connection reuse, DNS-rebinding Host guard, and TLS."""

    def test_50_calls_reuse_single_tcp_connection(self) -> None:
        accepted_sockets: set[tuple[str, int]] = set()

        class _KeepAliveHandler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, fmt, *args):
                return

            def do_POST(self):
                accepted_sockets.add(self.client_address)
                n = int(self.headers.get("Content-Length") or 0)
                raw = self.rfile.read(n)
                req = json.loads(raw.decode("utf-8"))
                body = json.dumps({"ok": True, "echo": req.get("seq")}).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Connection", "keep-alive")
                self.end_headers()
                self.wfile.write(body)

        srv = ThreadingHTTPServer(("127.0.0.1", 0), _KeepAliveHandler)
        srv.daemon_threads = True
        port = srv.server_address[1]
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        pool = AgentHttpPool(max_per_host=4)
        try:
            url = f"http://127.0.0.1:{port}"
            for i in range(50):
                res = pool.post_json(url, "/exec", {"seq": i}, token="tok-24")
                self.assertEqual(res["echo"], i)
            st = pool.stats()
            self.assertEqual(st["created"], 1)
            self.assertEqual(st["reused"], 49)
            self.assertEqual(len(accepted_sockets), 1)
        finally:
            pool.close_all()
            srv.shutdown()
            srv.server_close()

    def test_host_header_dns_rebinding_guard(self) -> None:
        self.assertTrue(is_valid_host_header("127.0.0.1:8199"))
        self.assertTrue(is_valid_host_header("10.0.0.8:8199"))
        self.assertTrue(is_valid_host_header("[::1]:8199"))
        self.assertTrue(is_valid_host_header("localhost:8199"))
        self.assertTrue(is_valid_host_header("sub.localhost:8199"))
        self.assertTrue(is_valid_host_header("custom.internal:8199", allowed_hosts=["custom.internal"]))
        self.assertFalse(is_valid_host_header("evil.attacker.example:8199"))
        self.assertFalse(is_valid_host_header("rebind.evil.org"))
        self.assertFalse(is_valid_host_header("127.0.0.1:badport"))

        # End-to-end check against kore-agent.py Handler returning HTTP 403
        agent_mod = _load_script_module(
            "t_agent_host",
            "kore-agent.py",
            {"KORE_AGENT_TOKEN": "tok-host-guard", "KORE_NODE_IP": "127.0.0.1"},
        )
        srv = ThreadingHTTPServer(("127.0.0.1", 0), agent_mod.Handler)
        srv.daemon_threads = True
        port = srv.server_address[1]
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        try:
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
            conn.request(
                "GET",
                "/ping",
                headers={
                    "Host": "evil.attacker.example:8199",
                    "Authorization": "Bearer tok-host-guard",
                },
            )
            resp = conn.getresponse()
            resp.read()
            self.assertEqual(resp.status, 403)
            conn.close()

            # Valid Host passes
            conn2 = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
            conn2.request(
                "GET",
                "/ping",
                headers={
                    "Host": f"127.0.0.1:{port}",
                    "Authorization": "Bearer tok-host-guard",
                },
            )
            resp2 = conn2.getresponse()
            body2 = json.loads(resp2.read().decode("utf-8"))
            self.assertEqual(resp2.status, 200)
            self.assertTrue(body2["ok"])
            self.assertIn("server_id", body2)
            conn2.close()
        finally:
            srv.shutdown()
            srv.server_close()

    def test_tls_handshake_with_agent_http_pool(self) -> None:
        if not shutil.which("openssl"):
            ctx = build_ssl_context(server_side=False, insecure=True)
            self.assertIsNotNone(ctx)
            return
        with tempfile.TemporaryDirectory() as td:
            cert_path = os.path.join(td, "server.crt")
            key_path = os.path.join(td, "server.key")
            r = subprocess.run(
                [
                    "openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes",
                    "-keyout", key_path, "-out", cert_path,
                    "-days", "1", "-subj", "/CN=127.0.0.1",
                    "-addext", "subjectAltName=IP:127.0.0.1,DNS:localhost",
                ],
                capture_output=True,
                text=True,
                timeout=15,
            )
            if r.returncode != 0:
                self.skipTest(f"openssl cert generation unavailable: {r.stderr}")

            class _TlsHandler(BaseHTTPRequestHandler):
                protocol_version = "HTTP/1.1"
                def log_message(self, fmt, *args):
                    return
                def do_POST(self):
                    n = int(self.headers.get("Content-Length") or 0)
                    self.rfile.read(n)
                    body = b'{"ok":true,"tls":true}'
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)

            srv = ThreadingHTTPServer(("127.0.0.1", 0), _TlsHandler)
            srv_ctx = build_ssl_context(server_side=True, cert_file=cert_path, key_file=key_path)
            assert srv_ctx is not None
            srv.socket = srv_ctx.wrap_socket(srv.socket, server_side=True)
            port = srv.server_address[1]
            threading.Thread(target=srv.serve_forever, daemon=True).start()

            cli_ctx = build_ssl_context(server_side=False, ca_file=cert_path)
            pool = AgentHttpPool(ssl_context=cli_ctx)
            try:
                res = pool.post_json(f"https://127.0.0.1:{port}", "/exec", {"cmd": "true"}, token="tok")
                self.assertTrue(res["ok"])
                self.assertTrue(res["tls"])
            finally:
                pool.close_all()
                srv.shutdown()
                srv.server_close()


# ========================================================================= REX-25 & REX-26


class TestSshBootstrapAndFailover(unittest.TestCase):
    """REX-25: ~/.ssh/config, short ControlSocket, dry-run & offline tarball; REX-26: failover/dedup/suspend."""

    def test_ssh_config_parser_proxyjump_proxycommand_and_include(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            inc = os.path.join(td, "extra.conf")
            with open(inc, "w", encoding="utf-8") as fh:
                fh.write(
                    "Host gpu-box\n"
                    "  HostName 10.1.2.3\n"
                    "  User devuser\n"
                    "  Port 2222\n"
                    "  ProxyJump bastion.example.net\n"
                    "  IdentityFile ~/.ssh/id_gpu\n"
                )
            main_cfg = os.path.join(td, "config")
            with open(main_cfg, "w", encoding="utf-8") as fh:
                fh.write(
                    f"Include {inc}\n\n"
                    "Host ssm-host\n"
                    "  HostName i-0123456789abcdef\n"
                    "  User ec2-user\n"
                    "  ProxyCommand aws ssm start-session --target %h\n\n"
                    "Host *\n"
                    "  User fallbackuser\n"
                    "  Port 2200\n"
                )
            parsed = parse_ssh_config(main_cfg)
            self.assertIn("gpu-box", parsed)
            self.assertEqual(parsed["gpu-box"].hostname, "10.1.2.3")
            self.assertEqual(parsed["gpu-box"].user, "devuser")
            self.assertEqual(parsed["gpu-box"].port, 2222)
            self.assertEqual(parsed["gpu-box"].proxy_jump, "bastion.example.net")
            self.assertEqual(len(parsed["gpu-box"].identity_files), 1)

            self.assertIn("ssm-host", parsed)
            self.assertEqual(parsed["ssm-host"].user, "ec2-user")
            self.assertEqual(parsed["ssm-host"].port, 2200)  # inherited from Host *
            self.assertIn("aws ssm start-session", parsed["ssm-host"].proxy_command)

            cmd = build_ssh_command("ssh://gpu-box", config_path=main_cfg, use_control_socket=False)
            self.assertIn("ControlMaster=no", cmd)
            self.assertIn("-J", cmd)
            self.assertIn("bastion.example.net", cmd)
            self.assertIn("ServerAliveInterval=15", cmd)

    def test_short_control_socket_stays_under_96_bytes(self) -> None:
        long_dir = "/home/user/Library/Application Support/Very Long Directory Name/kore/runtime/subdir"
        long_alias = "production-cluster-gpu-worker-node-very-long-hostname-alias-0123456789"
        sock = short_control_socket(long_alias, long_dir)
        self.assertLess(len(sock.encode("utf-8")), 96)
        self.assertNotIn(" ", sock)

    def test_bootstrap_dry_run_and_offline_tarball(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tb = pack_offline_tarball(os.path.join(td, "kore-offline.tar.gz"))
            self.assertTrue(os.path.isfile(tb))
            with tarfile.open(tb, "r:gz") as tf:
                names = tf.getnames()
            self.assertIn("kore/kore-agent.py", names)
            self.assertFalse(any("__pycache__" in n for n in names))

            plan = build_bootstrap_plan(
                "ssh://alice@10.0.0.5:2222",
                server_url="https://kore.example.com",
                agent_token="super-secret-do-not-leak",
                reverse=True,
                offline_tarball=tb,
            )
            joined = "\n".join(plan)
            self.assertNotIn("super-secret-do-not-leak", joined)
            self.assertIn("systemctl --user", joined)
            self.assertIn("enable-linger", joined)
            self.assertIn("--reverse", joined)
            self.assertIn("tar -xzf", joined)

            res = bootstrap_remote_host(
                "ssh://alice@10.0.0.5:2222",
                server_url="https://kore.example.com",
                agent_token="super-secret-do-not-leak",
                reverse=True,
                dry_run=True,
                offline_tarball=tb,
            )
            self.assertTrue(res["ok"])
            self.assertTrue(res["dry_run"])
            self.assertLess(len(res["control_socket"].encode("utf-8")), 96)

    def test_multi_endpoint_failover_dedup_and_suspend_persistence(self) -> None:
        # Bare hostname expansion
        self.assertEqual(
            expand_bare_hostname("studio.ts.net"),
            ["https://studio.ts.net:443", "https://studio.ts.net:7297", "http://studio.ts.net:7297"],
        )

        # Ordered failover: missing unix:// skipped, first reachable HTTPS wins
        probed: list[str] = []

        def _fake_probe(ep: str, _timeout: float) -> tuple[bool, str]:
            probed.append(ep)
            if ep == "https://studio.ts.net":
                return True, "HTTP 200"
            return False, "unreachable"

        best, attempts = resolve_best_endpoint(
            ["unix:///tmp/nonexistent-kore-fwd.sock", "https://studio.ts.net", "ssh://studio"],
            probe_fn=_fake_probe,
        )
        self.assertEqual(best, "https://studio.ts.net")
        self.assertEqual(len(attempts), 2)
        self.assertEqual(probed, ["unix:///tmp/nonexistent-kore-fwd.sock", "https://studio.ts.net"])

        # Real missing unix:// probe skips cleanly without probe_fn
        best2, attempts2 = resolve_best_endpoint(["unix:///tmp/definitely-missing-kore-sock-xyz.sock"])
        self.assertIsNone(best2)
        self.assertFalse(attempts2[0]["ok"])

        # server_id deduplication + persistent explicit suspend
        with tempfile.TemporaryDirectory() as td:
            reg_path = os.path.join(td, "hosts.json")
            reg = HostRegistry(reg_path)
            reg.put_host("alpha-box", ["https://a.ts.net"], node_ip="10.0.1.1", server_id="srv_same_1")
            reg.put_host("beta-alias", ["ssh://a.local"], node_ip="10.0.1.2", server_id="srv_same_1")
            reg.put_host("gamma-box", ["https://g.ts.net"], node_ip="10.0.1.3", server_id="srv_other_2")

            view = {r["alias"]: r for r in reg.deduplicated_view()}
            self.assertEqual(view["alpha-box"]["duplicate_of"], "")
            self.assertEqual(view["beta-alias"]["duplicate_of"], "alpha-box")
            self.assertEqual(view["beta-alias"]["note"], "Same server as alpha-box")
            self.assertEqual([h.alias for h in reg.active_targets()], ["alpha-box", "gamma-box"])

            # Suspend gamma-box and verify persistence across reload
            reg.suspend_host("gamma-box")
            reg2 = HostRegistry(reg_path)
            self.assertTrue(reg2.is_suspended("gamma-box"))
            self.assertTrue(reg2.is_suspended("10.0.1.3"))
            self.assertEqual([h.alias for h in reg2.active_targets()], ["alpha-box"])
            self.assertFalse(reg2.connect_host("gamma-box")["ok"])

            # Bridge suspend_node / resume_node integration
            agents_file = os.path.join(td, "agents.json")
            with open(agents_file, "w", encoding="utf-8") as fh:
                json.dump({
                    "10.0.1.3": {"agent_url": "http://10.0.1.3:8199", "last_seen": time.time(), "server_id": "srv_other_2"},
                }, fh)
            bridge = _load_script_module(
                "t_bridge_susp",
                "kore-bridge.py",
                {"KORE_NODE_IP": "10.0.0.1", "KORE_AGENTS_FILE": agents_file, "KORE_HOSTS_FILE": reg_path},
            )
            self.assertNotIn("10.0.1.3", bridge.agents_live())
            with self.assertRaises(RuntimeError):
                bridge.resolve_agent_url("10.0.1.3")
            bridge.resume_node("10.0.1.3")
            self.assertIn("10.0.1.3", bridge.agents_live())


# ========================================================================= REX-27


class TestTunnelReconnectAndBlocks(unittest.TestCase):
    """REX-27: tunnel.py exponential backoff reconnect + first-class Tunnel Blocks & orphan adoption."""

    def test_remote_tunnel_manager_auto_reconnect_supervisor(self) -> None:
        spawned_cmds: list[list[str]] = []
        second_started = threading.Event()

        class _FakeProc:
            def __init__(self, pid: int, exit_immediately: bool) -> None:
                self.pid = pid
                self._exit_immediately = exit_immediately
                self._done = threading.Event()
                self._rc: int | None = None
                self.stdout = io.StringIO("simulated tunnel output\n")
                self.stderr = None

            def poll(self):
                return self._rc

            def wait(self, timeout=None):
                if self._exit_immediately:
                    self._rc = 255
                    return 255
                self._done.wait(timeout)
                return self._rc if self._rc is not None else 0

            def terminate(self):
                self._rc = 0
                self._done.set()

        procs: list[_FakeProc] = []

        def _fake_spawn(cmd: list[str]):
            spawned_cmds.append(list(cmd))
            idx = len(procs)
            p = _FakeProc(9000 + idx, exit_immediately=(idx == 0))
            procs.append(p)
            if idx == 1:
                second_started.set()
            return p

        mgr = RemoteTunnelManager(8198, auto_reconnect=True, backoff_base_s=0.05, backoff_max_s=0.1)
        mgr._spawn_proc = _fake_spawn  # type: ignore[method-assign]
        cfg = {
            "mode": "ssh_reverse",
            "ssh_target": "user@jump.example.com",
            "ssh_port": 22,
            "ssh_remote_port": 18198,
        }
        try:
            mgr.start(cfg)
            self.assertTrue(second_started.wait(timeout=3.0), "supervisor failed to respawn exited tunnel")
            deadline = time.time() + 2.0
            while mgr.status(cfg)["state"] != "running" and time.time() < deadline:
                time.sleep(0.02)
            st = mgr.status(cfg)
            self.assertEqual(st["state"], "running")
            self.assertGreaterEqual(st["restarts"], 1)
            self.assertIn("ServerAliveInterval=15", spawned_cmds[0])
            self.assertIn("ServerAliveCountMax=3", spawned_cmds[0])
            self.assertIn("ExitOnForwardFailure=yes", spawned_cmds[0])
        finally:
            mgr.stop()
            for p in procs:
                p.terminate()
        self.assertEqual(mgr.status(cfg)["state"], "stopped")

    def test_tunnel_block_tcp_forward_and_orphan_adoption(self) -> None:
        # Target TCP echo server
        echo = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        echo.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        echo.bind(("127.0.0.1", 0))
        target_port = echo.getsockname()[1]
        echo.listen(4)
        stop = threading.Event()

        def _serve() -> None:
            echo.settimeout(0.3)
            while not stop.is_set():
                try:
                    c, _ = echo.accept()
                except socket.timeout:
                    continue
                except OSError:
                    break
                try:
                    d = c.recv(4096)
                    if d:
                        c.sendall(b"TUN:" + d)
                finally:
                    c.close()

        threading.Thread(target=_serve, daemon=True).start()
        ptm = PortTunnelManager()
        try:
            rec = ptm.create_tunnel(
                "10.0.0.2",
                direction="L",
                bind_port=0,
                target_host="127.0.0.1",
                target_port=target_port,
            )
            self.assertEqual(rec.state, "active")
            self.assertGreater(rec.bind_port, 0)

            with socket.create_connection(("127.0.0.1", rec.bind_port), timeout=3.0) as cli:
                cli.sendall(b"hello")
                self.assertEqual(cli.recv(1024), b"TUN:hello")

            # Mark away -> active
            self.assertEqual(ptm.mark_node_away("10.0.0.2"), 1)
            self.assertEqual(ptm.get_tunnel(rec.tunnel_id).state, "away")  # type: ignore[union-attr]
            self.assertEqual(ptm.mark_node_active("10.0.0.2"), 1)
            self.assertEqual(ptm.get_tunnel(rec.tunnel_id).state, "active")  # type: ignore[union-attr]

            # Orphan and seamlessly adopt on the same fixed port
            self.assertTrue(ptm.orphan_tunnel(rec.tunnel_id))
            self.assertEqual(ptm.get_tunnel(rec.tunnel_id).state, "orphaned")  # type: ignore[union-attr]

            adopted = ptm.create_tunnel(
                "10.0.0.2",
                direction="L",
                bind_port=rec.bind_port,
                target_host="127.0.0.1",
                target_port=target_port,
            )
            self.assertEqual(adopted.tunnel_id, rec.tunnel_id)
            self.assertEqual(adopted.state, "active")
        finally:
            ptm.close_all()
            stop.set()
            echo.close()


# ========================================================================= REX-28


class TestPortDiscovery(unittest.TestCase):
    """REX-28: Pure /proc/net/tcp* listening port discovery and diff tracking."""

    def test_proc_parser_fixture(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            os.makedirs(os.path.join(td, "net"), exist_ok=True)
            os.makedirs(os.path.join(td, "4321", "fd"), exist_ok=True)
            # 127.0.0.1:3000 -> 0100007F:0BB8, state 0A (LISTEN), inode 98765
            # 0.0.0.0:8080 -> 00000000:1F90, state 01 (ESTABLISHED - ignored)
            with open(os.path.join(td, "net", "tcp"), "w", encoding="utf-8") as fh:
                fh.write(
                    "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n"
                    "   0: 0100007F:0BB8 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 98765 1\n"
                    "   1: 00000000:1F90 0100007F:C350 01 00000000:00000000 00:00000000 00000000  1000        0 55555 1\n"
                )
            with open(os.path.join(td, "4321", "comm"), "w", encoding="utf-8") as fh:
                fh.write("vite-dev\n")
            os.symlink("socket:[98765]", os.path.join(td, "4321", "fd", "7"))

            ports = list_listening_ports_linux(proc_root=td)
            self.assertEqual(len(ports), 1)
            self.assertEqual(ports[0]["port"], 3000)
            self.assertEqual(ports[0]["host"], "127.0.0.1")
            self.assertEqual(ports[0]["pid"], 4321)
            self.assertEqual(ports[0]["process"], "vite-dev")

    def test_live_linux_port_discovery_and_tracker_diff(self) -> None:
        if not os.path.exists("/proc/net/tcp"):
            self.skipTest("/proc/net/tcp unavailable")
        tracker = PortDiscoveryTracker()
        tracker.scan("self")

        srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        srv.bind(("127.0.0.1", 0))
        srv.listen(1)
        port = srv.getsockname()[1]
        try:
            diff1 = tracker.scan("self")
            self.assertTrue(any(p["port"] == port for p in diff1["added"]))
            rt_res = node_runtime.dispatch("ports_list", {})
            self.assertTrue(rt_res["ok"])
            self.assertTrue(any(p["port"] == port for p in rt_res["ports"]))
        finally:
            srv.close()
        diff2 = tracker.scan("self")
        self.assertTrue(any(p["port"] == port for p in diff2["removed"]))


# ========================================================================= REX-29


class TestVirtualSshAuthSock(unittest.TestCase):
    """REX-29: Live virtual SSH_AUTH_SOCK rebinding without restarting open shells."""

    def _start_mock_agent(self, path: str, reply: bytes) -> tuple[socket.socket, threading.Event]:
        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        srv.bind(path)
        srv.listen(8)
        srv.settimeout(0.2)
        stop = threading.Event()

        def _loop() -> None:
            while not stop.is_set():
                try:
                    c, _ = srv.accept()
                except socket.timeout:
                    continue
                except OSError:
                    break
                try:
                    _ = c.recv(1024)
                    c.sendall(reply)
                finally:
                    c.close()

        threading.Thread(target=_loop, daemon=True).start()
        return srv, stop

    def _query_sock(self, sock_path: str) -> bytes:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
            s.settimeout(3.0)
            s.connect(sock_path)
            s.sendall(b"WHO")
            return s.recv(1024)

    def test_dynamic_rebind_and_fallback(self) -> None:
        with tempfile.TemporaryDirectory(dir="/tmp") as td:
            default_sock = os.path.join(td, "default.sock")
            client_sock = os.path.join(td, "client.sock")
            s1, st1 = self._start_mock_agent(default_sock, b"HOST_DEFAULT_AGENT")
            s2, st2 = self._start_mock_agent(client_sock, b"FORWARDED_CLIENT_AGENT")
            ptm = PortTunnelManager(runtime_dir=td, default_ssh_auth_sock=default_sock)
            try:
                vsock = ptm.virtual_ssh_auth_sock("10.0.0.1/kore-dev")
                # 1. Initial connection hits host default agent
                self.assertEqual(self._query_sock(vsock), b"HOST_DEFAULT_AGENT")

                # 2. Live rebind to client agent (same vsock path — zero shell restart!)
                self.assertTrue(ptm.bind_ssh_agent("10.0.0.1/kore-dev", client_sock))
                self.assertEqual(self._query_sock(vsock), b"FORWARDED_CLIENT_AGENT")

                # 3. Unbind smoothly reverts to host default agent
                self.assertTrue(ptm.bind_ssh_agent("10.0.0.1/kore-dev", None))
                self.assertEqual(self._query_sock(vsock), b"HOST_DEFAULT_AGENT")
            finally:
                ptm.close_all()
                st1.set()
                st2.set()
                s1.close()
                s2.close()


# ========================================================================= REX-30


class TestKoreOpenOAuth(unittest.TestCase):
    """REX-30: BROWSER=kore-open OAuth localhost callback auto-tunnel & auto-teardown."""

    def test_oauth_callback_detection(self) -> None:
        cb = detect_oauth_localhost_callback(
            "https://accounts.example.com/oauth2/auth?client_id=abc&redirect_uri=http%3A%2F%2Flocalhost%3A54321%2Fcb"
        )
        self.assertIsNotNone(cb)
        assert cb is not None
        self.assertEqual(cb["port"], 54321)
        self.assertEqual(cb["host"], "localhost")
        self.assertEqual(cb["param_name"], "redirect_uri")

        self.assertIsNone(detect_oauth_localhost_callback("https://docs.example.com/guide"))

    def test_oauth_auto_tunnel_and_auto_teardown_after_callback(self) -> None:
        received_paths: list[str] = []

        class _CbHandler(BaseHTTPRequestHandler):
            def log_message(self, fmt, *args):
                return
            def do_GET(self):
                received_paths.append(self.path)
                body = b"oauth-ok"
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(body)

        cb_srv = ThreadingHTTPServer(("127.0.0.1", 0), _CbHandler)
        cb_port = cb_srv.server_address[1]
        threading.Thread(target=cb_srv.serve_forever, daemon=True).start()

        ptm = PortTunnelManager()
        coord = OAuthTunnelCoordinator(ptm, default_ttl_s=180.0, teardown_delay_s=0.1)
        try:
            oauth_url = f"https://auth.example.com/authorize?redirect_uri=http://localhost:{cb_port}/cb"
            res = coord.handle_open_url(
                "10.0.0.5",
                "kore-dev",
                oauth_url,
                prefer_same_port=False,  # forces fresh ephemeral local port & URL rewrite
            )
            self.assertTrue(res["ok"])
            self.assertTrue(res["oauth_detected"])
            tid = res["tunnel_id"]
            local_port = res["local_port"]
            self.assertNotEqual(local_port, cb_port)
            self.assertIn(f"localhost%3A{local_port}", res["open_url"])

            # Deliver callback through the auto-created ephemeral -L tunnel
            conn = http.client.HTTPConnection("127.0.0.1", local_port, timeout=5)
            conn.request("GET", "/cb?code=test123")
            resp = conn.getresponse()
            self.assertEqual(resp.status, 200)
            self.assertEqual(resp.read(), b"oauth-ok")
            conn.close()

            self.assertEqual(received_paths, ["/cb?code=test123"])

            # Verify automatic teardown shortly after callback completes
            deadline = time.time() + 3.0
            while ptm.get_tunnel(tid).state != "stopped" and time.time() < deadline:  # type: ignore[union-attr]
                time.sleep(0.05)
            self.assertEqual(ptm.get_tunnel(tid).state, "stopped")  # type: ignore[union-attr]
        finally:
            ptm.close_all()
            cb_srv.shutdown()
            cb_srv.server_close()


# ========================================================================= REX-31


class TestAtomicUpload(unittest.TestCase):
    """REX-31: Streaming atomic file upload (>512 KiB), BiDi/ZWSP sanitizer, quota & low-disk refusal."""

    def test_bidi_zwsp_and_traversal_filename_sanitization(self) -> None:
        evil = "../../invoice\u202e\u200bgpn.exe\x00"
        clean = sanitize_filename(evil)
        self.assertNotIn("\u202e", clean)
        self.assertNotIn("\u200b", clean)
        self.assertNotIn("/", clean)
        self.assertNotIn("..", clean)
        self.assertEqual(clean, "invoicegpn.exe")

        with self.assertRaises(ValueError):
            sanitize_filename("\u202e\u200b/..")

    def test_large_streaming_atomic_upload_quota_and_low_disk(self) -> None:
        payload = os.urandom(600 * 1024)  # 600 KiB (> 512 KiB & > 128 KiB MAX_ARG_STRLEN)
        expected_sha = hashlib.sha256(payload).hexdigest()

        with tempfile.TemporaryDirectory() as td:
            mgr = AtomicUploadManager(
                terminal_quota_bytes=1024 * 1024,  # 1 MiB for quota test
                min_free_disk_bytes=MIN_FREE_DISK_BYTES,
                free_disk_fn=lambda _p: 10 * 1024**3,  # pretend 10 GiB free
            )
            res = mgr.save_stream(
                td,
                "report\u202e\u200b.bin",
                io.BytesIO(payload),
                session_key="kore-upload",
                expected_size=len(payload),
                mode=0o640,
                mtime=1700000000.0,
            )
            self.assertTrue(res["ok"])
            self.assertEqual(res["filename"], "report.bin")
            self.assertEqual(res["bytes"], len(payload))
            self.assertEqual(res["sha256"], expected_sha)
            with open(res["remote_path"], "rb") as fh:
                self.assertEqual(hashlib.sha256(fh.read()).hexdigest(), expected_sha)
            st = os.stat(res["remote_path"])
            self.assertEqual(stat.S_IMODE(st.st_mode), 0o640)
            # Zero leftover temp files
            self.assertEqual(os.listdir(td), ["report.bin"])

            # Exceeding per-terminal quota raises ValueError
            with self.assertRaises(ValueError):
                mgr.save_stream(td, "second.bin", payload, session_key="kore-upload")

            # Low free disk (< 2 GiB) raises OSError and refuses upload
            low_mgr = AtomicUploadManager(free_disk_fn=lambda _p: 512 * 1024 * 1024)
            with self.assertRaises(OSError):
                low_mgr.save_stream(td, "denied.bin", b"small", session_key="kore-low")
            self.assertFalse(os.path.exists(os.path.join(td, "denied.bin")))

    def test_kore_agent_streaming_upload_endpoint(self) -> None:
        from urllib.parse import quote

        agent_mod = _load_script_module(
            "t_agent_upload",
            "kore-agent.py",
            {"KORE_AGENT_TOKEN": "tok-upload", "KORE_NODE_IP": "127.0.0.1"},
        )
        srv = ThreadingHTTPServer(("127.0.0.1", 0), agent_mod.Handler)
        srv.daemon_threads = True
        port = srv.server_address[1]
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        try:
            with tempfile.TemporaryDirectory() as td:
                data = b"A" * (520 * 1024)
                conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
                conn.request(
                    "POST",
                    "/upload",
                    body=data,
                    headers={
                        "Host": f"127.0.0.1:{port}",
                        "Authorization": "Bearer tok-upload",
                        "Content-Type": "application/octet-stream",
                        "Content-Length": str(len(data)),
                        "X-Kore-Filename": quote("shot\u202e\u200b.png"),
                        "X-Kore-Cwd": quote(td),
                        "X-Kore-Session": "kore-demo",
                    },
                )
                resp = conn.getresponse()
                body = json.loads(resp.read().decode("utf-8"))
                conn.close()
                self.assertEqual(resp.status, 200)
                self.assertTrue(body["ok"])
                self.assertEqual(body["filename"], "shot.png")
                self.assertEqual(body["bytes"], len(data))
                self.assertEqual(body["sha256"], hashlib.sha256(data).hexdigest())
        finally:
            srv.shutdown()
            srv.server_close()

    def test_node_runtime_chunked_upload_and_commit(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            part1 = b"chunk-one-" * 20000
            part2 = b"chunk-two-" * 20000
            r1 = node_runtime.dispatch("upload_chunk", {
                "cwd": td,
                "filename": "staged\u200b.dat",
                "data_b64": base64.b64encode(part1).decode("ascii"),
                "session_key": "kore-chunk-test",
            })
            self.assertTrue(r1["ok"])
            uid = r1["upload_id"]
            r2 = node_runtime.dispatch("upload_chunk", {
                "upload_id": uid,
                "data_b64": base64.b64encode(part2).decode("ascii"),
            })
            self.assertTrue(r2["ok"])
            rc = node_runtime.dispatch("upload_commit", {"upload_id": uid})
            self.assertTrue(rc["ok"])
            self.assertEqual(rc["filename"], "staged.dat")
            self.assertEqual(rc["sha256"], hashlib.sha256(part1 + part2).hexdigest())


# ========================================================================= REX-32


class TestDevicePolicyAndTemplates(unittest.TestCase):
    """REX-32: Fail-closed Device Policy, strictest merge, systemd & terminfo helpers."""

    def test_jsonc_load_and_fail_closed_security_guards(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            # 1. Valid JSONC policy with 0644 permissions
            good_path = os.path.join(td, "device-policy.jsonc")
            with open(good_path, "w", encoding="utf-8") as fh:
                fh.write(
                    "{\n"
                    "  // Enterprise lock\n"
                    "  \"allow_remote_access\": true,\n"
                    "  \"allow_anonymous\": false, /* never anonymous */\n"
                    "  \"allow_tunnel\": true,\n"
                    "  \"minimum_version\": \"0.9.0\",\n"
                    "  \"allowed_nodes\": [\"10.0.0.1\", \"10.0.0.2\",],\n"
                    "}\n"
                )
            os.chmod(good_path, 0o644)
            pol = load_device_policy(good_path, env={}, require_root_owner=False)
            self.assertEqual(pol.error, "")
            self.assertTrue(pol.enforced)
            self.assertTrue(pol.allow_remote_access)
            self.assertEqual(pol.min_version, "0.9.0")
            self.assertEqual(pol.allowed_nodes, ("10.0.0.1", "10.0.0.2"))

            # 2. Symlink MUST fail closed
            sym_path = os.path.join(td, "symlink-policy.json")
            os.symlink(good_path, sym_path)
            sym_pol = load_device_policy(sym_path, env={}, require_root_owner=False)
            self.assertTrue(sym_pol.is_fail_closed)
            self.assertFalse(sym_pol.allow_remote_access)
            self.assertIn("symlink", sym_pol.error)

            # 3. Group/world-writable MUST fail closed
            writable_path = os.path.join(td, "writable.json")
            with open(writable_path, "w", encoding="utf-8") as fh:
                fh.write('{"allow_remote_access": true}')
            os.chmod(writable_path, 0o664)
            w_pol = load_device_policy(writable_path, env={}, require_root_owner=False)
            self.assertTrue(w_pol.is_fail_closed)
            self.assertFalse(w_pol.allow_remote_access)
            self.assertIn("writable", w_pol.error)

            # 4. Malformed JSON MUST fail closed
            bad_path = os.path.join(td, "bad.json")
            with open(bad_path, "w", encoding="utf-8") as fh:
                fh.write("{not valid json")
            os.chmod(bad_path, 0o644)
            bad_pol = load_device_policy(bad_path, env={}, require_root_owner=False)
            self.assertTrue(bad_pol.is_fail_closed)
            self.assertFalse(bad_pol.allow_remote_access)

    def test_strictest_intersection_merge(self) -> None:
        p1 = DevicePolicy(
            enforced=True,
            allow_remote_access=True,
            allow_anonymous=True,
            allow_resume_trust=True,
            allow_tunnel=True,
            min_version="0.8.0",
            allowed_nodes=("10.0.0.1", "10.0.0.2"),
            websocket_origins=("https://a.example.com", "https://b.example.com"),
        )
        p2 = DevicePolicy(
            enforced=True,
            allow_remote_access=True,
            allow_anonymous=False,
            allow_resume_trust=False,
            allow_tunnel=True,
            min_version="0.9.5",
            allowed_nodes=("10.0.0.2", "10.0.0.3"),
            websocket_origins=("https://b.example.com",),
        )
        merged = merge_device_policies([p1, p2])
        self.assertEqual(merged.error, "")
        self.assertTrue(merged.allow_remote_access)
        self.assertFalse(merged.allow_anonymous)
        self.assertFalse(merged.allow_resume_trust)
        self.assertEqual(merged.min_version, "0.9.5")
        self.assertEqual(merged.allowed_nodes, ("10.0.0.2",))
        self.assertEqual(merged.websocket_origins, ("https://b.example.com",))
        self.assertTrue(version_meets_minimum("0.9.5", merged.min_version))
        self.assertFalse(version_meets_minimum("0.9.0", merged.min_version))

        # Disjoint allowed_nodes restricts remote access to False
        p3 = DevicePolicy(enforced=True, allow_remote_access=True, allowed_nodes=("10.9.9.9",))
        disjoint = merge_device_policies([p1, p3])
        self.assertFalse(disjoint.allow_remote_access)
        self.assertEqual(disjoint.allowed_nodes, ())

    def test_systemd_and_terminfo_templates(self) -> None:
        personal = render_systemd_units("personal")
        self.assertIn("kore-personal.service", personal)
        self.assertIn("Delegate=yes", personal["kore-personal.service"])

        shared = render_systemd_units("shared")
        self.assertIn("kore.socket", shared)
        self.assertIn("SocketMode=0660", shared["kore.socket"])

        login = render_systemd_units("login-server")
        self.assertIn("kore-login-server.service", login)
        self.assertIn("PAMName=kore-login", login["kore-login-server.service"])
        self.assertIn("pam.d/kore-login", login)

        ti = render_xterm_kore_terminfo()
        self.assertIn("xterm-kore", ti)
        self.assertIn("use=xterm-256color", ti)
        ssh_conf = render_ssh_term_downgrade_config()
        self.assertIn("TERM=xterm-256color", ssh_conf)

        # Verify JSONC comment stripper preserves URLs inside strings
        stripped = strip_jsonc_comments('{"url": "https://example.com/a//b"} // trailing')
        self.assertEqual(json.loads(stripped)["url"], "https://example.com/a//b")


class TestNodeRuntimePtySeams(unittest.TestCase):
    """Cross-stream seam check: node_runtime.py <-> NativePtyClient / PtyDaemon."""

    def test_node_runtime_pty_ops_end_to_end(self) -> None:
        from unittest import mock

        captured: list[tuple[str, Any]] = []

        class _FakeClient:
            def __init__(self, runtime_dir: str = "") -> None:
                self.runtime_dir = runtime_dir

            def write_atomic(self, name: str, data: bytes, *, submit: bool = False, bracketed_paste: bool = False) -> int:
                captured.append(("write_atomic", (name, data, submit, bracketed_paste)))
                return len(data) + (1 if submit else 0)

            def resize(self, name: str, cols: int, rows: int, *, pixel_w: int = 0, pixel_h: int = 0, owner: str = "", force: bool = False) -> dict[str, Any]:
                captured.append(("resize", (name, cols, rows, pixel_w, pixel_h, owner, force)))
                return {"ok": True}

            def own_block(self, name: str, *, client_id: str, action: str = "take", cols: int = 0, rows: int = 0, pixel_w: int = 0, pixel_h: int = 0) -> dict[str, Any]:
                captured.append(("own_block", (name, client_id, action, cols, rows, pixel_w, pixel_h)))
                return {"ok": True, "owner_client_id": client_id}

            def close_session(self, name: str, *, undoable_for_secs: int = 60) -> dict[str, Any]:
                captured.append(("close_session", (name, undoable_for_secs)))
                return {"ok": True, "undo_id": "undo_123"}

            def undo_close(self, target: str) -> dict[str, Any]:
                captured.append(("undo_close", target))
                return {"ok": True, "session": {"name": "kore-demo"}}

            def list_undoable(self) -> list[dict[str, Any]]:
                captured.append(("list_undoable", None))
                return [{"undo_id": "undo_123", "name": "kore-demo"}]

            def _rpc(self, req: dict[str, Any], timeout: float = 5.0) -> dict[str, Any]:
                captured.append(("_rpc", req))
                return {"ok": True, "events": [], "truncated": False, "base_seq": 0, "seq": 0}

        with mock.patch.object(node_runtime, "_pty_sock_exists", return_value=True), \
             mock.patch.object(node_runtime, "NativePtyClient", _FakeClient):
            w = node_runtime.dispatch("pty_write", {
                "session": "kore-demo",
                "data_b64": base64.b64encode(b"ls").decode("ascii"),
                "submit": True,
                "bracketed_paste": True,
            })
            self.assertTrue(w["ok"])
            r = node_runtime.dispatch("pty_resize", {
                "session": "kore-demo", "cols": 100, "rows": 30, "pixel_w": 800, "pixel_h": 600,
            })
            self.assertTrue(r["ok"])
            ob = node_runtime.dispatch("pty_own_block", {
                "session": "kore-demo", "client_id": "cli_1", "action": "take",
                "cols": 100, "rows": 30, "pixel_w": 800, "pixel_h": 600,
            })
            self.assertTrue(ob["ok"])
            cl = node_runtime.dispatch("pty_close", {"session": "kore-demo", "undoable_for_secs": 45})
            self.assertTrue(cl["ok"])
            lu = node_runtime.dispatch("pty_list_undoable", {})
            self.assertTrue(lu["ok"])
            self.assertEqual(len(lu["entries"]), 1)
            uc = node_runtime.dispatch("pty_undo_close", {"undo_id": "undo_123"})
            self.assertTrue(uc["ok"])
            es = node_runtime.dispatch("pty_events_since", {"session": "kore-demo", "since_seq": 5})
            self.assertTrue(es["ok"])

        ops = [op for op, _ in captured]
        self.assertEqual(ops, ["write_atomic", "resize", "own_block", "close_session", "list_undoable", "undo_close", "_rpc"])


class TestMultihostSecurityAndRegressionFixes(unittest.TestCase):
    """Regression suite covering every P0/CRIT/HIGH/MED fix across multihost, bridge, agent & runtime."""

    def test_agent_http_pool_rejects_reverse_scheme_and_prunes_idle_sockets(self) -> None:
        pool = AgentHttpPool(max_per_host=4, idle_ttl_s=0.05)
        try:
            with self.assertRaises(ValueError) as ctx:
                pool._parse_target("reverse://10.0.0.2")
            self.assertIn("reverse://", str(ctx.exception))
            with self.assertRaises(ValueError):
                pool._parse_target("ftp://10.0.0.2:21")

            # Seed an idle socket for a departed host and verify prune_idle closes & removes it
            closed_flag: list[bool] = []

            class _FakeConn:
                sock = object()
                timeout = 5.0

                def close(self) -> None:
                    closed_flag.append(True)

            pool._release("http", "10.0.1.9", 8199, _FakeConn())  # type: ignore[arg-type]
            self.assertEqual(pool.stats()["pooled"], 1)
            time.sleep(0.08)
            reaped = pool.prune_idle()
            self.assertEqual(reaped, 1)
            self.assertEqual(pool.stats()["pooled"], 0)
            self.assertEqual(closed_flag, [True])
        finally:
            pool.close_all()

    def test_kore_bridge_routes_reverse_node_via_loopback_proxy_and_file_fallback(self) -> None:
        seen_calls: list[tuple[str, str, dict[str, Any]]] = []

        class _ProxyHandler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, fmt, *args):
                return

            def do_POST(self):
                auth = self.headers.get("Authorization", "")
                n = int(self.headers.get("Content-Length") or 0)
                body = json.loads(self.rfile.read(n).decode("utf-8") or "{}") if n > 0 else {}
                seen_calls.append((self.path, auth, body))
                if self.path.endswith("/exec"):
                    resp = {"stdout": f"proxy-exec:{body.get('cmd')}", "stderr": "", "rc": 0}
                elif self.path.endswith("/runtime"):
                    resp = {"ok": True, "op": body.get("op"), "via": "loopback_proxy"}
                elif self.path.endswith("/ping"):
                    resp = {"ok": True, "node_ip": "10.0.1.2", "via": "loopback_proxy"}
                elif self.path.endswith("/ports"):
                    resp = {"ok": True, "ports": [{"port": 3000}]}
                else:
                    resp = {"ok": False}
                raw = json.dumps(resp).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

        srv = ThreadingHTTPServer(("127.0.0.1", 0), _ProxyHandler)
        srv.daemon_threads = True
        port = srv.server_address[1]
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        try:
            with tempfile.TemporaryDirectory() as td:
                agents_file = os.path.join(td, "agents.json")
                with open(agents_file, "w", encoding="utf-8") as fh:
                    json.dump({
                        "10.0.1.2": {
                            "agent_url": "reverse://10.0.1.2",
                            "transport": "reverse_ws",
                            "last_seen": time.time(),
                        }
                    }, fh)
                # Write fallback reverse_proxy.url file (and unset KORE_REVERSE_PROXY_URL)
                with open(os.path.join(td, "reverse_proxy.url"), "w", encoding="utf-8") as fh:
                    fh.write(f"http://127.0.0.1:{port}\n")

                saved_rp = os.environ.pop("KORE_REVERSE_PROXY_URL", None)
                saved_rd = os.environ.get("KORE_RUNTIME_DIR")
                os.environ["KORE_RUNTIME_DIR"] = td
                try:
                    bridge = _load_script_module(
                        "t_bridge_proxy_fallback",
                        "kore-bridge.py",
                        {
                            "KORE_NODE_IP": "10.0.0.1",
                            "KORE_AGENTS_FILE": agents_file,
                            "KORE_HOSTS_FILE": os.path.join(td, "hosts.json"),
                            "KORE_AGENT_TOKEN": "tok-proxy-42",
                            "KORE_RUNTIME_DIR": td,
                        },
                    )
                    out = bridge.sh("10.0.1.2", "echo proxy", timeout=5)
                    self.assertEqual(out["stdout"], "proxy-exec:echo proxy")
                    rt = bridge.node_runtime_call("10.0.1.2", "pty_list", {}, timeout=5)
                    self.assertEqual(rt.get("via"), "loopback_proxy")
                    pg = bridge.node_ping("10.0.1.2", timeout=5)
                    self.assertTrue(pg["ok"])
                    pt = bridge.node_ports("10.0.1.2", timeout=5)
                    self.assertEqual(pt["ports"][0]["port"], 3000)
                finally:
                    if saved_rp is not None:
                        os.environ["KORE_REVERSE_PROXY_URL"] = saved_rp
                    if saved_rd is None:
                        os.environ.pop("KORE_RUNTIME_DIR", None)
                    else:
                        os.environ["KORE_RUNTIME_DIR"] = saved_rd

            paths = [p for p, _, _ in seen_calls]
            self.assertEqual(
                paths,
                [
                    "/_internal/reverse-agent/10.0.1.2/exec",
                    "/_internal/reverse-agent/10.0.1.2/runtime",
                    "/_internal/reverse-agent/10.0.1.2/ping",
                    "/_internal/reverse-agent/10.0.1.2/ports",
                ],
            )
            for _, auth, _ in seen_calls:
                self.assertEqual(auth, "Bearer tok-proxy-42")
        finally:
            srv.shutdown()
            srv.server_close()

    def test_bridge_kore_read_without_sys_modules_and_start_command_and_exit_code(self) -> None:
        from unittest import mock

        with tempfile.TemporaryDirectory() as td:
            bridge = _load_script_module(
                "t_bridge_not_in_sys_modules",
                "kore-bridge.py",
                {
                    "KORE_NODE_IP": "10.0.0.1",
                    "KORE_AGENTS_FILE": os.path.join(td, "agents.json"),
                    "KORE_HOSTS_FILE": os.path.join(td, "hosts.json"),
                    "KORE_REGISTRY": os.path.join(td, "sessions.json"),
                },
            )
            # Confirm module is NOT registered in sys.modules (reproduces koreops_bridge bug)
            self.assertNotIn("t_bridge_not_in_sys_modules", sys.modules)

            captured_pty_create: dict[str, Any] = {}

            def _fake_rt(node_ip: str, op: str, params=None, timeout: int = 30):
                if op == "pty_create":
                    captured_pty_create.update(params or {})
                    return {"ok": True, "session": {"name": "kore-cmd1", "node_ip": node_ip, "status": "running"}}
                if op == "pty_read":
                    return {"ok": True, "status": "running", "text": "HELLO_NATIVE_PTY"}
                if op == "list_extra_sessions":
                    return {
                        "ok": True,
                        "structured": [],
                        "native_pty": [
                            {"name": "kore-cmd1", "provider": "shell", "status": "exited", "exit_code": 42}
                        ],
                    }
                return {"ok": False}

            with mock.patch.object(bridge, "node_runtime_call", side_effect=_fake_rt), \
                 mock.patch.object(bridge, "has_session", return_value=False):
                # 1. kore_start forwards command through to pty_create
                st_res = bridge.kore_start(
                    "10.0.0.1", "cmd1", cwd=td, provider="shell", runtime="native-pty", command="sh -c 'exit 42'"
                )
                self.assertTrue(st_res["ok"])
                self.assertEqual(captured_pty_create.get("command"), "sh -c 'exit 42'")

                # 2. kore_read succeeds without KeyError on sys.modules[__name__]
                rd = bridge.kore_read("10.0.0.1", "cmd1", lines=50)
                self.assertTrue(rd["ok"])
                self.assertEqual(rd["runtime"], "native-pty")
                self.assertEqual(rd["output"], "HELLO_NATIVE_PTY")

                # 3. kore_status returns alive=False and real exit_code=42
                ks = bridge.kore_status("10.0.0.1", "cmd1")
                self.assertTrue(ks["ok"])
                self.assertEqual(ks["runtime"], "native-pty")
                self.assertFalse(ks["alive"])
                self.assertEqual(ks["exit_code"], 42)
                self.assertEqual(ks["state"], "dead")

    def test_node_runtime_canonical_socket_node_ip_ssh_sock_and_new_rpcs(self) -> None:
        from unittest import mock

        captured_specs: list[Any] = []
        captured_calls: list[tuple[str, Any]] = []

        class _FakeMeta:
            def to_dict(self) -> dict[str, Any]:
                return {"name": "kore-r1", "node_ip": "127.0.0.1", "status": "running"}

        class _FakeBackend:
            def create(self, spec: Any) -> _FakeMeta:
                captured_specs.append(spec)
                return _FakeMeta()

        class _FakeClient:
            def __init__(self, runtime_dir: str = "") -> None:
                self.runtime_dir = runtime_dir

            def snapshot(self, name: str, *, compress: bool = True, fmt: str = "wire") -> dict[str, Any]:
                captured_calls.append(("snapshot", (name, compress, fmt)))
                return {"ok": True, "viewport": "", "scrollback": "", "seq": 3, "mode_bits": 0x20}

            def format_slice(self, name: str, **kw: Any) -> dict[str, Any]:
                captured_calls.append(("format_slice", (name, kw)))
                return {"ok": True, "text": "slice"}

            def blob_read(self, blob_id: str, *, offset: int = 0, max_bytes: int = 65536) -> dict[str, Any]:
                captured_calls.append(("blob_read", (blob_id, offset, max_bytes)))
                return {"ok": True, "data": "abc"}

            def client_disconnect(self, client_id: str, *, grace_s: float = 60.0) -> dict[str, Any]:
                captured_calls.append(("client_disconnect", (client_id, grace_s)))
                return {"ok": True}

            def client_reconnect(self, client_id: str) -> dict[str, Any]:
                captured_calls.append(("client_reconnect", client_id))
                return {"ok": True}

        with tempfile.TemporaryDirectory(dir="/tmp") as td:
            ptm = PortTunnelManager(runtime_dir=td, default_ssh_auth_sock="")
            try:
                with mock.patch.dict(os.environ, {"KORE_NODE_IP": "10.0.1.5", "KORE_RUNTIME_DIR": td}), \
                     mock.patch.object(node_runtime, "get_pty_backend", return_value=_FakeBackend()), \
                     mock.patch.object(node_runtime, "_pty_sock_exists", return_value=True), \
                     mock.patch.object(node_runtime, "NativePtyClient", _FakeClient), \
                     mock.patch("kore.multihost.port_tunnel.get_port_tunnel_manager", return_value=ptm):
                    # pty_create stamps real KORE_NODE_IP, converts string command, injects virtual SSH_AUTH_SOCK
                    cr = node_runtime.dispatch("pty_create", {
                        "name": "r1",
                        "cwd": td,
                        "command": "echo hi && exit 7",
                        "virtual_ssh_agent": True,
                    })
                    self.assertTrue(cr["ok"])
                    self.assertEqual(cr["session"]["node_ip"], "10.0.1.5")
                    self.assertEqual(captured_specs[0].command, ["/bin/sh", "-c", "echo hi && exit 7"])
                    self.assertTrue(captured_specs[0].env["SSH_AUTH_SOCK"].endswith(".sock"))
                    self.assertEqual(captured_specs[0].env["KORE_NODE_IP"], "10.0.1.5")

                    # New PtyDaemon dispatch ops
                    self.assertTrue(node_runtime.dispatch("pty_snapshot", {"session": "kore-r1"})["ok"])
                    self.assertTrue(node_runtime.dispatch("pty_format_slice", {"session": "kore-r1", "lines": 50})["ok"])
                    self.assertTrue(node_runtime.dispatch("pty_blob_read", {"blob_id": "b1", "offset": 4})["ok"])
                    self.assertTrue(node_runtime.dispatch("pty_client_disconnect", {"client_id": "c1", "grace_s": 30})["ok"])
                    self.assertTrue(node_runtime.dispatch("pty_client_reconnect", {"client_id": "c1"})["ok"])
            finally:
                ptm.close_all()

        self.assertEqual(
            [op for op, _ in captured_calls],
            ["snapshot", "format_slice", "blob_read", "client_disconnect", "client_reconnect"],
        )

    def test_device_policy_always_intersects_system_fails_closed_on_missing_disjoint_and_no_fd_leak(self) -> None:
        from kore.multihost.device_policy import DENY_ALL_ORIGIN

        with tempfile.TemporaryDirectory() as td:
            sys_pol = os.path.join(td, "etc-policy.json")
            env_pol = os.path.join(td, "env-policy.json")
            with open(sys_pol, "w", encoding="utf-8") as fh:
                json.dump({
                    "allow_remote_access": False,
                    "allow_tunnel": True,
                    "websocket_origins": ["https://corp.example.com"],
                }, fh)
            os.chmod(sys_pol, 0o644)
            with open(env_pol, "w", encoding="utf-8") as fh:
                json.dump({
                    "allow_remote_access": True,
                    "allow_tunnel": False,
                    "websocket_origins": ["https://corp.example.com"],
                }, fh)
            os.chmod(env_pol, 0o644)

            # 1. System policy ALWAYS intersected even when KORE_DEVICE_POLICY_PATH is set
            pol = load_device_policy(
                env={"KORE_DEVICE_POLICY_PATH": env_pol},
                require_root_owner=False,
                default_paths=(sys_pol,),
            )
            self.assertEqual(pol.error, "")
            self.assertFalse(pol.allow_remote_access)
            self.assertFalse(pol.allow_tunnel)

            # 2. Missing KORE_DEVICE_POLICY_PATH FAILS CLOSED (never bypasses / fails open!)
            missing = load_device_policy(
                env={"KORE_DEVICE_POLICY_PATH": os.path.join(td, "does-not-exist.json")},
                require_root_owner=False,
                default_paths=(sys_pol,),
            )
            self.assertTrue(missing.is_fail_closed)
            self.assertIn("missing", missing.error)
            self.assertFalse(missing.allow_remote_access)

            # 3. Disjoint websocket_origins MUST NOT collapse to () (unrestricted)
            p_a = DevicePolicy(enforced=True, websocket_origins=("https://a.example.com",))
            p_b = DevicePolicy(enforced=True, websocket_origins=("https://b.example.com",))
            disj = merge_device_policies([p_a, p_b])
            self.assertEqual(disj.websocket_origins, (DENY_ALL_ORIGIN,))
            self.assertTrue(disj.is_fail_closed)
            self.assertNotEqual(disj.websocket_origins, ())

            # 4. Oversized policy file fails closed without leaking file descriptors
            big_path = os.path.join(td, "oversized.json")
            with open(big_path, "w", encoding="utf-8") as fh:
                fh.write(" " * (300 * 1024))
            os.chmod(big_path, 0o644)
            fd_before = len(os.listdir("/proc/self/fd")) if os.path.isdir("/proc/self/fd") else 0
            for _ in range(10):
                bp = load_device_policy(big_path, env={}, require_root_owner=False)
                self.assertTrue(bp.is_fail_closed)
            if os.path.isdir("/proc/self/fd"):
                fd_after = len(os.listdir("/proc/self/fd"))
                self.assertLessEqual(fd_after - fd_before, 1)

    def test_reverse_ws_security_idle_tap_stop_duplicate_hello_and_empty_token_fail_closed(self) -> None:
        hub = ReverseAgentHub()
        expected_holder = {"tok": ""}

        class _SecWsHandler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, fmt, *args):
                return

            def do_GET(self):
                if self.path.startswith("/ws/agent"):
                    handle_agent_ws_upgrade(self, expected_token=expected_holder["tok"], hub=hub)
                    return
                self.send_response(404)
                self.end_headers()

        srv = ThreadingHTTPServer(("127.0.0.1", 0), _SecWsHandler)
        srv.daemon_threads = True
        port = srv.server_address[1]
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        try:
            # 1. Empty expected_token FAILS CLOSED with 401
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
            conn.request("GET", "/ws/agent", headers={"Upgrade": "websocket", "Sec-WebSocket-Key": "dGhlIHNhbXBsZSBub25jZQ=="})
            resp = conn.getresponse()
            resp.read()
            self.assertEqual(resp.status, 401)
            conn.close()

            # 2. Non-ASCII Authorization token returns 401 cleanly (no TypeError)
            expected_holder["tok"] = "ascii-secret-token"
            raw_s = socket.create_connection(("127.0.0.1", port), timeout=5)
            try:
                raw_s.sendall(
                    b"GET /ws/agent HTTP/1.1\r\n"
                    b"Host: 127.0.0.1\r\n"
                    b"Upgrade: websocket\r\n"
                    b"Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
                    + "Authorization: Bearer 密钥token\r\n\r\n".encode("utf-8")
                )
                first_line = raw_s.recv(512).split(b"\r\n", 1)[0]
                self.assertIn(b"401", first_line)
            finally:
                raw_s.close()

            # 3. Idle open_tap yields heartbeat and exits immediately when stop_ev is set (no thread leak)
            stop_client = threading.Event()

            def _quiet_tap(_sid: str, _req: dict[str, Any], _emit, stop_ev: threading.Event) -> None:
                stop_ev.wait(10.0)

            cli = ReverseAgentClient(
                f"http://127.0.0.1:{port}",
                token="ascii-secret-token",
                node_ip="10.0.2.1",
                tap_handler=_quiet_tap,
            )
            t = threading.Thread(target=cli.run_forever, args=(stop_client,), daemon=True)
            t.start()
            try:
                deadline = time.time() + 5.0
                while not hub.has_node("10.0.2.1") and time.time() < deadline:
                    time.sleep(0.02)
                self.assertTrue(hub.has_node("10.0.2.1"))

                tap_stop = threading.Event()
                gen = hub.open_tap("10.0.2.1", "kore-idle", idle_timeout=0.1, stop_ev=tap_stop)
                hb = next(gen)
                self.assertEqual(hb, ("h", 0, ""))
                tap_stop.set()
                t0 = time.monotonic()
                rest = list(gen)
                self.assertEqual(rest, [])
                self.assertLess(time.monotonic() - t0, 1.0)

                # 4. Duplicate agent_hello with new node_ip cleans up stale hub entry
                cli.send_json({"t": "agent_hello", "node_ip": "10.0.2.2", "hostname": "renamed"})
                deadline = time.time() + 3.0
                while not hub.has_node("10.0.2.2") and time.time() < deadline:
                    time.sleep(0.02)
                self.assertTrue(hub.has_node("10.0.2.2"))
                self.assertFalse(hub.has_node("10.0.2.1"))

                # 5. ReverseTunnelStream RX overflow closes tunnel non-blockingly
                rconn = hub.get("10.0.2.2")
                assert rconn is not None
                from kore.multihost.reverse_ws import ReverseTunnelStream
                st = ReverseTunnelStream(rconn, "tun_overflow_test")
                rconn._tunnels["tun_overflow_test"] = st
                t0 = time.monotonic()
                for _ in range(300):
                    st._feed_data(b"X" * 64)
                self.assertLess(time.monotonic() - t0, 0.5)
                self.assertTrue(st._closed)
                self.assertNotIn("tun_overflow_test", rconn._tunnels)
            finally:
                stop_client.set()
                cli.close()
                t.join(timeout=3.0)
        finally:
            srv.shutdown()
            srv.server_close()

    def test_kore_open_upload_id_validation_symlink_refusal_bidi_and_staged_ttl_reap(self) -> None:
        # U+00AD and U+2060 stripped
        self.assertEqual(sanitize_filename("re\u00adport\u2060.txt"), "report.txt")

        with tempfile.TemporaryDirectory() as td:
            mgr = AtomicUploadManager(
                terminal_quota_bytes=1024,
                min_free_disk_bytes=1,
                free_disk_fn=lambda _p: 10 * 1024**3,
                staged_ttl_s=0.05,
            )
            # Invalid upload_ids rejected
            for bad_id in ("../../etc/passwd", "bad/id", "has space", "a" * 65):
                with self.assertRaises(ValueError):
                    mgr.upload_chunk(upload_id=bad_id, dest_dir=td, filename="ok.txt", data=b"x")

            # Pre-existing symlink at staging tmp_path MUST fail (O_EXCL | O_NOFOLLOW)
            target = os.path.join(td, "victim.txt")
            with open(target, "w", encoding="utf-8") as fh:
                fh.write("ORIGINAL")
            os.symlink(target, os.path.join(td, ".kore-upload.symtest.tmp"))
            with self.assertRaises(OSError):
                mgr.upload_chunk(upload_id="symtest", dest_dir=td, filename="ok.txt", data=b"PWN")
            with open(target, encoding="utf-8") as fh:
                self.assertEqual(fh.read(), "ORIGINAL")

            # Staged upload TTL expiry reaps orphaned tmp file and frees reserved quota
            r1 = mgr.upload_chunk(dest_dir=td, filename="orphan.bin", data=b"A" * 800, session_key="s1")
            uid = r1["upload_id"]
            tmp_file = os.path.join(td, f".kore-upload.{uid}.tmp")
            self.assertTrue(os.path.exists(tmp_file))
            self.assertEqual(stat.S_IMODE(os.stat(tmp_file).st_mode), 0o600)
            # Quota is reserved before commit (second 400B upload exceeds 1024B cap)
            with self.assertRaises(ValueError):
                mgr.save_stream(td, "second.bin", b"B" * 400, session_key="s1")
            time.sleep(0.08)
            reaped = mgr.reap_expired_staged()
            self.assertEqual(reaped, 1)
            self.assertFalse(os.path.exists(tmp_file))
            # Reserved quota freed after reap
            ok2 = mgr.save_stream(td, "second.bin", b"B" * 400, session_key="s1")
            self.assertTrue(ok2["ok"])

    def test_ssh_bootstrap_rejects_injection_and_uses_dash_dash_and_private_staging(self) -> None:
        # Reject leading '-' even after ssh://
        for bad_uri in ("ssh://-F.evil", "ssh://-oProxyCommand=id@10.0.0.2", "ssh://user@-host"):
            with self.assertRaises(ValueError):
                build_ssh_command(bad_uri)
        # Reject CR/LF/NUL in server_url / agent_token
        with self.assertRaises(ValueError):
            build_bootstrap_plan("ssh://alice@10.0.0.5", server_url="https://x\nKORE_ENV_EOF\nid", agent_token="tok")
        with self.assertRaises(ValueError):
            bootstrap_remote_host("ssh://alice@10.0.0.5", server_url="https://x", agent_token="tok\x00bad", dry_run=True)

        # Verify '--' precedes target in ssh argv
        cmd = build_ssh_command("ssh://alice@10.0.0.5:2222")
        dd_idx = cmd.index("--")
        self.assertEqual(cmd[dd_idx + 1], "alice@10.0.0.5")

        # Verify plan stages under private 0700 ~/.kore/staging (not /tmp)
        plan = build_bootstrap_plan(
            "ssh://alice@10.0.0.5",
            server_url="https://kore.example.com",
            agent_token="tok",
            offline_tarball="/tmp/kore-offline.tar.gz",
        )
        joined = "\n".join(plan)
        self.assertIn(".kore/staging", joined)
        self.assertNotIn("-> alice@10.0.0.5:/tmp/", joined)

    def test_port_tunnel_no_umask_reverse_r_tcp_hub_callbacks_and_stopped_ttl(self) -> None:
        from unittest import mock

        # 1. VirtualSshAgentProxy.start MUST NOT call process-global os.umask
        with tempfile.TemporaryDirectory(dir="/tmp") as td:
            ptm = PortTunnelManager(runtime_dir=td, stopped_ttl_s=0.05)
            try:
                with mock.patch("os.umask", side_effect=AssertionError("os.umask must not be called")):
                    vsock = ptm.virtual_ssh_auth_sock("10.0.0.1/kore-umask-test")
                self.assertEqual(stat.S_IMODE(os.stat(vsock).st_mode), 0o600)
                self.assertEqual(stat.S_IMODE(os.stat(os.path.dirname(vsock)).st_mode), 0o700)
            finally:
                ptm.close_all()

        # 2. Real -R TCP reverse forwarding over ReverseAgentHub + away/active lifecycle callbacks + stopped TTL
        local_echo = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        local_echo.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        local_echo.bind(("127.0.0.1", 0))
        local_echo_port = local_echo.getsockname()[1]
        local_echo.listen(4)
        echo_stop = threading.Event()

        def _local_echo_loop() -> None:
            local_echo.settimeout(0.2)
            while not echo_stop.is_set():
                try:
                    c, _ = local_echo.accept()
                except socket.timeout:
                    continue
                except OSError:
                    break
                try:
                    d = c.recv(4096)
                    if d:
                        c.sendall(b"REV_R:" + d)
                finally:
                    c.close()

        threading.Thread(target=_local_echo_loop, daemon=True).start()

        hub = ReverseAgentHub()

        class _RevRHandler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"
            def log_message(self, fmt, *args):
                return
            def do_GET(self):
                if self.path.startswith("/ws/agent"):
                    handle_agent_ws_upgrade(self, expected_token="tok-rev-r", hub=hub)

        srv = ThreadingHTTPServer(("127.0.0.1", 0), _RevRHandler)
        srv.daemon_threads = True
        ws_port = srv.server_address[1]
        threading.Thread(target=srv.serve_forever, daemon=True).start()

        ptm = PortTunnelManager(reverse_hub=hub, stopped_ttl_s=0.05)
        stop_cli = threading.Event()
        cli = ReverseAgentClient(
            f"http://127.0.0.1:{ws_port}",
            token="tok-rev-r",
            node_ip="10.0.2.7",
            backoff_base_s=0.05,
            backoff_max_s=0.1,
        )
        ct = threading.Thread(target=cli.run_forever, args=(stop_cli,), daemon=True)
        ct.start()
        try:
            deadline = time.time() + 5.0
            while not hub.has_node("10.0.2.7") and time.time() < deadline:
                time.sleep(0.02)
            self.assertTrue(hub.has_node("10.0.2.7"))

            rec = ptm.create_tunnel(
                "10.0.2.7",
                direction="R",
                bind_port=0,
                target_host="127.0.0.1",
                target_port=local_echo_port,
                owner_session="kore-rev-s1",
            )
            self.assertGreater(rec.bind_port, 0)
            with socket.create_connection(("127.0.0.1", rec.bind_port), timeout=5.0) as c:
                c.sendall(b"hello-r")
                self.assertEqual(c.recv(1024), b"REV_R:hello-r")

            # Disconnect node -> ReverseAgentHub callback marks tunnel "away", reconnect marks "active"
            old_conn = hub.get("10.0.2.7")
            assert old_conn is not None
            old_conn.close()
            deadline = time.time() + 3.0
            while ptm.get_tunnel(rec.tunnel_id).state != "away" and time.time() < deadline:  # type: ignore[union-attr]
                time.sleep(0.02)
            self.assertIn(ptm.get_tunnel(rec.tunnel_id).state, ("away", "active"))  # type: ignore[union-attr]
            # Wait for client auto-reconnect -> back to active
            deadline = time.time() + 5.0
            while not (hub.has_node("10.0.2.7") and ptm.get_tunnel(rec.tunnel_id).state == "active") and time.time() < deadline:  # type: ignore[union-attr]
                time.sleep(0.02)
            self.assertEqual(ptm.get_tunnel(rec.tunnel_id).state, "active")  # type: ignore[union-attr]

            # Orphan session tunnels helper
            self.assertEqual(ptm.orphan_session_tunnels("kore-rev-s1"), 1)
            self.assertEqual(ptm.get_tunnel(rec.tunnel_id).state, "orphaned")  # type: ignore[union-attr]

            # Close & verify TTL eviction
            ptm.close_tunnel(rec.tunnel_id)
            time.sleep(0.08)
            self.assertGreaterEqual(ptm.prune_stopped(), 1)
            self.assertIsNone(ptm.get_tunnel(rec.tunnel_id))
        finally:
            ptm.close_all()
            stop_cli.set()
            cli.close()
            ct.join(timeout=3.0)
            srv.shutdown()
            srv.server_close()
            echo_stop.set()
            local_echo.close()

    def test_kore_agent_security_guards_content_length_policy_reverse_upload_and_pyproject(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            agent_mod = _load_script_module(
                "t_agent_sec",
                "kore-agent.py",
                {
                    "KORE_AGENT_TOKEN": "tok-sec-agent",
                    "KORE_NODE_IP": "10.0.2.8",
                    "KORE_RUNTIME_DIR": td,
                },
            )
            srv = ThreadingHTTPServer(("127.0.0.1", 0), agent_mod.Handler)
            srv.daemon_threads = True
            port = srv.server_address[1]
            threading.Thread(target=srv.serve_forever, daemon=True).start()
            try:
                # 1. Missing Host header on HTTP/1.1 rejected with 403
                raw_s = socket.create_connection(("127.0.0.1", port), timeout=5)
                try:
                    raw_s.sendall(b"GET /ping HTTP/1.1\r\nAuthorization: Bearer tok-sec-agent\r\n\r\n")
                    line = raw_s.recv(512).split(b"\r\n", 1)[0]
                    self.assertIn(b"403", line)
                finally:
                    raw_s.close()

                # 2. Arbitrary *.ts.net Host rejected with 403
                c_ts = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
                c_ts.request("GET", "/ping", headers={"Host": "attacker.tail999.ts.net", "Authorization": "Bearer tok-sec-agent"})
                r_ts = c_ts.getresponse()
                r_ts.read()
                self.assertEqual(r_ts.status, 403)
                c_ts.close()

                # 3. Non-ASCII Bearer token returns 401 cleanly (no TypeError)
                raw_s2 = socket.create_connection(("127.0.0.1", port), timeout=5)
                try:
                    raw_s2.sendall(
                        f"GET /ping HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n".encode("ascii")
                        + "Authorization: Bearer 令牌\r\n\r\n".encode("utf-8")
                    )
                    line2 = raw_s2.recv(512).split(b"\r\n", 1)[0]
                    self.assertIn(b"401", line2)
                finally:
                    raw_s2.close()

                # 4. Oversized Content-Length on /exec rejected with 413
                c_big = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
                c_big.putrequest("POST", "/exec")
                c_big.putheader("Host", f"127.0.0.1:{port}")
                c_big.putheader("Authorization", "Bearer tok-sec-agent")
                c_big.putheader("Content-Type", "application/json")
                c_big.putheader("Content-Length", str(32 * 1024 * 1024))
                c_big.endheaders()
                r_big = c_big.getresponse()
                r_big.read()
                self.assertEqual(r_big.status, 413)
                c_big.close()

                # 5. Reverse upload RPC accepts both "session_key" and "session"
                up_res = agent_mod._reverse_rpc_dispatch("upload", {
                    "cwd": td,
                    "filename": "rev_up.bin",
                    "data_b64": base64.b64encode(b"payload123").decode("ascii"),
                    "session_key": "10.0.2.8/kore-s1",
                })
                self.assertTrue(up_res["ok"])
                self.assertEqual(up_res["bytes"], 10)

                # 6. DevicePolicy fail-closed blocks HTTP & reverse RPC
                saved_pol = os.environ.get("KORE_DEVICE_POLICY_PATH")
                os.environ["KORE_DEVICE_POLICY_PATH"] = os.path.join(td, "missing-policy.json")
                try:
                    c_pol = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
                    c_pol.request("GET", "/ping", headers={"Host": f"127.0.0.1:{port}", "Authorization": "Bearer tok-sec-agent"})
                    r_pol = c_pol.getresponse()
                    r_pol.read()
                    self.assertEqual(r_pol.status, 403)
                    c_pol.close()

                    rpc_pol = agent_mod._reverse_rpc_dispatch("ping", {})
                    self.assertFalse(rpc_pol["ok"])
                    self.assertIn("device policy", rpc_pol["error"])
                finally:
                    if saved_pol is None:
                        os.environ.pop("KORE_DEVICE_POLICY_PATH", None)
                    else:
                        os.environ["KORE_DEVICE_POLICY_PATH"] = saved_pol
            finally:
                srv.shutdown()
                srv.server_close()

        # 7. pyproject.toml registers kore-open console script
        pyproject_path = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "pyproject.toml")
        with open(pyproject_path, encoding="utf-8") as fh:
            pyproject_txt = fh.read()
        self.assertIn('kore-open = "kore.multihost.kore_open:main"', pyproject_txt)

    def test_kore_agent_beat_uses_ssl_context_and_reverse_status_waits_for_connect(self) -> None:
        from unittest import mock

        with tempfile.TemporaryDirectory() as td:
            agent_mod = _load_script_module(
                "t_agent_tls_status",
                "kore-agent.py",
                {
                    "KORE_AGENT_TOKEN": "tok-tls-stat",
                    "KORE_NODE_IP": "10.0.2.9",
                    "KORE_RUNTIME_DIR": td,
                    "KORE_BRIDGE_URL": "https://127.0.0.1:19999",
                },
            )
            # 1. _register_via_bridge invokes build_ssl_context for https:// bridge URLs
            ssl_called: list[bool] = []
            real_mh = agent_mod._load_multihost()
            real_build = real_mh.build_ssl_context

            def _spy_ssl(*args: Any, **kwargs: Any):
                ssl_called.append(True)
                return real_build(*args, **kwargs)

            class _DummyResp:
                def __enter__(self):
                    return self
                def __exit__(self, *a):
                    return None
                def read(self) -> bytes:
                    return b'{"ok":true,"reachable":true}'

            class _DummyOpener:
                def open(self, _req, timeout=10):
                    return _DummyResp()

            with mock.patch.object(real_mh, "build_ssl_context", side_effect=_spy_ssl), \
                 mock.patch("urllib.request.build_opener", return_value=_DummyOpener()):
                ans = agent_mod._register_via_bridge({"agent_url": "https://10.0.2.9:8199"})
                self.assertTrue(ans.get("ok"))
                self.assertTrue(ssl_called)

            # 2. _run_reverse_mode writes ok=False BEFORE connecting, and ok=True ONLY after connect
            recorded_statuses: list[dict[str, Any]] = []
            orig_write = agent_mod._write_status

            def _spy_status(**kw: Any) -> None:
                recorded_statuses.append(dict(kw))
                orig_write(**kw)

            class _FakeRevClient:
                def __init__(self, *args: Any, on_connect=None, **kwargs: Any) -> None:
                    self._on_connect = on_connect

                def run_forever(self, stop: threading.Event, *, on_disconnect=None) -> int:
                    # Before connect callback fires, status MUST NOT yet be ok=True
                    assert recorded_statuses and recorded_statuses[-1]["ok"] is False
                    if self._on_connect:
                        self._on_connect()
                    return 0

            with mock.patch.object(agent_mod, "_write_status", side_effect=_spy_status), \
                 mock.patch.object(agent_mod, "install_hooks", return_value=True), \
                 mock.patch.object(real_mh, "ReverseAgentClient", _FakeRevClient):
                rc = agent_mod._run_reverse_mode("http://127.0.0.1:18198", "tok-tls-stat", threading.Event())
                self.assertEqual(rc, 0)
            self.assertEqual([s["ok"] for s in recorded_statuses[:2]], [False, True])
            self.assertEqual(recorded_statuses[0]["state"], "connecting")
            self.assertEqual(recorded_statuses[1]["state"], "connected")

    def test_pass2_upload_path_denylist_host_registry_reload_roster_entities_and_l6_l7(self) -> None:
        from unittest import mock

        with tempfile.TemporaryDirectory() as td:
            # 1. H-R1: AtomicUploadManager refuses secret/system dirs, KORE_FS_DENY, and sensitive filenames
            mgr = AtomicUploadManager(
                terminal_quota_bytes=1024 * 1024,
                min_free_disk_bytes=1,
                free_disk_fn=lambda _p: 10 * 1024**3,
            )
            for sub in (".ssh", ".aws", ".kore", ".gnupg", os.path.join(".config", "systemd")):
                d = os.path.join(td, sub)
                os.makedirs(d, exist_ok=True)
                with self.assertRaises(PermissionError):
                    mgr.save_stream(d, "ok.txt", b"data")
                with self.assertRaises(PermissionError):
                    mgr.upload_chunk(dest_dir=d, filename="ok.txt", data=b"data")
            for sys_dir in ("/etc", "/proc", "/sys"):
                with self.assertRaises(PermissionError):
                    mgr.save_stream(sys_dir, "ok.txt", b"data")
            for bad_fname in ("authorized_keys", ".token", "device-policy.json"):
                with self.assertRaises(PermissionError):
                    mgr.save_stream(td, bad_fname, b"data")
            deny_dir = os.path.join(td, "denied_custom")
            os.makedirs(deny_dir, exist_ok=True)
            with mock.patch.dict(os.environ, {"KORE_FS_DENY": deny_dir}):
                with self.assertRaises(PermissionError):
                    mgr.save_stream(deny_dir, "ok.txt", b"data")

            # Direct HTTP /upload on kore-agent returns 403 for denied destination
            agent_mod = _load_script_module(
                "t_agent_deny_upload",
                "kore-agent.py",
                {"KORE_AGENT_TOKEN": "tok-deny", "KORE_NODE_IP": "10.0.3.2", "KORE_RUNTIME_DIR": td},
            )
            srv = ThreadingHTTPServer(("127.0.0.1", 0), agent_mod.Handler)
            srv.daemon_threads = True
            port = srv.server_address[1]
            threading.Thread(target=srv.serve_forever, daemon=True).start()
            try:
                from urllib.parse import quote
                ssh_dir = os.path.join(td, ".ssh")
                conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
                conn.request(
                    "POST",
                    "/upload",
                    body=b"ssh-rsa AAA",
                    headers={
                        "Host": f"127.0.0.1:{port}",
                        "Authorization": "Bearer tok-deny",
                        "Content-Type": "application/octet-stream",
                        "Content-Length": "11",
                        "X-Kore-Filename": quote("authorized_keys"),
                        "X-Kore-Cwd": quote(ssh_dir),
                    },
                )
                resp = conn.getresponse()
                resp.read()
                self.assertEqual(resp.status, 403)
                conn.close()
            finally:
                srv.shutdown()
                srv.server_close()

            # 2. P1 HostRegistry auto-reloads on mtime_ns/size change across processes
            hosts_path = os.path.join(td, "hosts.json")
            reg_writer = HostRegistry(hosts_path)
            reg_reader = HostRegistry(hosts_path)
            reg_writer.put_host("worker-a", ["http://10.0.3.3:8199"], node_ip="10.0.3.3")
            self.assertFalse(reg_reader.is_suspended("10.0.3.3"))
            reg_writer.suspend_host("10.0.3.3")
            self.assertTrue(reg_reader.is_suspended("10.0.3.3"))
            reg_writer.resume_host("10.0.3.3")
            self.assertFalse(reg_reader.is_suspended("10.0.3.3"))

            # 3. P2 REX-01: kore_list stamps canonical entity_id & block_type on tmux + structured rows
            bridge = _load_script_module(
                "t_bridge_entities",
                "kore-bridge.py",
                {
                    "KORE_NODE_IP": "10.0.3.1",
                    "KORE_AGENTS_FILE": os.path.join(td, "agents.json"),
                    "KORE_HOSTS_FILE": hosts_path,
                    "KORE_REGISTRY": os.path.join(td, "sessions.json"),
                    "KORE_RUNTIME_DIR": td,
                },
            )
            fake_tmux_out = "kore-t1\t1\t1\tbash\t/tmp\t%1\t1234\ttitle\n"
            fake_extra = {
                "ok": True,
                "structured": [{"name": "kore-s1", "provider": "agy", "cwd": "/tmp", "state": "idle"}],
                "native_pty": [{"name": "kore-p1", "provider": "shell", "cwd": "/tmp", "status": "running"}],
            }
            with mock.patch.object(bridge, "sh", return_value={"stdout": fake_tmux_out, "stderr": "", "rc": 0}), \
                 mock.patch.object(bridge, "node_hook_states", return_value={}), \
                 mock.patch.object(bridge, "capture", return_value="$ "), \
                 mock.patch.object(bridge, "node_runtime_call", return_value=fake_extra):
                res = bridge.kore_list("10.0.3.1", with_summary=False)
            by_name = {s["name"]: s for s in res["sessions"]}
            self.assertTrue(by_name["kore-t1"]["entity_id"].startswith("session:"))
            self.assertEqual(by_name["kore-t1"]["block_type"], "terminal")
            self.assertTrue(by_name["kore-s1"]["entity_id"].startswith("session:"))
            self.assertEqual(by_name["kore-s1"]["block_type"], "chat")
            self.assertTrue(by_name["kore-p1"]["entity_id"].startswith("session:"))
            self.assertEqual(by_name["kore-p1"]["block_type"], "terminal")

            # 4. L-6: 2nd agent_hello changing node_ip to a disallowed node is rejected by DevicePolicy
            pol_file = os.path.join(td, "policy-l6.json")
            with open(pol_file, "w", encoding="utf-8") as fh:
                json.dump({"allow_remote_access": True, "allowed_nodes": ["10.0.3.5"]}, fh)
            os.chmod(pol_file, 0o644)
            hub = ReverseAgentHub()

            class _L6Handler(BaseHTTPRequestHandler):
                protocol_version = "HTTP/1.1"
                def log_message(self, fmt, *args):
                    return
                def do_GET(self):
                    if self.path.startswith("/ws/agent"):
                        handle_agent_ws_upgrade(self, expected_token="tok-l6", hub=hub)

            ws_srv = ThreadingHTTPServer(("127.0.0.1", 0), _L6Handler)
            ws_srv.daemon_threads = True
            ws_port = ws_srv.server_address[1]
            threading.Thread(target=ws_srv.serve_forever, daemon=True).start()
            stop_c = threading.Event()
            try:
                with mock.patch.dict(os.environ, {"KORE_DEVICE_POLICY_PATH": pol_file}):
                    cli = ReverseAgentClient(
                        f"http://127.0.0.1:{ws_port}",
                        token="tok-l6",
                        node_ip="10.0.3.5",
                        backoff_base_s=5.0,
                    )
                    ct = threading.Thread(target=cli.run_forever, args=(stop_c,), daemon=True)
                    ct.start()
                    deadline = time.time() + 4.0
                    while not hub.has_node("10.0.3.5") and time.time() < deadline:
                        time.sleep(0.02)
                    self.assertTrue(hub.has_node("10.0.3.5"))
                    # Now send a 2nd agent_hello attempting to switch to disallowed node 10.0.3.6
                    cli.send_json({"t": "agent_hello", "node_ip": "10.0.3.6", "hostname": "spoof"})
                    deadline = time.time() + 3.0
                    while hub.has_node("10.0.3.5") and time.time() < deadline:
                        time.sleep(0.02)
                    self.assertFalse(hub.has_node("10.0.3.6"))
                    self.assertFalse(hub.has_node("10.0.3.5"))
                    stop_c.set()
                    cli.close()
                    ct.join(timeout=3.0)
            finally:
                ws_srv.shutdown()
                ws_srv.server_close()

            # 5. L-7: ssh_bootstrap writes agent log to "$HOME/.kore/agent.log" (never /tmp/kore-agent.log)
            plan = build_bootstrap_plan(
                "ssh://alice@10.0.3.4",
                server_url="https://kore.example.com",
                agent_token="tok",
            )
            joined_plan = "\n".join(plan)
            self.assertIn('$HOME/.kore/agent.log', joined_plan)
            self.assertNotIn("/tmp/kore-agent.log", joined_plan)


if __name__ == "__main__":
    unittest.main(verbosity=2)
