"""First-class Tunnel Blocks, Linux /proc port discovery, and dynamic virtual SSH_AUTH_SOCK.

Pure Python standard library only.

Implements:
- REX-27: First-class Tunnel Blocks (`active` / `away` / `orphaned` / `stopped`) with
  `-L` / `-R` TCP and Unix socket forwarding plus seamless orphan adoption.
- REX-28: Pure-stdlib `/proc/net/tcp` + `/proc/net/tcp6` + `/proc/<pid>/comm` listening
  port discovery and per-node `ports_changed` diff tracking.
- REX-29: Per-session dynamic virtual `SSH_AUTH_SOCK` Unix domain socket proxy allowing
  live SSH agent routing switches and fallback to host default agent without restarting
  open shells.
"""
from __future__ import annotations

import hashlib
import ipaddress
import os
import secrets
import selectors
import socket
import stat
import struct
import tempfile
import threading
import time
from dataclasses import dataclass
from typing import Any, Callable


# ----------------------------------------------------------------- REX-28: /proc Port Discovery


def _decode_proc_ipv4(hex_addr: str) -> str:
    try:
        raw = bytes.fromhex(hex_addr)
        if len(raw) != 4:
            return "0.0.0.0"
        # Linux /proc/net/tcp stores IPv4 in host byte order (little-endian on x86/ARM64)
        word = struct.unpack("<I", raw)[0] if os.sys.byteorder == "little" else struct.unpack(">I", raw)[0]
        return str(ipaddress.IPv4Address(word))
    except ValueError:
        return "0.0.0.0"


def _decode_proc_ipv6(hex_addr: str) -> str:
    try:
        raw = bytes.fromhex(hex_addr)
        if len(raw) != 16:
            return "::"
        # Linux /proc/net/tcp6 stores four 32-bit words in host byte order
        words = struct.unpack("<4I" if os.sys.byteorder == "little" else ">4I", raw)
        packed = struct.pack(">4I", *words)
        return str(ipaddress.IPv6Address(packed))
    except ValueError:
        return "::"


def _build_inode_pid_map(proc_root: str) -> dict[str, tuple[int, str]]:
    """Scan `<proc_root>/<pid>/fd/*` to map `socket:[inode]` -> `(pid, comm)`."""
    mapping: dict[str, tuple[int, str]] = {}
    try:
        entries = os.listdir(proc_root)
    except OSError:
        return mapping
    for entry in entries:
        if not entry.isdigit():
            continue
        pid = int(entry)
        fd_dir = os.path.join(proc_root, entry, "fd")
        try:
            fds = os.listdir(fd_dir)
        except OSError:
            continue
        comm = ""
        for fd in fds:
            try:
                target = os.readlink(os.path.join(fd_dir, fd))
            except OSError:
                continue
            if target.startswith("socket:[") and target.endswith("]"):
                inode = target[8:-1]
                if not comm:
                    try:
                        with open(os.path.join(proc_root, entry, "comm"), encoding="utf-8", errors="replace") as fh:
                            comm = fh.read().strip()
                    except OSError:
                        comm = ""
                mapping[inode] = (pid, comm)
    return mapping


def list_listening_ports_linux(*, proc_root: str = "/proc") -> list[dict[str, Any]]:
    """Discover all TCP listening sockets via `/proc/net/tcp` + `/proc/net/tcp6` (pure stdlib)."""
    inode_map = _build_inode_pid_map(proc_root)
    results: list[dict[str, Any]] = []
    seen: set[tuple[str, int, int]] = set()

    for proto, rel in (("tcp", "net/tcp"), ("tcp6", "net/tcp6")):
        table_path = os.path.join(proc_root, rel)
        try:
            with open(table_path, encoding="utf-8", errors="replace") as fh:
                lines = fh.readlines()
        except OSError:
            continue
        for line in lines[1:]:
            parts = line.split()
            if len(parts) < 10:
                continue
            state = parts[3].upper()
            if state != "0A":  # 0x0A == TCP_LISTEN
                continue
            local = parts[1]
            if ":" not in local:
                continue
            hex_ip, hex_port = local.split(":", 1)
            try:
                port = int(hex_port, 16)
            except ValueError:
                continue
            if port <= 0:
                continue
            host = _decode_proc_ipv4(hex_ip) if proto == "tcp" else _decode_proc_ipv6(hex_ip)
            inode = parts[9]
            pid, proc_name = inode_map.get(inode, (0, ""))
            key = (host, port, pid)
            if key in seen:
                continue
            seen.add(key)
            results.append({
                "port": port,
                "host": host,
                "proto": proto,
                "pid": pid,
                "process": proc_name,
                "inode": inode,
            })

    results.sort(key=lambda r: (int(r["port"]), str(r["host"]), int(r["pid"])))
    return results


