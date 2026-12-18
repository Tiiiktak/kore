"""Unified session backend router with TTL runtime route caching.

100% Python stdlib only. Decouples koreops / kore-bridge from tmux-first assumptions
by dispatching session I/O (read, write, resize, own_block, undo_close, in_process_tap,
promote, entity IDs, runtime resolution) across three equal backends:
  - ``native-pty``: independent persistent/ephemeral per-node PTY daemon (zero tmux)
  - ``structured``: native JSON/ACP structured chat sessions (zero tmux)
  - ``tmux``: optional compatibility backend (SSH attach / adopt existing tmux)

The in-memory ``RuntimeRouteCache`` eliminates redundant ``pty_list`` round-trips
on every keystroke and resize while self-healing on cache miss or session death.
"""

from __future__ import annotations

import base64
import os
import threading
import time
from typing import Any, Callable

from kore.protocols.entity_ids import (
    DEFAULT_BLOCK_REGISTRY,
    AsyncEntityMirror,
    BlockTypeRegistry,
    BlockTypeSpec,
    EntityRegistry,
    default_local_entity_registry_path,
    new_entity_id,
    normalize_node_ip,
    open_local_entity_registry,
)

from .base import SessionRuntime
from .native_pty import (
    DEFAULT_ATTACH_REPLAY_MAX_BYTES,
    DEFAULT_OWNERSHIP_GRACE_S,
    DEFAULT_UNDOABLE_SECS,
    NativePtyTap,
    _resolve_pty_state_dir_and_shared,
    default_entity_registry_path,
    in_process_tap as _native_in_process_tap,
    pty_runtime_dir,
)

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
        """Refresh cache entries for a node from a bulk listing (evicting vanished PTY/structured sessions)."""
        exp = time.monotonic() + self._ttl_s
        with self._mu:
            for k, (rt, _) in list(self._entries.items()):
                if k[0] != node_ip:
                    continue
                if rt == "native-pty" and k[1] not in pty_names:
                    self._entries.pop(k, None)
                elif structured_names is not None and rt == "structured" and k[1] not in structured_names:
                    self._entries.pop(k, None)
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

    def __init__(
        self,
        cache: RuntimeRouteCache | None = None,
        *,
        entity_registry: EntityRegistry | None = None,
        block_registry: BlockTypeRegistry | None = None,
        runtime_dir: str | None = None,
        mounts_path: str = "/proc/mounts",
        entity_mirror: AsyncEntityMirror | None = None,
    ) -> None:
        self.cache = cache or RuntimeRouteCache()
        self._entity_registry = entity_registry
        self._entity_registry_path = entity_registry.path if entity_registry is not None else ""
        self._entity_registry_key: tuple[str, str] = (
            (self._entity_registry_path, self._entity_registry_path)
            if self._entity_registry_path
            else ("", "")
        )
        self._runtime_dir = runtime_dir
        self._mounts_path = mounts_path
        self._entity_mirror = entity_mirror
        self._entity_lock = threading.Lock()
        self.block_registry = block_registry or DEFAULT_BLOCK_REGISTRY

    def _get_entity_registry(self) -> EntityRegistry:
        with self._entity_lock:
            if self._entity_registry is not None and self._entity_registry_path:
                return self._entity_registry
            durable_dir, on_shared = _resolve_pty_state_dir_and_shared(
                runtime_dir=self._runtime_dir,
                mounts_path=self._mounts_path,
            )
            durable_path = os.path.join(durable_dir, "entities.json")
            explicit_state_env = bool(
                os.environ.get("KORE_PTY_STATE_DIR", "").strip()
                or os.environ.get("KORE_STATE_HOME", "").strip()
            )
            if on_shared or not explicit_state_env:
                local_path = default_local_entity_registry_path(self._runtime_dir)
                mirror_durable = durable_path if durable_path != local_path else ""
                cache_key = (local_path, mirror_durable or local_path)
                if self._entity_registry is None or self._entity_registry_key != cache_key:
                    if mirror_durable:
                        self._entity_registry = open_local_entity_registry(
                            local_path,
                            durable_path=mirror_durable,
                            mirror=self._entity_mirror,
                        )
                    else:
                        self._entity_registry = EntityRegistry(local_path)
                    self._entity_registry_key = cache_key
            else:
                cache_key = (durable_path, durable_path)
                if self._entity_registry is None or self._entity_registry_key != cache_key:
                    self._entity_registry = EntityRegistry(durable_path)
                    self._entity_registry_key = cache_key
            return self._entity_registry

    def get_block_type(self, type_id_or_canonical: str) -> BlockTypeSpec | None:
        """Resolve a BlockTypeSpec from the pluggable BlockTypeRegistry."""
        return self.block_registry.get(type_id_or_canonical)

    def list_block_types(self) -> list[dict[str, Any]]:
        """List all registered block type descriptors."""
        return [spec.to_dict() for spec in self.block_registry.list_types()]

    def ensure_entity_id(
        self,
        kind: str,
        node_ip: str,
        full_name: str,
        *,
        label: str = "",
        block_type: str = "terminal",
        pane_index: int = 0,
    ) -> str:
        """Return or mint an immutable UUID entity ID for ``(kind, node_ip/full_name[/pane])``."""
        spec = self.block_registry.get(block_type) if block_type else None
        norm_bt = spec.type_id if spec is not None else str(block_type or "terminal")
        norm_ip = normalize_node_ip(node_ip)
        norm_kind = str(kind or "").strip().lower()
        if norm_kind == "block" and "/" not in str(full_name):
            key = f"{norm_ip}/{full_name}/{int(pane_index)}"
        else:
            key = f"{norm_ip}/{full_name}"
        try:
            return self._get_entity_registry().ensure(
                norm_kind, key, label=label or full_name, block_type=norm_bt
            )
        except OSError:
            return new_entity_id(norm_kind)

    def resolve_entity(self, entity_id: str) -> dict[str, Any] | None:
        """Resolve metadata for an immutable entity ID."""
        return self._get_entity_registry().resolve(entity_id)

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
            if not isinstance(extra, dict) or not extra.get("ok"):
                # Do NOT negatively cache "tmux" on failed/transient pty_list RPCs.
                return False
            pty_names = {str(s.get("name") or "") for s in (extra.get("sessions") or []) if s.get("name")}
            self.cache.seed_node(node_ip, pty_names)
            if full_name in pty_names:
                return True
            # Cache negative result briefly only after an authoritative ok=True pty_list,
            # without clobbering a known "structured" session entry.
            if self.cache.get(node_ip, full_name) != "structured":
                self.cache.set(node_ip, full_name, "tmux", ttl_s=_DEFAULT_NEG_TTL_S)
        except Exception:  # noqa: BLE001 - transient error or unreachable daemon; do not poison cache
            return False
        return False

    def in_process_tap(
        self,
        session: str,
        *,
        since_seq: int = 0,
        runtime_dir: str | None = None,
        client_id: str = "",
        on_event: Callable[[dict[str, Any]], None] | None = None,
        hist_lines: int = 400,
        max_bytes: int = DEFAULT_ATTACH_REPLAY_MAX_BYTES,
    ) -> NativePtyTap:
        """Open a zero-subprocess in-process tap directly against local PtyDaemon (REX-07)."""
        return _native_in_process_tap(
            session,
            since_seq=since_seq,
            runtime_dir=runtime_dir,
            client_id=client_id,
            on_event=on_event,
            hist_lines=hist_lines,
            max_bytes=max_bytes,
        )

    def write_pty_input(
        self,
        br: Any,
        node_ip: str,
        full_name: str,
        raw: bytes,
        codepoint_count: int,
        *,
        submit: bool = False,
        bracketed_paste: bool = False,
    ) -> dict[str, Any] | None:
        """Route keystroke bytes to native-pty if owned by PtyDaemon; else return None."""
        if not self.is_native_pty(br, node_ip, full_name):
            return None
        params: dict[str, Any] = {
            "session": full_name,
            "data_b64": base64.b64encode(raw).decode("ascii"),
        }
        if submit:
            params["submit"] = True
        if bracketed_paste:
            params["bracketed_paste"] = True
        with br.session_lock(node_ip, full_name):
            wr = br.node_runtime_call(node_ip, "pty_write", params, timeout=15)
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
        pixel_w: int = 0,
        pixel_h: int = 0,
        auto: bool = False,
        owner: str = "",
        force: bool | None = None,
    ) -> dict[str, Any] | None:
        """Route terminal resize to native-pty if owned by PtyDaemon; else return None."""
        if not self.is_native_pty(br, node_ip, full_name):
            return None
        req_cols = int(cols)
        req_rows = int(rows)
        # auto=True with non-positive dimensions means release/auto-fit without forcing a 0x0 resize.
        if auto and (req_cols <= 0 or req_rows <= 0):
            if owner:
                with br.session_lock(node_ip, full_name):
                    rr = br.node_runtime_call(
                        node_ip,
                        "pty_own_block",
                        {"session": full_name, "client_id": owner, "action": "disown"},
                        timeout=15,
                    )
                if not rr.get("ok") and "not found" in str(rr.get("error") or "").lower():
                    self.cache.invalidate(node_ip, full_name)
                    return None
                return {
                    "ok": bool(rr.get("ok")),
                    "runtime": "native-pty",
                    "cols": int(rr.get("cols") or 0),
                    "rows": int(rr.get("rows") or 0),
                    "asked": {"cols": req_cols, "rows": req_rows, "auto": True},
                    "error": str(rr.get("error") or ""),
                }
            info = self.inspect_pty(br, node_ip, full_name)
            if info is None:
                return None
            sess = info.get("session") or {}
            return {
                "ok": True,
                "runtime": "native-pty",
                "cols": int(sess.get("cols") or 0),
                "rows": int(sess.get("rows") or 0),
                "asked": {"cols": req_cols, "rows": req_rows, "auto": True},
                "error": "",
            }

        if force is not None:
            eff_force = bool(force)
        elif auto or owner:
            # Never force-steal ownership when an explicit owner is provided or auto=True.
            eff_force = False
        else:
            eff_force = True

        params: dict[str, Any] = {
            "session": full_name,
            "cols": req_cols,
            "rows": req_rows,
            "auto": bool(auto),
            "owner": owner,
            "force": eff_force,
        }
        if pixel_w > 0:
            params["pixel_w"] = int(pixel_w)
        if pixel_h > 0:
            params["pixel_h"] = int(pixel_h)
        with br.session_lock(node_ip, full_name):
            rr = br.node_runtime_call(node_ip, "pty_resize", params, timeout=15)
        if not rr.get("ok") and "not found" in str(rr.get("error") or "").lower():
            self.cache.invalidate(node_ip, full_name)
            return None
        res: dict[str, Any] = {
            "ok": bool(rr.get("ok")),
            "runtime": "native-pty",
            "cols": int(rr.get("cols") or req_cols),
            "rows": int(rr.get("rows") or req_rows),
            "asked": {"cols": req_cols, "rows": req_rows, "auto": bool(auto)},
            "error": str(rr.get("error") or ""),
        }
        if rr.get("rejected"):
            res["rejected"] = True
        if rr.get("reason"):
            res["reason"] = str(rr["reason"])
        if rr.get("owner"):
            res["owner"] = str(rr["owner"])
        return res

    def own_block(
        self,
        br: Any,
        node_ip: str,
        full_name: str,
        *,
        client_id: str,
        action: str = "take",
        cols: int = 0,
        rows: int = 0,
        pixel_w: int = 0,
        pixel_h: int = 0,
    ) -> dict[str, Any] | None:
        """Route Per-Block priority ownership (take/request/disown) to native-pty (REX-08)."""
        if not self.is_native_pty(br, node_ip, full_name):
            return None
        with br.session_lock(node_ip, full_name):
            res = br.node_runtime_call(
                node_ip,
                "pty_own_block",
                {
                    "session": full_name,
                    "client_id": client_id,
                    "action": action,
                    "cols": int(cols),
                    "rows": int(rows),
                    "pixel_w": int(pixel_w),
                    "pixel_h": int(pixel_h),
                },
                timeout=10,
            )
        if not res.get("ok") and "not found" in str(res.get("error") or "").lower():
            self.cache.invalidate(node_ip, full_name)
            return None
        return dict(res)

    def undo_close(
        self,
        br: Any,
        node_ip: str,
        *,
        action: str = "close",
        full_name: str = "",
        undo_id: str = "",
        undoable_for_secs: int = DEFAULT_UNDOABLE_SECS,
    ) -> dict[str, Any]:
        """Route soft-close (undoable_for_secs) or restore (undo_close) to native-pty (REX-09)."""
        act = str(action or "close").strip().lower()
        if act == "restore":
            res = br.node_runtime_call(
                node_ip,
                "pty_undo_close",
                {"undo_id": undo_id or full_name, "session": full_name},
                timeout=10,
            )
            if res.get("ok"):
                sess = res.get("session") or {}
                restored_name = str(sess.get("name") or full_name)
                if restored_name:
                    self.remember(node_ip, restored_name, "native-pty")
            return dict(res)
        if act == "list":
            return dict(br.node_runtime_call(node_ip, "pty_list_undoable", {}, timeout=10))
        with br.session_lock(node_ip, full_name):
            res = br.node_runtime_call(
                node_ip,
                "pty_close",
                {
                    "session": full_name,
                    "undoable_for_secs": int(undoable_for_secs),
                },
                timeout=10,
            )
        if res.get("ok"):
            self.forget(node_ip, full_name)
        return dict(res)

    def read_pty(
        self,
        br: Any,
        node_ip: str,
        full_name: str,
        *,
        lines: int = 120,
        ansi: bool = False,
        screen: bool = False,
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
                "screen": bool(screen),
                "max_bytes": max(4096, int(max_bytes or 262144)),
            },
            timeout=10,
        )
        if not res.get("ok"):
            err = str(res.get("error") or "")
            if "not found" in err.lower():
                self.cache.invalidate(node_ip, full_name)
                return None
            return {
                "ok": False,
                "runtime": "native-pty",
                "node_ip": node_ip,
                "name": full_name,
                "error": err or "pty read failed",
            }
        cols = int(res.get("cols") or 120)
        rows = int(res.get("rows") or 36)
        cx_raw = res.get("cursor_x")
        cy_raw = res.get("cursor_y")
        return {
            "ok": True,
            "runtime": "native-pty",
            "node_ip": node_ip,
            "name": full_name,
            "text": str(res.get("text") or ""),
            "cols": cols,
            "rows": rows,
            "cursor_x": int(cx_raw) if isinstance(cx_raw, int) else 0,
            "cursor_y": int(cy_raw) if isinstance(cy_raw, int) else max(0, rows - 1),
            "cursor_vis": bool(res.get("cursor_vis", True)),
            "alt": bool(res.get("alt", False)),
            "status": str(res.get("status") or "running"),
            "seq": int(res.get("seq") or 0),
        }

    def snapshot_pty(
        self,
        br: Any,
        node_ip: str,
        full_name: str,
        *,
        compress: bool = True,
        fmt: str = "wire",
        include_scrollback: bool = True,
    ) -> dict[str, Any] | None:
        """Fetch an authoritative VtEngine viewport-first snapshot + mode_bits from native-pty."""
        if not self.is_native_pty(br, node_ip, full_name):
            return None
        params: dict[str, Any] = {
            "session": full_name,
            "compress": bool(compress),
            "format": fmt,
        }
        if not include_scrollback:
            params["include_scrollback"] = False
        res = br.node_runtime_call(
            node_ip,
            "pty_snapshot",
            params,
            timeout=10,
        )
        if not res.get("ok"):
            err = str(res.get("error") or "")
            if "not found" in err.lower():
                self.cache.invalidate(node_ip, full_name)
                return None
            return {
                "ok": False,
                "runtime": "native-pty",
                "node_ip": node_ip,
                "name": full_name,
                "error": err or "pty read failed",
            }
        return dict(res)

    def recovery_snapshot_pty(
        self,
        br: Any,
        node_ip: str,
        full_name: str,
        *,
        compress: bool = True,
        fmt: str = "wire",
    ) -> dict[str, Any] | None:
        """Fetch a viewport-only atomic Mode-2026 recovery snapshot for slow consumers."""
        if not self.is_native_pty(br, node_ip, full_name):
            return None
        res = br.node_runtime_call(
            node_ip,
            "pty_recovery_snapshot",
            {"session": full_name, "compress": bool(compress), "format": fmt},
            timeout=10,
        )
        if not res.get("ok"):
            err_low = str(res.get("error") or "").lower()
            if "not found" in err_low:
                self.cache.invalidate(node_ip, full_name)
                return None
            # Graceful fallback for older remote node agents without pty_recovery_snapshot
            if "unknown" in err_low or "unsupported" in err_low:
                return self.snapshot_pty(
                    br,
                    node_ip,
                    full_name,
                    compress=compress,
                    fmt=fmt,
                    include_scrollback=False,
                )
            return None
        return dict(res)

    def inspect_pty(
        self,
        br: Any,
        node_ip: str,
        full_name: str,
    ) -> dict[str, Any] | None:
        """Fetch live PTY introspection metadata (live_cwd, fg_pid, fg_process, descendants)."""
        if not self.is_native_pty(br, node_ip, full_name):
            return None
        res = br.node_runtime_call(
            node_ip,
            "pty_info",
            {"session": full_name},
            timeout=10,
        )
        sess: dict[str, Any] | None = None
        if isinstance(res, dict) and res.get("ok") and isinstance(res.get("session"), dict):
            sess = dict(res["session"])
        else:
            err_low = str((res or {}).get("error") or "").lower() if isinstance(res, dict) else ""
            if "not found" in err_low:
                self.cache.invalidate(node_ip, full_name)
                return None
            # Fallback to pty_list if older agent lacks pty_info
            lst = br.node_runtime_call(node_ip, "pty_list", {}, timeout=10)
            if isinstance(lst, dict) and lst.get("ok"):
                for item in lst.get("sessions") or []:
                    if isinstance(item, dict) and str(item.get("name") or "") == full_name:
                        sess = dict(item)
                        break
        if sess is None:
            return None
        return {
            "ok": True,
            "runtime": "native-pty",
            "node_ip": node_ip,
            "name": full_name,
            "entity_id": str(sess.get("entity_id") or ""),
            "live_cwd": str(sess.get("live_cwd") or sess.get("resolved_cwd") or sess.get("cwd") or ""),
            "cwd": str(sess.get("cwd") or ""),
            "resolved_cwd": str(sess.get("resolved_cwd") or ""),
            "osc7_cwd": str(sess.get("osc7_cwd") or ""),
            "osc7_host": str(sess.get("osc7_host") or ""),
            "root_pid": int(sess.get("root_pid") or sess.get("pid") or 0),
            "pid_start_ticks": int(sess.get("pid_start_ticks") or 0),
            "fg_pid": int(sess.get("fg_pid") or sess.get("pid") or 0),
            "fg_pgid": int(sess.get("fg_pgid") or sess.get("pgid") or 0),
            "fg_process": str(sess.get("fg_process") or ""),
            "fg_cmdline": list(sess.get("fg_cmdline") or []),
            "fg_start_ticks": int(sess.get("fg_start_ticks") or 0),
            "descendants": list(sess.get("descendants") or []),
            "title": str(sess.get("title") or ""),
            "status": str(sess.get("status") or "running"),
            "alt_screen": bool(sess.get("alt_screen", False)),
            "cursor_visible": bool(sess.get("cursor_visible", True)),
            "cx": int(sess.get("cx") or 0),
            "cy": int(sess.get("cy") or 0),
            "ground_state": bool(sess.get("ground_state", True)),
            "session": sess,
        }

    def format_slice_pty(
        self,
        br: Any,
        node_ip: str,
        full_name: str,
        *,
        mode: str = "viewport",
        lines: int = 120,
        ansi: bool = False,
        max_bytes: int = 262144,
        inline_limit: int = 524288,
    ) -> dict[str, Any] | None:
        """Fetch a bounded local format slice (or blob_id) from native-pty."""
        if not self.is_native_pty(br, node_ip, full_name):
            return None
        res = br.node_runtime_call(
            node_ip,
            "pty_format_slice",
            {
                "session": full_name,
                "mode": mode,
                "lines": int(lines),
                "ansi": bool(ansi),
                "max_bytes": int(max_bytes),
                "inline_limit": int(inline_limit),
            },
            timeout=10,
        )
        if not res.get("ok"):
            if "not found" in str(res.get("error") or "").lower():
                self.cache.invalidate(node_ip, full_name)
            return None
        return dict(res)

    def blob_read_pty(
        self,
        br: Any,
        node_ip: str,
        blob_id: str,
        *,
        offset: int = 0,
        max_bytes: int = 65536,
    ) -> dict[str, Any]:
        """Read a UTF-8 boundary-safe chunk from PtyDaemon BlobStore."""
        return dict(
            br.node_runtime_call(
                node_ip,
                "pty_blob_read",
                {"blob_id": blob_id, "offset": int(offset), "max_bytes": int(max_bytes)},
                timeout=10,
            )
        )

    def client_disconnect(
        self,
        br: Any,
        node_ip: str,
        client_id: str,
        *,
        grace_s: float = DEFAULT_OWNERSHIP_GRACE_S,
    ) -> dict[str, Any]:
        """Notify PtyDaemon that a WS client disconnected (starts 60s ownership reclaim)."""
        return dict(
            br.node_runtime_call(
                node_ip,
                "pty_client_disconnect",
                {"client_id": client_id, "grace_s": float(grace_s)},
                timeout=10,
            )
        )

    def client_reconnect(self, br: Any, node_ip: str, client_id: str) -> dict[str, Any]:
        """Notify PtyDaemon that a WS client reconnected (reclaims ownership within grace)."""
        return dict(
            br.node_runtime_call(
                node_ip,
                "pty_client_reconnect",
                {"client_id": client_id},
                timeout=10,
            )
        )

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
