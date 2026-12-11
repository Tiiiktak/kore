"""Unified session backend router with TTL runtime route caching.

100% Python stdlib only. Decouples koreops / kore-bridge from tmux-first assumptions
by dispatching session I/O (read, write, resize, promote, runtime resolution) across
three equal backends:
  - ``native-pty``: independent persistent/ephemeral per-node PTY daemon (zero tmux)
  - ``structured``: native JSON/ACP structured chat sessions (zero tmux)
  - ``tmux``: optional compatibility backend (SSH attach / adopt existing tmux)

The in-memory ``RuntimeRouteCache`` eliminates redundant ``pty_list`` round-trips
on every keystroke and resize while self-healing on cache miss or session death.
"""

from __future__ import annotations

import base64
import threading
import time
from typing import Any

from .base import SessionRuntime

_DEFAULT_CACHE_TTL_S = 20.0
_DEFAULT_NEG_TTL_S = 8.0


class RuntimeRouteCache:
    """Thread-safe per-(node_ip, full_session_name) runtime cache."""

    def __init__(self, ttl_s: float = _DEFAULT_CACHE_TTL_S, neg_ttl_s: float = _DEFAULT_NEG_TTL_S) -> None:
        self._ttl_s = float(ttl_s)
        self._neg_ttl_s = float(neg_ttl_s)
        self._mu = threading.Lock()
        # key -> (runtime, expires_monotonic)
        self._entries: dict[tuple[str, str], tuple[SessionRuntime, float]] = {}

    def get(self, node_ip: str, full_name: str) -> SessionRuntime | None:
        now = time.monotonic()
        with self._mu:
            hit = self._entries.get((node_ip, full_name))
            if hit is None:
                return None
            runtime, exp = hit
            if exp <= now:
                self._entries.pop((node_ip, full_name), None)
                return None
            return runtime

    def set(self, node_ip: str, full_name: str, runtime: SessionRuntime, ttl_s: float | None = None) -> None:
        ttl = self._ttl_s if ttl_s is None else float(ttl_s)
        with self._mu:
            self._entries[(node_ip, full_name)] = (runtime, time.monotonic() + max(0.5, ttl))

    def invalidate(self, node_ip: str, full_name: str) -> None:
        with self._mu:
            self._entries.pop((node_ip, full_name), None)

    def invalidate_node(self, node_ip: str) -> None:
        with self._mu:
            for k in [k for k in self._entries if k[0] == node_ip]:
                self._entries.pop(k, None)

    def seed_node(self, node_ip: str, pty_names: set[str], structured_names: set[str] | None = None) -> None:
        """Refresh cache entries for a node from a bulk listing (e.g. roster scan)."""
        exp = time.monotonic() + self._ttl_s
        with self._mu:
            for name in pty_names:
                self._entries[(node_ip, name)] = ("native-pty", exp)
            if structured_names:
                for name in structured_names:
                    self._entries[(node_ip, name)] = ("structured", exp)

    def clear(self) -> None:
        with self._mu:
            self._entries.clear()