class PortDiscoveryTracker:
    """Tracks per-node listening port snapshots and emits `ports_changed` deltas."""

    def __init__(self, *, proc_root: str = "/proc") -> None:
        self._proc_root = proc_root
        self._lock = threading.Lock()
        self._last: dict[str, dict[tuple[str, int], dict[str, Any]]] = {}

    def scan(self, node_key: str = "local", *, ports: list[dict[str, Any]] | None = None) -> dict[str, Any]:
        cur_list = list_listening_ports_linux(proc_root=self._proc_root) if ports is None else list(ports)
        cur_map = {(str(p.get("host") or ""), int(p.get("port") or 0)): dict(p) for p in cur_list}
        with self._lock:
            prev_map = self._last.get(node_key)
            self._last[node_key] = cur_map
        if prev_map is None:
            added = list(cur_map.values())
            removed: list[dict[str, Any]] = []
            changed = bool(added)
        else:
            added = [v for k, v in cur_map.items() if k not in prev_map]
            removed = [v for k, v in prev_map.items() if k not in cur_map]
            changed = bool(added or removed)
        return {
            "ok": True,
            "ports": cur_list,
            "changed": changed,
            "added": added,
            "removed": removed,
        }


# ----------------------------------------------------------------- REX-29: Virtual SSH_AUTH_SOCK


def _safe_shutdown_close(s: Any) -> None:
    if isinstance(s, socket.socket):
        try:
            s.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
    try:
        s.close()
    except Exception:  # noqa: BLE001
        pass


def _relay_pair(a: Any, b: Any, *, stop_ev: threading.Event | None = None) -> None:
    """Bidirectional byte pump between two socket-like objects (supports ReverseTunnelStream)."""
    if isinstance(a, socket.socket) and isinstance(b, socket.socket):
        sel = selectors.DefaultSelector()
        # Non-blocking full-duplex relay with bounded per-direction send buffers
        # (never switches dst to blocking mode, preventing full-duplex sendall deadlocks).
        max_buf = 65536
        peer = {a: b, b: a}
        out_buf: dict[socket.socket, bytearray] = {a: bytearray(), b: bytearray()}
        eof_in: dict[socket.socket, bool] = {a: False, b: False}
        shut_wr: dict[socket.socket, bool] = {a: False, b: False}

        def _update_interest(s: socket.socket) -> None:
            p = peer[s]
            ev = 0
            if not eof_in[s] and len(out_buf[p]) < max_buf:
                ev |= selectors.EVENT_READ
            if out_buf[s]:
                ev |= selectors.EVENT_WRITE
            try:
                key = sel.get_key(s)
            except KeyError:
                key = None
            if ev == 0:
                if key is not None:
                    try:
                        sel.unregister(s)
                    except (KeyError, ValueError):
                        pass
            elif key is None:
                sel.register(s, ev)
            elif key.events != ev:
                sel.modify(s, ev)

        try:
            a.setblocking(False)
            b.setblocking(False)
            _update_interest(a)
            _update_interest(b)
            while not (stop_ev is not None and stop_ev.is_set()):
                if eof_in[a] and eof_in[b] and not out_buf[a] and not out_buf[b]:
                    break
                if not sel.get_map():
                    break
                events = sel.select(timeout=0.2)
                if not events:
                    continue
                for key, mask in events:
                    s: socket.socket = key.fileobj  # type: ignore[assignment]
                    p = peer[s]
                    if mask & selectors.EVENT_READ:
                        try:
                            data = s.recv(32768)
                        except BlockingIOError:
                            data = None
                        except OSError:
                            return
                        if data == b"":
                            eof_in[s] = True
                            if not out_buf[p] and not shut_wr[p]:
                                shut_wr[p] = True
                                try:
                                    p.shutdown(socket.SHUT_WR)
                                except OSError:
                                    pass
                        elif data:
                            out_buf[p].extend(data)
                    if mask & selectors.EVENT_WRITE and out_buf[s]:
                        try:
                            sent = s.send(out_buf[s])
                        except BlockingIOError:
                            sent = 0
                        except OSError:
                            return
                        if sent > 0:
                            del out_buf[s][:sent]
                        if not out_buf[s] and eof_in[p] and not shut_wr[s]:
                            shut_wr[s] = True
                            try:
                                s.shutdown(socket.SHUT_WR)
                            except OSError:
                                pass
                    _update_interest(a)
                    _update_interest(b)
        finally:
            try:
                sel.close()
            except Exception:  # noqa: BLE001
                pass
            _safe_shutdown_close(a)
            _safe_shutdown_close(b)
        return

    # Generic threaded pump (e.g. socket <-> ReverseTunnelStream)
    for s in (a, b):
        if isinstance(s, socket.socket):
            try:
                s.settimeout(1.0)
            except OSError:
                pass

    done = threading.Event()

    def _pipe(src: Any, dst: Any) -> None:
        try:
            while not done.is_set() and not (stop_ev is not None and stop_ev.is_set()):
                try:
                    data = src.recv(32768)
                except socket.timeout:
                    continue
                except OSError:
                    break
                if not data:
                    break
                try:
                    dst.sendall(data)
                except OSError:
                    break
        finally:
            done.set()

    t1 = threading.Thread(target=_pipe, args=(a, b), daemon=True)
    t2 = threading.Thread(target=_pipe, args=(b, a), daemon=True)
    t1.start()
    t2.start()
    while not done.is_set():
        if stop_ev is not None and stop_ev.is_set():
            break
        done.wait(0.2)
    # Call shutdown(SHUT_RDWR) before close() so Linux threads blocked in recv() wake immediately
    _safe_shutdown_close(a)
    _safe_shutdown_close(b)
    t1.join(timeout=1.0)
    t2.join(timeout=1.0)


