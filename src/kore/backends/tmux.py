"""Tmux session backend adapter over an existing kore-bridge module instance.

Delegates all node routing (`sh`), locking (`session_lock`), naming (`norm_name`),
and registry management (`register`/`unregister`) to the provided kore-bridge module
without duplicating bridge internals.
"""

from __future__ import annotations

import shlex
import time
from typing import Any

from .base import (
    AgentProvider,
    SessionMeta,
    SessionSpec,
    build_provider_shell_cmd,
    quote_path,
)

_HEX_CHUNK_BYTES = 256


def _infer_provider(command: str, fallback: AgentProvider = "claude") -> AgentProvider:
    cmd = (command or "").strip().lower()
    if not cmd:
        return fallback
    base = cmd.rsplit("/", 1)[-1]
    if "claude" in base:
        return "claude"
    if base == "agy" or base.startswith("agy-"):
        return "agy"
    if "codex" in base:
        return "codex"
    if base in ("bash", "zsh", "sh", "fish", "dash", "ksh", "tcsh"):
        return "shell"
    return fallback


class TmuxBackend:
    """SessionBackend adapter backed by tmux via a kore-bridge module instance."""

    def __init__(self, bridge: Any, node_ip: str | None = None) -> None:
        self._bridge = bridge
        self._node_ip = node_ip

    @property
    def node_ip(self) -> str:
        if self._node_ip:
            return self._bridge.validate_ip(self._node_ip)
        return self._bridge._local_node_ip()

    def _norm(self, session_id: str) -> str:
        return self._bridge.norm_name(session_id)

    def _target_cwd(self, cwd: str) -> str:
        raw = cwd or "~"
        if raw == "~" or raw.startswith("/") or raw.startswith("~/"):
            return raw
        return f"~/{raw}"

    def _query_pane_facts(self, full_name: str) -> dict[str, Any] | None:
        fmt = "#{pane_width}\t#{pane_height}\t#{pane_pid}\t#{pane_current_command}\t#{pane_current_path}"
        r = self._bridge.sh(
            self.node_ip,
            f"tmux display-message -p -t ={full_name} '{fmt}' 2>/dev/null || echo NONE",
            20,
        )
        out = (r.get("stdout") or "").strip()
        if not out or "NONE" in out:
            return None
        parts = out.split("\t")
        if len(parts) < 5:
            return None
        try:
            cols = int(parts[0])
            rows = int(parts[1])
            pid = int(parts[2]) if parts[2].isdigit() else None
        except ValueError:
            return None
        return {
            "cols": cols,
            "rows": rows,
            "pid": pid,
            "command": parts[3],
            "live_cwd": parts[4],
        }

    def list_sessions(self) -> list[SessionMeta]:
        ip = self.node_ip
        res = self._bridge.kore_list(ip, with_summary=False)
        raw_sessions = res.get("sessions") or []
        metas: list[SessionMeta] = []
        for row in raw_sessions:
            name = str(row.get("name") or "")
            if not name:
                continue
            facts = self._query_pane_facts(name) or {}
            command = str(row.get("command") or facts.get("command") or "")
            cwd = str(row.get("live_cwd") or row.get("cwd") or facts.get("live_cwd") or "~")
            metas.append(
                SessionMeta(
                    id=name,
                    name=name,
                    backend="tmux",
                    provider=_infer_provider(command, fallback="claude"),
                    node_ip=str(row.get("node_ip") or ip),
                    cwd=cwd,
                    cols=int(facts.get("cols") or 120),
                    rows=int(facts.get("rows") or 36),
                    status=str(row.get("state") or "idle"),
                    pid=facts.get("pid"),
                    created_at=0.0,
                    role=str(row.get("role") or ""),
                    default_view="terminal",
                )
            )
        return metas

    def create(self, spec: SessionSpec, *, auto_enter: bool = False) -> SessionMeta:
        ip = self.node_ip
        full_name = self._norm(spec.name)
        target_cwd = self._target_cwd(spec.cwd)
        cols = max(1, int(spec.cols or 120))
        rows = max(1, int(spec.rows or 36))

        with self._bridge.session_lock(ip, full_name):
            if self._bridge.has_session(ip, full_name):
                raise FileExistsError(f"session {full_name!r} already exists on {ip}")

            env_prefix = ""
            if spec.env:
                env_prefix = "".join(
                    f"{k}={shlex.quote(str(v))} " for k, v in spec.env.items()
                )

            inner = ""
            if spec.command:
                cmd_str = " ".join(shlex.quote(str(a)) for a in spec.command)
                inner = f"cd {quote_path(target_cwd)} && {env_prefix}{cmd_str}"
            elif spec.provider != "shell":
                inner = build_provider_shell_cmd(
                    spec.provider,
                    target_cwd,
                    resume_id=spec.resume_id,
                )
                if env_prefix:
                    # Prepend caller env overrides right after `cd ... && `
                    prefix_marker = " && "
                    if prefix_marker in inner:
                        head, tail = inner.split(prefix_marker, 1)
                        inner = f"{head}{prefix_marker}{env_prefix}{tail}"
                    else:
                        inner = f"{env_prefix}{inner}"

            parts = [
                f"tmux new-session -d -s {full_name} -x {cols} -y {rows} -c {quote_path(target_cwd)}"
            ]
            if inner:
                parts.append(f"tmux send-keys -t {full_name} {shlex.quote(inner)}")
                if auto_enter:
                    parts.append(f"tmux send-keys -t {full_name} Enter")
            parts.append("echo OK")

            r = self._bridge.sh(ip, " && ".join(parts), 30)
            if "OK" not in (r.get("stdout") or ""):
                err = (r.get("stderr") or r.get("stdout") or "tmux new-session failed").strip()
                raise RuntimeError(err)

            self._bridge.register(full_name, ip, spec.cwd, spec.role)
            facts = self._query_pane_facts(full_name) or {}

        return SessionMeta(
            id=full_name,
            name=full_name,
            backend="tmux",
            provider=spec.provider,
            node_ip=ip,
            cwd=spec.cwd,
            cols=int(facts.get("cols") or cols),
            rows=int(facts.get("rows") or rows),
            status="created",
            pid=facts.get("pid"),
            created_at=time.time(),
            role=spec.role,
            default_view=spec.view,
        )

    def write(self, session_id: str, data: bytes) -> None:
        if not data:
            return
        ip = self.node_ip
        full_name = self._norm(session_id)
        with self._bridge.session_lock(ip, full_name):
            if not self._bridge.has_session(ip, full_name):
                raise KeyError(f"session {full_name!r} not found on {ip}")
            for i in range(0, len(data), _HEX_CHUNK_BYTES):
                chunk = data[i : i + _HEX_CHUNK_BYTES]
                hex_tokens = " ".join(f"{b:02x}" for b in chunk)
                r = self._bridge.sh(
                    ip, f"tmux send-keys -t {full_name} -H {hex_tokens}", 20
                )
                if int(r.get("rc") or 0) != 0:
                    raise RuntimeError(
                        (r.get("stderr") or r.get("stdout") or "tmux send-keys failed").strip()
                    )

    def resize(
        self, session_id: str, cols: int, rows: int, *, owner: str = ""
    ) -> dict[str, Any]:
        ip = self.node_ip
        full_name = self._norm(session_id)
        c = int(cols)
        r_count = int(rows)
        if c < 1 or r_count < 1:
            raise ValueError(f"invalid terminal dimensions: {c}x{r_count}")
        with self._bridge.session_lock(ip, full_name):
            if not self._bridge.has_session(ip, full_name):
                return {"ok": False, "error": f"session {full_name!r} not found on {ip}"}
            res = self._bridge.sh(
                ip,
                f"tmux resize-window -t {full_name} -x {c:d} -y {r_count:d} 2>&1",
                20,
            )
            rc = int(res.get("rc") or 0)
            return {
                "ok": rc == 0,
                "cols": c,
                "rows": r_count,
                "owner": owner,
                "error": "" if rc == 0 else (res.get("stdout") or res.get("stderr") or "").strip(),
            }

    def kill(self, session_id: str) -> bool:
        ip = self.node_ip
        res = self._bridge.kore_stop(ip, session_id)
        return bool(res.get("ok"))

    def get_meta(self, session_id: str) -> SessionMeta | None:
        ip = self.node_ip
        full_name = self._norm(session_id)
        if not self._bridge.has_session(ip, full_name):
            return None
        facts = self._query_pane_facts(full_name) or {}
        reg = self._bridge.load_registry()
        rec = reg.get(full_name) if isinstance(reg, dict) else None
        if not isinstance(rec, dict):
            rec = {}
        pane = ""
        try:
            pane = self._bridge.capture(ip, full_name, 40)
        except Exception:  # noqa: BLE001
            pass
        state = self._bridge.session_state(ip, full_name, pane)
        return SessionMeta(
            id=full_name,
            name=full_name,
            backend="tmux",
            provider=_infer_provider(str(facts.get("command") or ""), fallback="claude"),
            node_ip=ip,
            cwd=str(facts.get("live_cwd") or rec.get("cwd") or "~"),
            cols=int(facts.get("cols") or 120),
            rows=int(facts.get("rows") or 36),
            status=state,
            pid=facts.get("pid"),
            created_at=0.0,
            role=str(rec.get("role") or ""),
            default_view="terminal",
        )
