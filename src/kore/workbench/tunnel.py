"""Remote access, tunnel management, and one-time mobile QR pairing for Kore.

Pure Python standard library. Supports:
  - custom_url: user-managed reverse proxy / corporate gateway / HTTPS domain
  - ssh_reverse: managed `ssh -N -R` reverse port-forwarding tunnel (auto-reconnect)
  - cloudflared: managed Cloudflare Quick Tunnel (`trycloudflare.com`) when installed
  - tailscale: detects Tailscale IP / MagicDNS when installed

Also issues short-lived single-use pairing codes (`/pair/<code>`) so scanning a QR code
on mobile authenticates cleanly without manually copying the board token.
"""
from __future__ import annotations

import collections
import json
import os
import random
import re
import secrets
import shutil
import signal
import socket
import subprocess
import threading
import time
from typing import Any

TUNNEL_MODES = ("custom_url", "ssh_reverse", "cloudflared", "tailscale")
_SSH_TARGET_RE = re.compile(r"^[A-Za-z0-9._@-]{1,128}$")
_TRYCF_RE = re.compile(r"https://[a-z0-9-]+\.trycloudflare\.com", re.IGNORECASE)
_PAIR_TTL_DEFAULT = 300


def default_remote_config() -> dict[str, Any]:
    return {
        "mode": "custom_url",
        "custom_url": "",
        "ssh_target": "",
        "ssh_port": 22,
        "ssh_remote_bind": "0.0.0.0",
        "ssh_remote_port": 18198,
        "ssh_identity_file": "",
        "ssh_public_url": "",
        "auto_start": False,
    }


def sanitize_remote_config(raw: Any) -> dict[str, Any]:
    cfg = default_remote_config()
    if not isinstance(raw, dict):
        return cfg

    mode = str(raw.get("mode") or "custom_url").strip().lower()
    cfg["mode"] = mode if mode in TUNNEL_MODES else "custom_url"

    for url_key in ("custom_url", "ssh_public_url"):
        val = str(raw.get(url_key) or "").strip().rstrip("/")
        cfg[url_key] = val if (val.startswith(("http://", "https://")) and len(val) <= 512) else ""

    target = str(raw.get("ssh_target") or "").strip()
    cfg["ssh_target"] = target if (_SSH_TARGET_RE.match(target) and not target.startswith("-")) else ""

    try:
        cfg["ssh_port"] = max(1, min(65535, int(raw.get("ssh_port", 22))))
    except (TypeError, ValueError):
        cfg["ssh_port"] = 22

    try:
        cfg["ssh_remote_port"] = max(1024, min(65535, int(raw.get("ssh_remote_port", 18198))))
    except (TypeError, ValueError):
        cfg["ssh_remote_port"] = 18198

    bind = str(raw.get("ssh_remote_bind") or "0.0.0.0").strip()
    cfg["ssh_remote_bind"] = bind if re.match(r"^[A-Za-z0-9.:_-]{1,64}$", bind) else "0.0.0.0"

    ident = str(raw.get("ssh_identity_file") or "").strip()
    if ident and len(ident) <= 256 and not any(c in ident for c in "\x00\r\n;|&$`<>"):
        cfg["ssh_identity_file"] = ident
    else:
        cfg["ssh_identity_file"] = ""

    cfg["auto_start"] = bool(raw.get("auto_start", False))
    return cfg


def detect_lan_ip() -> str:
    """Resolve the host's primary routable IP (matches `hostname -i` preference)."""
    try:
        out = subprocess.check_output(["hostname", "-i"], text=True, timeout=2).strip()
        for tok in out.split():
            if re.match(r"^\d+\.\d+\.\d+\.\d+$", tok) and not tok.startswith("127."):
                return tok
    except Exception:  # noqa: BLE001
        pass
    try:
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        try:
            s.connect(("10.255.255.255", 1))
            ip = s.getsockname()[0]
            if ip and not ip.startswith("127."):
                return ip
        finally:
            s.close()
    except OSError:
        pass
    return "127.0.0.1"