class VirtualSshAgentProxy:
    """Per-session virtual `SSH_AUTH_SOCK` Unix socket proxy with live target rebinding.

    Shells spawned with `SSH_AUTH_SOCK=<proxy.sock_path>` talk to this stable local socket.
    Calling `rebind(new_target)` dynamically switches upstream agent forwarding for every
    subsequent SSH operation without restarting open shells; `rebind(None)` falls back to
    `default_target` (the host's native `SSH_AUTH_SOCK`).
    """

    def __init__(
        self,
        session_key: str,
        *,
        runtime_dir: str = "",
        default_target: str | None = None,
    ) -> None:
        self.session_key = session_key
        base = runtime_dir or os.environ.get("KORE_RUNTIME_DIR") or os.path.join(
            tempfile.gettempdir(), f"kore-{os.getuid()}"
        )
        sock_dir = os.path.join(base, "ssh-agent")
        os.makedirs(sock_dir, mode=0o700, exist_ok=True)
        try:
            os.chmod(sock_dir, 0o700)
        except OSError:
            pass
        digest = hashlib.sha256(session_key.encode("utf-8")).hexdigest()[:16]
        candidate = os.path.join(sock_dir, f"a-{digest}.sock")
        if len(candidate.encode("utf-8")) > 95:
            # Bind inside a private 0700 per-uid dir under /tmp (never directly in world-writable /tmp)
            short_dir = os.path.join("/tmp", f"ksa-{os.getuid()}")
            os.makedirs(short_dir, mode=0o700, exist_ok=True)
            try:
                os.chmod(short_dir, 0o700)
            except OSError:
                pass
            candidate = os.path.join(short_dir, f"a-{digest[:12]}.sock")
        self.sock_path = candidate

        self._lock = threading.Lock()
        self._default_target: str = (
            default_target if default_target is not None else os.environ.get("SSH_AUTH_SOCK", "")
        )
        self._bound_target: str = ""
        self._stop = threading.Event()
        self._srv: socket.socket | None = None
        self._thread: threading.Thread | None = None

    @property
    def active_target(self) -> str:
        with self._lock:
            return self._bound_target or self._default_target

    def start(self) -> str:
        with self._lock:
            if self._srv is not None:
                return self.sock_path
            try:
                st = os.lstat(self.sock_path)
            except FileNotFoundError:
                st = None
            if st is not None:
                if stat.S_ISLNK(st.st_mode) or not stat.S_ISSOCK(st.st_mode):
                    raise PermissionError(f"refusing to unlink non-socket path: {self.sock_path}")
                os.unlink(self.sock_path)
            sock_dir = os.path.dirname(os.path.abspath(self.sock_path))
            os.makedirs(sock_dir, mode=0o700, exist_ok=True)
            try:
                os.chmod(sock_dir, 0o700)
            except OSError:
                pass
            srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            srv.bind(self.sock_path)
            try:
                os.chmod(self.sock_path, 0o600)
            except OSError:
                pass
            srv.listen(32)
            srv.settimeout(0.5)
            self._srv = srv
            self._stop.clear()
            t = threading.Thread(
                target=self._accept_loop,
                args=(srv,),
                daemon=True,
                name=f"kore-ssh-agent-{self.session_key[:20]}",
            )
            self._thread = t
            t.start()
            return self.sock_path

    def rebind(self, target_sock: str | None) -> bool:
        """Dynamically switch upstream agent socket (`None` or `""` falls back to default)."""
        clean = (target_sock or "").strip()
        if clean == self.sock_path:
            raise ValueError("cannot bind virtual SSH_AUTH_SOCK to itself")
        with self._lock:
            self._bound_target = clean
        return True

    def set_default_target(self, target_sock: str) -> None:
        with self._lock:
            self._default_target = (target_sock or "").strip()

    def _accept_loop(self, srv: socket.socket) -> None:
        while not self._stop.is_set():
            try:
                client, _ = srv.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            target = self.active_target
            if not target or target == self.sock_path:
                try:
                    client.close()
                except OSError:
                    pass
                continue
            threading.Thread(
                target=self._handle_client,
                args=(client, target),
                daemon=True,
            ).start()

    def _handle_client(self, client: socket.socket, target: str) -> None:
        upstream = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        upstream.settimeout(5.0)
        try:
            upstream.connect(target)
            upstream.settimeout(None)
        except OSError:
            try:
                upstream.close()
            except OSError:
                pass
            try:
                client.close()
            except OSError:
                pass
            return
        _relay_pair(client, upstream, stop_ev=self._stop)

    def close(self) -> None:
        self._stop.set()
        with self._lock:
            srv = self._srv
            self._srv = None
        if srv is not None:
            try:
                srv.close()
            except OSError:
                pass
        try:
            st = os.lstat(self.sock_path)
            if not stat.S_ISLNK(st.st_mode) and stat.S_ISSOCK(st.st_mode):
                os.unlink(self.sock_path)
        except OSError:
            pass