class BackendRouter:
    """Single routing entry point for terminal/session I/O across all backends."""

    def __init__(self, cache: RuntimeRouteCache | None = None) -> None:
        self.cache = cache or RuntimeRouteCache()

    def remember(self, node_ip: str, full_name: str, runtime: SessionRuntime) -> None:
        self.cache.set(node_ip, full_name, runtime)

    def forget(self, node_ip: str, full_name: str) -> None:
        self.cache.invalidate(node_ip, full_name)

    def is_native_pty(self, br: Any, node_ip: str, full_name: str) -> bool:
        """Fast check whether (node_ip, full_name) belongs to the native-pty daemon."""
        cached = self.cache.get(node_ip, full_name)
        if cached is not None:
            return cached == "native-pty"
        try:
            extra = br.node_runtime_call(node_ip, "pty_list", {}, timeout=5)
            pty_names = {str(s.get("name") or "") for s in (extra.get("sessions") or []) if s.get("name")}
            if pty_names:
                self.cache.seed_node(node_ip, pty_names)
            if full_name in pty_names:
                return True
            # Cache negative result briefly so tmux keystrokes avoid repeated pty_list calls
            self.cache.set(node_ip, full_name, "tmux", ttl_s=_DEFAULT_NEG_TTL_S)
        except Exception:  # noqa: BLE001 - legacy remote agent or daemon not started
            self.cache.set(node_ip, full_name, "tmux", ttl_s=_DEFAULT_NEG_TTL_S)
        return False

    def write_pty_input(
        self,
        br: Any,
        node_ip: str,
        full_name: str,
        raw: bytes,
        codepoint_count: int,
    ) -> dict[str, Any] | None:
        """Route keystroke bytes to native-pty if owned by PtyDaemon; else return None."""
        if not self.is_native_pty(br, node_ip, full_name):
            return None
        with br.session_lock(node_ip, full_name):
            wr = br.node_runtime_call(
                node_ip,
                "pty_write",
                {"session": full_name, "data_b64": base64.b64encode(raw).decode("ascii")},
                timeout=15,
            )
        if not wr.get("ok") and "not found" in str(wr.get("error") or "").lower():
            self.cache.invalidate(node_ip, full_name)
            return None
        return {
            "ok": bool(wr.get("ok")),
            "echo": False,
            "screen_only": True,
            "runtime": "native-pty",
            "error": str(wr.get("error") or ""),
            "sent_codepoints": codepoint_count,
            "sent_bytes": len(raw),
        }

    def resize_pty(
        self,
        br: Any,
        node_ip: str,
        full_name: str,
        cols: int,
        rows: int,
        *,
        auto: bool = False,
        owner: str = "",
    ) -> dict[str, Any] | None:
        """Route terminal resize to native-pty if owned by PtyDaemon; else return None."""
        if not self.is_native_pty(br, node_ip, full_name):
            return None
        with br.session_lock(node_ip, full_name):
            rr = br.node_runtime_call(
                node_ip,
                "pty_resize",
                {
                    "session": full_name,
                    "cols": int(cols),
                    "rows": int(rows),
                    "auto": bool(auto),
                    "owner": owner,
                    "force": True,
                },
                timeout=15,
            )
        if not rr.get("ok") and "not found" in str(rr.get("error") or "").lower():
            self.cache.invalidate(node_ip, full_name)
            return None
        return {
            "ok": bool(rr.get("ok")),
            "runtime": "native-pty",
            "cols": int(cols),
            "rows": int(rows),
            "asked": {"cols": int(cols), "rows": int(rows), "auto": bool(auto)},
            "error": str(rr.get("error") or ""),
        }

    def read_pty(
        self,
        br: Any,
        node_ip: str,
        full_name: str,
        *,
        lines: int = 120,
        ansi: bool = False,
        max_bytes: int = 262144,
    ) -> dict[str, Any] | None:
        """Read trailing output from native-pty if owned by PtyDaemon; else return None."""
        if not self.is_native_pty(br, node_ip, full_name):
            return None
        res = br.node_runtime_call(
            node_ip,
            "pty_read",
            {
                "session": full_name,
                "lines": max(1, int(lines or 120)),
                "ansi": bool(ansi),
                "max_bytes": max(4096, int(max_bytes or 262144)),
            },
            timeout=10,
        )
        if not res.get("ok"):
            if "not found" in str(res.get("error") or "").lower():
                self.cache.invalidate(node_ip, full_name)
            return None
        return {
            "ok": True,
            "runtime": "native-pty",
            "node_ip": node_ip,
            "name": full_name,
            "text": str(res.get("text") or ""),
            "cols": int(res.get("cols") or 120),
            "rows": int(res.get("rows") or 36),
            "status": str(res.get("status") or "running"),
        }

    def promote_pty(self, br: Any, node_ip: str, full_name: str) -> dict[str, Any]:
        """Promote an ephemeral native-pty session into a persistent sidebar session."""
        with br.session_lock(node_ip, full_name):
            res = br.node_runtime_call(
                node_ip,
                "pty_promote",
                {"session": full_name},
                timeout=15,
            )
            if not res.get("ok"):
                return {"ok": False, "error": str(res.get("error") or "pty promote failed")}
            sess = res.get("session") or {}
            br.register(
                full_name,
                node_ip,
                str(sess.get("cwd") or "~"),
                str(sess.get("role") or ""),
                provider=str(sess.get("provider") or "shell"),
                runtime="native-pty",
                view=str(sess.get("default_view") or "terminal"),
            )
            self.remember(node_ip, full_name, "native-pty")
            return {"ok": True, "node_ip": node_ip, "name": full_name, "session": sess}


# Shared process-local singleton router
default_router = BackendRouter()