def detect_tools() -> dict[str, bool]:
    return {
        "ssh": bool(shutil.which("ssh")),
        "cloudflared": bool(shutil.which("cloudflared")),
        "tailscale": bool(shutil.which("tailscale")),
        "frpc": bool(shutil.which("frpc")),
    }


def _detect_tailscale_url(local_port: int) -> str:
    if not shutil.which("tailscale"):
        return ""
    try:
        out = subprocess.check_output(["tailscale", "status", "--json"], text=True, timeout=3)
        data = json.loads(out)
        self_node = data.get("Self") or {}
        dns = str(self_node.get("DNSName") or "").rstrip(".")
        ips = self_node.get("TailscaleIPs") or []
        host = dns or (str(ips[0]) if ips else "")
        if host:
            return f"http://{host}:{local_port}"
    except Exception:  # noqa: BLE001
        pass
    return ""


class RemoteTunnelManager:
    """Manages optional reverse tunnels + one-time mobile pairing codes."""

    def __init__(
        self,
        local_port: int,
        *,
        auto_reconnect: bool = True,
        backoff_base_s: float = 1.0,
        backoff_max_s: float = 30.0,
        max_restarts: int = 0,
    ) -> None:
        self.local_port = int(local_port)
        self._auto_reconnect = bool(auto_reconnect)
        self._backoff_base_s = max(0.01, float(backoff_base_s))
        self._backoff_max_s = max(self._backoff_base_s, float(backoff_max_s))
        self._max_restarts = max(0, int(max_restarts))
        self._lock = threading.RLock()
        self._proc: subprocess.Popen[str] | None = None
        self._mode: str = ""
        self._state: str = "stopped"  # stopped | starting | running | reconnecting | error
        self._public_url: str = ""
        self._error: str = ""
        self._started_at: float = 0.0
        self._logs: collections.deque[str] = collections.deque(maxlen=40)
        self._pair_codes: dict[str, float] = {}  # code -> expires_at
        self._stop_ev = threading.Event()
        self._gen: int = 0
        self._restart_count: int = 0
        self._last_cmd: list[str] = []
        self._last_expected_url: str = ""

    def _log(self, line: str) -> None:
        text = line.rstrip("\r\n")
        if not text:
            return
        ts = time.strftime("%H:%M:%S")
        with self._lock:
            self._logs.append(f"[{ts}] {text[:300]}")

    def lan_url(self) -> str:
        return f"http://{detect_lan_ip()}:{self.local_port}"

    def active_base_url(self, cfg: dict[str, Any]) -> str:
        norm = sanitize_remote_config(cfg)
        with self._lock:
            if self._state == "running" and self._public_url:
                return self._public_url
        if norm["mode"] == "custom_url" and norm["custom_url"]:
            return norm["custom_url"]
        if norm["mode"] == "ssh_reverse" and norm["ssh_public_url"]:
            return norm["ssh_public_url"]
        if norm["mode"] == "tailscale":
            ts_url = _detect_tailscale_url(self.local_port)
            if ts_url:
                return ts_url
        return self.lan_url()

    def status(self, cfg: dict[str, Any]) -> dict[str, Any]:
        norm = sanitize_remote_config(cfg)
        tools = detect_tools()
        lan = self.lan_url()
        with self._lock:
            proc_alive = self._proc is not None and self._proc.poll() is None
            if not proc_alive and self._state in ("starting", "running"):
                self._state = "stopped"
            pid = self._proc.pid if proc_alive and self._proc else None
            st = self._state
            pub = self._public_url
            err = self._error
            started_at = self._started_at if proc_alive else 0.0
            logs = list(self._logs)
            restarts = self._restart_count

        if norm["mode"] == "custom_url" and norm["custom_url"]:
            pub = norm["custom_url"]
            st = "configured"
        elif norm["mode"] == "tailscale":
            ts_url = _detect_tailscale_url(self.local_port)
            if ts_url:
                pub = ts_url
                st = "running"

        return {
            "ok": True,
            "local_port": self.local_port,
            "lan_url": lan,
            "effective_url": self.active_base_url(norm),
            "mode": norm["mode"],
            "state": st,
            "public_url": pub,
            "pid": pid,
            "started_at": started_at,
            "restarts": restarts,
            "error": err,
            "logs": logs,
            "tools": tools,
            "config": norm,
        }

    def _spawn_proc(self, cmd: list[str]) -> subprocess.Popen[str]:
        return subprocess.Popen(
            cmd,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            start_new_session=True,
        )

    def _watch_proc(self, proc: subprocess.Popen[str], mode: str, gen: int | None = None) -> None:
        cur_proc = proc
        attempt = 0
        while True:
            started_mono = time.monotonic()
            try:
                stream = cur_proc.stderr or cur_proc.stdout
                if stream is not None:
                    for raw_line in iter(stream.readline, ""):
                        if not raw_line:
                            break
                        self._log(raw_line)
                        if mode == "cloudflared":
                            m = _TRYCF_RE.search(raw_line)
                            if m:
                                with self._lock:
                                    if self._proc is cur_proc:
                                        self._public_url = m.group(0).rstrip("/")
                                        self._state = "running"
                                        self._error = ""
                rc = cur_proc.wait()
            except Exception as exc:  # noqa: BLE001
                with self._lock:
                    if self._proc is cur_proc:
                        self._proc = None
                        self._state = "error"
                        self._error = str(exc)
                self._log(f"tunnel watcher error: {exc}")
                return

            with self._lock:
                gen_mismatch = gen is not None and self._gen != gen
                stopped = self._stop_ev.is_set() or self._state == "stopped" or gen_mismatch
                if self._proc is cur_proc:
                    self._proc = None
                cmd = list(self._last_cmd)
                expected_url = self._last_expected_url
                if stopped:
                    if not gen_mismatch:
                        self._state = "stopped"
                    self._log(f"tunnel stopped cleanly (code {rc})")
                    return

                self._log(f"tunnel exited unexpectedly with code {rc}")
                if not self._auto_reconnect or not cmd:
                    self._state = "error" if rc != 0 else "stopped"
                    if rc != 0:
                        self._error = f"隧道进程退出 (code {rc})"
                    return

                if time.monotonic() - started_mono >= 30.0:
                    attempt = 0
                if self._max_restarts > 0 and attempt >= self._max_restarts:
                    self._state = "error"
                    self._error = f"隧道进程退出 (code {rc})，已达到最大重连次数 ({self._max_restarts})"
                    self._log(f"tunnel gave up after {self._max_restarts} restarts")
                    return

                delay = min(self._backoff_max_s, self._backoff_base_s * (2 ** min(attempt, 8)))
                delay = delay * (0.8 + random.random() * 0.4)
                attempt += 1
                self._state = "reconnecting"
                self._error = f"隧道进程退出 (code {rc})，{delay:.1f}s 后自动重连 (第 {attempt} 次)"
                self._log(f"tunnel reconnecting in {delay:.2f}s (attempt {attempt}, prev exit={rc})")

            if self._stop_ev.wait(delay):
                return

            with self._lock:
                if self._stop_ev.is_set() or (gen is not None and self._gen != gen) or self._state == "stopped":
                    return
                try:
                    cur_proc = self._spawn_proc(cmd)
                except Exception as exc:  # noqa: BLE001
                    self._state = "error"
                    self._error = f"重连启动失败: {exc}"
                    self._log(f"tunnel respawn failed: {exc}")
                    continue
                self._proc = cur_proc
                self._restart_count += 1
                self._started_at = time.time()
                self._public_url = expected_url if mode == "ssh_reverse" else ""
                self._state = "running" if mode == "ssh_reverse" else "starting"
                self._error = ""
                self._log(f"tunnel respawned (pid={cur_proc.pid}, restarts={self._restart_count})")

    def start(self, cfg: dict[str, Any]) -> dict[str, Any]:
        norm = sanitize_remote_config(cfg)
        mode = norm["mode"]
        self.stop()

        if mode == "custom_url":
            if not norm["custom_url"]:
                raise ValueError("请先填写外部访问地址（例如 https://kore.example.com）")
            return self.status(norm)

        if mode == "tailscale":
            ts_url = _detect_tailscale_url(self.local_port)
            if not ts_url:
                raise ValueError("未检测到已登录的 Tailscale 节点，请先在宿主机运行 tailscale up")
            return self.status(norm)

        cmd: list[str]
        expected_url = ""
        if mode == "cloudflared":
            cf_bin = shutil.which("cloudflared")
            if not cf_bin:
                raise ValueError("本机未安装 cloudflared，请安装后重试或改用 SSH 反向隧道 / 自定义地址")
            cmd = [
                cf_bin, "tunnel", "--no-autoupdate",
                "--url", f"http://127.0.0.1:{self.local_port}",
            ]
        elif mode == "ssh_reverse":
            ssh_bin = shutil.which("ssh")
            if not ssh_bin:
                raise ValueError("本机未找到 ssh 命令")
            if not norm["ssh_target"]:
                raise ValueError("请填写 SSH 跳板机地址（例如 user@your-vps.com）")
            forward_spec = f"{norm['ssh_remote_bind']}:{norm['ssh_remote_port']}:127.0.0.1:{self.local_port}"
            cmd = [
                ssh_bin, "-N",
                "-o", "BatchMode=yes",
                "-o", "ExitOnForwardFailure=yes",
                "-o", "ServerAliveInterval=15",
                "-o", "ServerAliveCountMax=3",
                "-o", "StrictHostKeyChecking=accept-new",
                "-p", str(norm["ssh_port"]),
                "-R", forward_spec,
            ]
            if norm["ssh_identity_file"]:
                cmd.extend(["-i", os.path.expanduser(norm["ssh_identity_file"])])
            cmd.append(norm["ssh_target"])
            if norm["ssh_public_url"]:
                expected_url = norm["ssh_public_url"]
            else:
                host_only = norm["ssh_target"].split("@", 1)[-1]
                expected_url = f"http://{host_only}:{norm['ssh_remote_port']}"
        else:
            raise ValueError(f"不支持的隧道模式: {mode}")

        with self._lock:
            self._gen += 1
            gen = self._gen
            self._stop_ev.clear()
            self._restart_count = 0
            self._last_cmd = list(cmd)
            self._last_expected_url = expected_url
            self._logs.clear()
            self._error = ""
            self._mode = mode
            self._public_url = expected_url
            self._state = "running" if mode == "ssh_reverse" else "starting"
            self._started_at = time.time()
            self._log("starting: " + " ".join(cmd))
            proc = self._spawn_proc(cmd)
            self._proc = proc

        threading.Thread(
            target=self._watch_proc,
            args=(proc, mode, gen),
            name=f"kore-tunnel-{mode}",
            daemon=True,
        ).start()
        return self.status(norm)

    def stop(self) -> None:
        with self._lock:
            self._gen += 1
            self._stop_ev.set()
            proc = self._proc
            self._proc = None
            self._state = "stopped"
            self._error = ""
        if proc is not None and proc.poll() is None:
            try:
                os.killpg(proc.pid, signal.SIGTERM)
            except OSError:
                try:
                    proc.terminate()
                except OSError:
                    pass
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except OSError:
                    pass

    # ---- One-time Mobile Pairing Codes -----------------------------------------------------

    def mint_pair_code(self, cfg: dict[str, Any], *, ttl_s: int = _PAIR_TTL_DEFAULT) -> dict[str, Any]:
        now = time.time()
        ttl = max(30, min(1800, int(ttl_s)))
        code = secrets.token_urlsafe(18)
        exp = now + ttl
        with self._lock:
            # Prune expired codes
            for k, v in list(self._pair_codes.items()):
                if v <= now:
                    del self._pair_codes[k]
            # Bound table size
            while len(self._pair_codes) >= 32:
                del self._pair_codes[next(iter(self._pair_codes))]
            self._pair_codes[code] = exp

        base = self.active_base_url(cfg).rstrip("/")
        return {
            "ok": True,
            "code": code,
            "expires_at": exp,
            "ttl_s": ttl,
            "pair_url": f"{base}/pair/{code}",
            "lan_pair_url": f"{self.lan_url().rstrip('/')}/pair/{code}",
            "base_url": base,
        }

    def redeem_pair_code(self, code: str) -> bool:
        clean = (code or "").strip()
        if not clean:
            return False
        now = time.time()
        with self._lock:
            exp = self._pair_codes.pop(clean, None)
        return exp is not None and exp > now