# ----------------------------------------------------------------- REX-27: Tunnel Blocks


@dataclass
class TunnelRecord:
    tunnel_id: str
    node_ip: str
    direction: str  # "L" | "R"
    bind_host: str
    bind_port: int
    target_host: str
    target_port: int
    state: str      # "active" | "away" | "orphaned" | "stopped"
    created_at: float
    ephemeral_oauth: bool = False
    unix_bind_path: str = ""
    unix_target_path: str = ""
    owner_session: str = ""
    ttl_s: float = 0.0
    expires_at: float = 0.0
    stopped_at: float = 0.0

    def to_dict(self) -> dict[str, Any]:
        return {
            "tunnel_id": self.tunnel_id,
            "node_ip": self.node_ip,
            "direction": self.direction,
            "bind_host": self.bind_host,
            "bind_port": self.bind_port,
            "target_host": self.target_host,
            "target_port": self.target_port,
            "state": self.state,
            "created_at": self.created_at,
            "ephemeral_oauth": self.ephemeral_oauth,
            "unix_bind_path": self.unix_bind_path,
            "unix_target_path": self.unix_target_path,
            "owner_session": self.owner_session,
            "ttl_s": self.ttl_s,
            "expires_at": self.expires_at,
            "stopped_at": self.stopped_at,
        }


def _default_runtime_dir(runtime_dir: str = "") -> str:
    return runtime_dir or os.environ.get("KORE_RUNTIME_DIR") or os.path.join(
        tempfile.gettempdir(), f"kore-{os.getuid()}"
    )


def _is_under_dir(path: str, base_dir: str) -> bool:
    b = os.path.realpath(base_dir).rstrip(os.sep) or os.sep
    p = os.path.normpath(path)
    if b == os.sep:
        return p.startswith(os.sep)
    return p == b or p.startswith(b + os.sep)


def _validate_unix_bind_path(unix_bind_path: str, *, runtime_dir: str = "") -> str:
    """Validate a Unix socket bind path: must stay inside runtime_dir and never target a non-socket."""
    raw = str(unix_bind_path or "").strip()
    if not raw or "\x00" in raw:
        raise ValueError(f"invalid unix_bind_path: {unix_bind_path!r}")
    abs_path = os.path.abspath(os.path.expanduser(raw))
    parent_real = os.path.realpath(os.path.dirname(abs_path))
    base_name = os.path.basename(abs_path)
    if not base_name or base_name in (".", ".."):
        raise ValueError(f"invalid unix_bind_path filename: {unix_bind_path!r}")
    resolved_path = os.path.join(parent_real, base_name)
    allowed_dir = _default_runtime_dir(runtime_dir)
    if not _is_under_dir(resolved_path, allowed_dir):
        raise PermissionError(
            f"unix_bind_path must be under runtime directory ({os.path.realpath(allowed_dir)}): {resolved_path}"
        )
    try:
        st = os.lstat(resolved_path)
    except FileNotFoundError:
        st = None
    if st is not None:
        if stat.S_ISLNK(st.st_mode) or not stat.S_ISSOCK(st.st_mode):
            raise PermissionError(f"refusing to overwrite or unlink non-socket path: {resolved_path}")
    return resolved_path


class _LocalForwarder:
    """In-process TCP/Unix listener forwarding connections to a local or reverse-WS target."""

    def __init__(
        self,
        rec: TunnelRecord,
        *,
        connector: Callable[[TunnelRecord], Any],
        on_connection: Callable[[TunnelRecord], None] | None = None,
        runtime_dir: str = "",
    ) -> None:
        self.rec = rec
        self._connector = connector
        self._on_connection = on_connection
        self._runtime_dir = runtime_dir
        self._bound_unix_path = ""
        self._stop = threading.Event()
        self._srv: socket.socket | None = None
        self._thread: threading.Thread | None = None

    def start(self) -> int:
        if self.rec.unix_bind_path:
            safe_path = _validate_unix_bind_path(self.rec.unix_bind_path, runtime_dir=self._runtime_dir)
            try:
                st = os.lstat(safe_path)
            except FileNotFoundError:
                st = None
            if st is not None:
                if stat.S_ISLNK(st.st_mode) or not stat.S_ISSOCK(st.st_mode):
                    raise PermissionError(f"refusing to unlink non-socket path: {safe_path}")
                os.unlink(safe_path)
            os.makedirs(os.path.dirname(safe_path), mode=0o700, exist_ok=True)
            srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            srv.bind(safe_path)
            try:
                os.chmod(safe_path, 0o600)
            except OSError:
                pass
            srv.listen(32)
            srv.settimeout(0.5)
            self._srv = srv
            self._bound_unix_path = safe_path
            bound_port = 0
        else:
            srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            srv.bind((self.rec.bind_host or "127.0.0.1", int(self.rec.bind_port)))
            srv.listen(32)
            srv.settimeout(0.5)
            self._srv = srv
            bound_port = int(srv.getsockname()[1])
        self._thread = threading.Thread(
            target=self._accept_loop,
            args=(srv,),
            daemon=True,
            name=f"kore-tun-{self.rec.tunnel_id}",
        )
        self._thread.start()
        return bound_port

    def _accept_loop(self, srv: socket.socket) -> None:
        while not self._stop.is_set():
            try:
                client, _ = srv.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            threading.Thread(
                target=self._handle_conn,
                args=(client,),
                daemon=True,
            ).start()

    def _handle_conn(self, client: socket.socket) -> None:
        try:
            upstream = self._connector(self.rec)
        except Exception:  # noqa: BLE001
            try:
                client.close()
            except OSError:
                pass
            return
        try:
            _relay_pair(client, upstream, stop_ev=self._stop)
        finally:
            if self._on_connection is not None:
                try:
                    self._on_connection(self.rec)
                except Exception:  # noqa: BLE001
                    pass

    def stop(self) -> None:
        self._stop.set()
        srv = self._srv
        self._srv = None
        if srv is not None:
            try:
                srv.close()
            except OSError:
                pass
        unlink_path = self._bound_unix_path
        self._bound_unix_path = ""
        if unlink_path:
            try:
                st = os.lstat(unlink_path)
                if not stat.S_ISLNK(st.st_mode) and stat.S_ISSOCK(st.st_mode):
                    os.unlink(unlink_path)
            except OSError:
                pass


class _ReverseRemoteForwarder:
    """Handle for a `-R` TCP listener hosted on a reverse-connected remote agent via ReverseAgentHub."""

    def __init__(
        self,
        rec: TunnelRecord,
        *,
        hub: Any,
        connector: Callable[[TunnelRecord], Any],
        on_connection: Callable[[TunnelRecord], None] | None = None,
    ) -> None:
        self.rec = rec
        self._hub = hub
        self._connector = connector
        self._on_connection = on_connection
        self._stop = threading.Event()
        self._rtun_id = ""

    def start(self) -> int:
        rtun_id, actual_port = self._hub.open_reverse_tcp_listener(
            self.rec.node_ip,
            self.rec.bind_host or "127.0.0.1",
            int(self.rec.bind_port),
            on_accept=self._on_remote_accept,
            timeout=10.0,
        )
        self._rtun_id = rtun_id
        return actual_port

    def _on_remote_accept(self, stream: Any) -> None:
        if self._stop.is_set():
            try:
                stream.close()
            except Exception:  # noqa: BLE001
                pass
            return
        try:
            local_sock = self._connector(self.rec)
        except Exception:  # noqa: BLE001
            try:
                stream.close()
            except Exception:  # noqa: BLE001
                pass
            return
        try:
            _relay_pair(stream, local_sock, stop_ev=self._stop)
        finally:
            if self._on_connection is not None:
                try:
                    self._on_connection(self.rec)
                except Exception:  # noqa: BLE001
                    pass

    def stop(self) -> None:
        self._stop.set()
        rtid = self._rtun_id
        self._rtun_id = ""
        if rtid:
            try:
                self._hub.close_reverse_tcp_listener(self.rec.node_ip, rtid)
            except Exception:  # noqa: BLE001
                pass


class PortTunnelManager:
    """Manages first-class Tunnel Blocks (`-L`/`-R`, TCP & Unix) and per-session virtual SSH_AUTH_SOCK."""

    def __init__(
        self,
        *,
        runtime_dir: str = "",
        reverse_hub: Any = None,
        default_ssh_auth_sock: str | None = None,
        stopped_ttl_s: float = 300.0,
        max_stopped: int = 256,
    ) -> None:
        self._runtime_dir = runtime_dir
        self._reverse_hub = reverse_hub
        self._default_ssh_auth_sock = default_ssh_auth_sock
        self.stopped_ttl_s = max(0.0, float(stopped_ttl_s))
        self.max_stopped = max(1, int(max_stopped))
        self._lock = threading.RLock()
        self._tunnels: dict[str, TunnelRecord] = {}
        self._forwarders: dict[str, Any] = {}
        self._ssh_proxies: dict[str, VirtualSshAgentProxy] = {}
        self._ttl_timers: dict[str, threading.Timer] = {}
        self._attached_hub_ids: set[int] = set()
        if reverse_hub is not None:
            self.attach_reverse_hub(reverse_hub)

    def attach_reverse_hub(self, hub: Any) -> None:
        """Wire ReverseAgentHub disconnect/reconnect lifecycle events into mark_node_away/mark_node_active."""
        if hub is None or not hasattr(hub, "add_lifecycle_listener"):
            return
        hid = id(hub)
        with self._lock:
            if hid in self._attached_hub_ids:
                return
            self._attached_hub_ids.add(hid)
        hub.add_lifecycle_listener(
            on_connect=self.mark_node_active,
            on_disconnect=self.mark_node_away,
        )

    def _resolve_hub(self) -> Any:
        if self._reverse_hub is not None:
            return self._reverse_hub
        try:
            from kore.multihost.reverse_ws import get_reverse_hub  # noqa: PLC0415
            return get_reverse_hub()
        except Exception:  # noqa: BLE001
            return None

    def _local_target_connector(self, rec: TunnelRecord) -> Any:
        if rec.unix_target_path:
            s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            s.settimeout(10.0)
            s.connect(rec.unix_target_path)
            s.settimeout(None)
            return s
        s = socket.create_connection((rec.target_host, rec.target_port), timeout=10.0)
        s.settimeout(None)
        return s

    def _default_connector(self, rec: TunnelRecord) -> Any:
        if rec.unix_target_path:
            s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            s.settimeout(10.0)
            s.connect(rec.unix_target_path)
            s.settimeout(None)
            return s
        if rec.direction == "L":
            hub = self._resolve_hub()
            if hub is not None and rec.node_ip and hub.has_node(rec.node_ip):
                return hub.open_tcp_tunnel(rec.node_ip, rec.target_host, rec.target_port, timeout=10.0)
        s = socket.create_connection((rec.target_host, rec.target_port), timeout=10.0)
        s.settimeout(None)
        return s

    def _prune_stopped_locked(self, now: float) -> int:
        evicted = 0
        stopped: list[tuple[float, str]] = []
        for tid, rec in list(self._tunnels.items()):
            if rec.state != "stopped":
                continue
            st_at = rec.stopped_at or rec.created_at
            if self.stopped_ttl_s > 0 and (now - st_at) >= self.stopped_ttl_s:
                del self._tunnels[tid]
                evicted += 1
            else:
                stopped.append((st_at, tid))
        if len(stopped) > self.max_stopped:
            stopped.sort()
            for _, tid in stopped[: len(stopped) - self.max_stopped]:
                self._tunnels.pop(tid, None)
                evicted += 1
        return evicted

    def prune_stopped(self, *, now: float | None = None) -> int:
        """Evict stopped tunnels past `stopped_ttl_s` or exceeding `max_stopped`."""
        ts = time.time() if now is None else float(now)
        with self._lock:
            return self._prune_stopped_locked(ts)

    def schedule_close(self, tunnel_id: str, delay_s: float) -> bool:
        """Schedule (and track) an automatic close_tunnel timer cancelled on close_tunnel/close_all."""
        delay = max(0.0, float(delay_s))
        if delay <= 0:
            return self.close_tunnel(tunnel_id)
        with self._lock:
            rec = self._tunnels.get(tunnel_id)
            if rec is None or rec.state == "stopped":
                return False
            prev = self._ttl_timers.pop(tunnel_id, None)
            timer = threading.Timer(delay, self.close_tunnel, args=(tunnel_id,))
            timer.daemon = True
            self._ttl_timers[tunnel_id] = timer
        if prev is not None:
            prev.cancel()
        timer.start()
        return True

    def create_tunnel(
        self,
        node_ip: str,
        *,
        direction: str,
        bind_port: int,
        target_host: str,
        target_port: int,
        ephemeral_oauth: bool = False,
        bind_host: str = "127.0.0.1",
        unix_bind_path: str = "",
        unix_target_path: str = "",
        owner_session: str = "",
        start_forwarder: bool = True,
        ttl_s: float = 0.0,
        connector: Callable[[TunnelRecord], Any] | None = None,
        on_connection: Callable[[TunnelRecord], None] | None = None,
    ) -> TunnelRecord:
        d = (direction or "L").strip().upper()
        if d not in ("L", "R"):
            raise ValueError(f"direction must be 'L' or 'R', got {direction!r}")
        if not unix_bind_path and not (0 <= int(bind_port) <= 65535):
            raise ValueError(f"invalid bind_port: {bind_port}")
        if not unix_target_path and not (1 <= int(target_port) <= 65535):
            raise ValueError(f"invalid target_port: {target_port}")

        now = time.time()
        eff_bind_host = bind_host or "127.0.0.1"
        eff_ttl = float(ttl_s or (180.0 if ephemeral_oauth else 0.0))
        prev_timer_to_cancel: threading.Timer | None = None
        adopted_rec: TunnelRecord | None = None
        with self._lock:
            self._prune_stopped_locked(now)
            # Orphan adoption: if an orphaned tunnel matches this exact endpoint/bind spec, adopt it!
            for existing in self._tunnels.values():
                if (
                    existing.state == "orphaned"
                    and existing.node_ip == node_ip
                    and existing.direction == d
                    and existing.bind_host == eff_bind_host
                    and existing.ephemeral_oauth == bool(ephemeral_oauth)
                    and existing.target_host == (target_host or "127.0.0.1")
                    and existing.target_port == int(target_port)
                    and existing.unix_bind_path == unix_bind_path
                    and existing.unix_target_path == unix_target_path
                    and (int(bind_port) == 0 or existing.bind_port == int(bind_port))
                ):
                    existing.state = "active"
                    if owner_session:
                        existing.owner_session = owner_session
                    existing.ttl_s = eff_ttl
                    existing.expires_at = (now + eff_ttl) if eff_ttl > 0 else 0.0
                    prev_timer_to_cancel = self._ttl_timers.pop(existing.tunnel_id, None)
                    adopted_rec = existing
                    break

        if adopted_rec is not None:
            if prev_timer_to_cancel is not None:
                prev_timer_to_cancel.cancel()
            if eff_ttl > 0:
                self.schedule_close(adopted_rec.tunnel_id, eff_ttl)
            return adopted_rec

        tid = f"tun_{'oauth_' if ephemeral_oauth else ''}{secrets.token_hex(6)}"
        rec = TunnelRecord(
            tunnel_id=tid,
            node_ip=node_ip,
            direction=d,
            bind_host=eff_bind_host,
            bind_port=int(bind_port),
            target_host=target_host or "127.0.0.1",
            target_port=int(target_port),
            state="active",
            created_at=now,
            ephemeral_oauth=bool(ephemeral_oauth),
            unix_bind_path=unix_bind_path,
            unix_target_path=unix_target_path,
            owner_session=owner_session,
            ttl_s=eff_ttl,
            expires_at=(now + eff_ttl) if eff_ttl > 0 else 0.0,
        )

        # Perform socket bind / reverse-WS RPC outside self._lock to avoid AB-BA deadlock
        # with ReverseAgentHub lifecycle callbacks (which call mark_node_active/mark_node_away).
        started_fwd: Any = None
        if start_forwarder:
            if d == "R" and not unix_bind_path:
                hub = self._resolve_hub()
                if hub is not None and node_ip and hub.has_node(node_ip):
                    self.attach_reverse_hub(hub)
                    rfwd = _ReverseRemoteForwarder(
                        rec,
                        hub=hub,
                        connector=connector or self._local_target_connector,
                        on_connection=on_connection,
                    )
                    actual_port = rfwd.start()
                    rec.bind_port = actual_port
                    started_fwd = rfwd
                else:
                    fwd = _LocalForwarder(
                        rec,
                        connector=connector or self._local_target_connector,
                        on_connection=on_connection,
                        runtime_dir=self._runtime_dir,
                    )
                    actual_port = fwd.start()
                    rec.bind_port = actual_port
                    started_fwd = fwd
            else:
                fwd = _LocalForwarder(
                    rec,
                    connector=connector or self._default_connector,
                    on_connection=on_connection,
                    runtime_dir=self._runtime_dir,
                )
                actual_port = fwd.start()
                if not unix_bind_path:
                    rec.bind_port = actual_port
                started_fwd = fwd

        timer: threading.Timer | None = None
        with self._lock:
            if started_fwd is not None:
                self._forwarders[tid] = started_fwd
            self._tunnels[tid] = rec
            if eff_ttl > 0:
                timer = threading.Timer(eff_ttl, self.close_tunnel, args=(tid,))
                timer.daemon = True
                self._ttl_timers[tid] = timer
        if timer is not None:
            timer.start()
        return rec

    def get_tunnel(self, tunnel_id: str) -> TunnelRecord | None:
        with self._lock:
            return self._tunnels.get(tunnel_id)

    def orphan_tunnel(self, tunnel_id: str) -> bool:
        """Transition an active tunnel to `orphaned` (keeps listener/bind alive for adoption)."""
        with self._lock:
            rec = self._tunnels.get(tunnel_id)
            if rec is None or rec.state == "stopped":
                return False
            rec.state = "orphaned"
            return True

    def orphan_session_tunnels(self, owner_session: str) -> int:
        """Transition all non-stopped tunnels owned by `owner_session` into `orphaned` state."""
        sess = (owner_session or "").strip()
        if not sess:
            return 0
        changed = 0
        with self._lock:
            for rec in self._tunnels.values():
                if rec.owner_session == sess and rec.state in ("active", "away"):
                    rec.state = "orphaned"
                    changed += 1
        return changed

    def mark_node_away(self, node_ip: str) -> int:
        changed = 0
        with self._lock:
            for rec in self._tunnels.values():
                if rec.node_ip == node_ip and rec.state == "active":
                    rec.state = "away"
                    changed += 1
        return changed

    def _rebind_reverse_tunnels(
        self,
        items: list[tuple[str, TunnelRecord, _ReverseRemoteForwarder]],
    ) -> None:
        for tid, rec, rfwd in items:
            if rfwd._stop.is_set():
                continue
            actual_port: int | None = None
            for attempt in range(3):
                if rfwd._stop.is_set():
                    break
                try:
                    actual_port = rfwd.start()
                    break
                except Exception:  # noqa: BLE001
                    if attempt < 2:
                        time.sleep(0.1 * (attempt + 1))
            if actual_port is None:
                with self._lock:
                    if self._tunnels.get(tid) is rec and rec.state == "active":
                        rec.state = "away"
                continue
            need_stop = False
            with self._lock:
                if self._tunnels.get(tid) is rec and rec.state != "stopped" and not rfwd._stop.is_set():
                    rec.bind_port = actual_port
                else:
                    need_stop = True
            if need_stop:
                rfwd.stop()

    def mark_node_active(self, node_ip: str) -> int:
        changed = 0
        to_rebind: list[tuple[str, TunnelRecord, _ReverseRemoteForwarder]] = []
        with self._lock:
            for tid, rec in self._tunnels.items():
                if rec.node_ip == node_ip and rec.state == "away":
                    rec.state = "active"
                    changed += 1
                    fwd = self._forwarders.get(tid)
                    if isinstance(fwd, _ReverseRemoteForwarder):
                        to_rebind.append((tid, rec, fwd))
        if to_rebind:
            # Rebind in background so serve_loop calling register_connection() -> on_connect()
            # is free to read rtunnel_bind_ack without deadlocking.
            threading.Thread(
                target=self._rebind_reverse_tunnels,
                args=(to_rebind,),
                daemon=True,
                name=f"kore-rtun-rebind-{node_ip[:24]}",
            ).start()
        return changed

    def close_tunnel(self, tunnel_id: str) -> bool:
        now = time.time()
        with self._lock:
            rec = self._tunnels.get(tunnel_id)
            if rec is None:
                return False
            rec.state = "stopped"
            rec.stopped_at = now
            fwd = self._forwarders.pop(tunnel_id, None)
            timer = self._ttl_timers.pop(tunnel_id, None)
            self._prune_stopped_locked(now)
        if timer is not None:
            timer.cancel()
        if fwd is not None:
            fwd.stop()
        return True

    def list_tunnels(self, *, include_stopped: bool = False) -> list[dict[str, Any]]:
        now = time.time()
        with self._lock:
            self._prune_stopped_locked(now)
            return [
                r.to_dict()
                for r in self._tunnels.values()
                if include_stopped or r.state != "stopped"
            ]

    # ---- Virtual SSH_AUTH_SOCK (REX-29) -------------------------------------------------

    def virtual_ssh_auth_sock(self, session_key: str) -> str:
        """Return (creating & starting if needed) the per-session virtual SSH_AUTH_SOCK path."""
        key = (session_key or "").strip()
        if not key:
            raise ValueError("session_key required")
        with self._lock:
            proxy = self._ssh_proxies.get(key)
            if proxy is not None:
                return proxy.start()
            proxy = VirtualSshAgentProxy(
                key,
                runtime_dir=self._runtime_dir,
                default_target=self._default_ssh_auth_sock,
            )
            sock_path = proxy.start()
            self._ssh_proxies[key] = proxy
            return sock_path

    def bind_ssh_agent(self, session_key: str, target_sock: str | None) -> bool:
        """Live-rebind a session's virtual SSH_AUTH_SOCK (`None` reverts to host default)."""
        key = (session_key or "").strip()
        if not key:
            return False
        with self._lock:
            proxy = self._ssh_proxies.get(key)
            if proxy is None:
                proxy = VirtualSshAgentProxy(
                    key,
                    runtime_dir=self._runtime_dir,
                    default_target=self._default_ssh_auth_sock,
                )
                # Validate rebind before starting & registering so self-bind errors don't leak sockets/threads
                proxy.rebind(target_sock)
                proxy.start()
                self._ssh_proxies[key] = proxy
                return True
            return proxy.rebind(target_sock)

    def close_ssh_agent(self, session_key: str) -> bool:
        """Stop and remove the virtual SSH_AUTH_SOCK proxy for `session_key`."""
        key = (session_key or "").strip()
        if not key:
            return False
        with self._lock:
            proxy = self._ssh_proxies.pop(key, None)
        if proxy is None:
            return False
        proxy.close()
        return True

    def close_all(self) -> None:
        with self._lock:
            tids = list(self._tunnels.keys())
            proxies = list(self._ssh_proxies.values())
            self._ssh_proxies.clear()
        for tid in tids:
            self.close_tunnel(tid)
        for p in proxies:
            p.close()


_DEFAULT_TUN_LOCK = threading.Lock()
_DEFAULT_TUN_MGR: PortTunnelManager | None = None


def get_port_tunnel_manager() -> PortTunnelManager:
    global _DEFAULT_TUN_MGR
    if _DEFAULT_TUN_MGR is None:
        with _DEFAULT_TUN_LOCK:
            if _DEFAULT_TUN_MGR is None:
                mgr = PortTunnelManager()
                try:
                    from kore.multihost.reverse_ws import get_reverse_hub  # noqa: PLC0415
                    mgr.attach_reverse_hub(get_reverse_hub())
                except Exception:  # noqa: BLE001
                    pass
                _DEFAULT_TUN_MGR = mgr
    return _DEFAULT_TUN_MGR
