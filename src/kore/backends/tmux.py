"""Tmux session backend adapter over an existing kore-bridge module instance.

Delegates all node routing (`sh`), locking (`session_lock`), naming (`norm_name`),
and registry management (`register`/`unregister`) to the provided kore-bridge module
without duplicating bridge internals.
"""

from __future__ import annotations

import os
import re
import shlex
import time
from typing import Any, Mapping

from kore.protocols.entity_ids import (
    EntityRegistry,
    default_local_entity_registry_path,
    normalize_node_ip,
)
from kore.protocols.osc7577 import generate_osc7577_token

from .base import (
    AgentProvider,
    SessionMeta,
    SessionSpec,
    build_kore_terminal_env,
    build_provider_shell_cmd,
    quote_path,
    runtime_dir,
)

_HEX_CHUNK_BYTES = 256
_ENV_KEY_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]{0,63}\Z")
_TMUX_SESSION_NAME_RE = re.compile(r"^[A-Za-z0-9_-]{1,64}\Z")
_SENSITIVE_TMUX_KEYS = frozenset({"KORE_WB_TOKEN", "OSC7577_TOKEN", "KORE_OSC7577_TOKEN"})
# tmux >= 3.2 unconditionally overwrites these in the child pane environment
# after applying `-e` / session environment, so we restore them via `exec env`
# in the initial pane shell launch command (never touching secret tokens).
_TMUX_OVERRIDDEN_ENV_KEYS = ("TERM_PROGRAM", "TERM_PROGRAM_VERSION")


def validate_tmux_env(env: Mapping[str, Any] | None) -> list[tuple[str, str]]:
    """Strictly validate env var keys and values before passing to tmux or a shell.

    Rejects non-identifier keys (blocking shell injection and tmux `-u`/`-g` option
    injection) and rejects NUL/CR/LF bytes in values (blocking newline command injection).
    """
    if not env:
        return []
    pairs: list[tuple[str, str]] = []
    for raw_k, raw_v in env.items():
        k = str(raw_k)
        v = str(raw_v)
        if not _ENV_KEY_RE.match(k):
            raise ValueError(f"invalid environment variable name: {raw_k!r}")
        if "\x00" in v or "\r" in v or "\n" in v:
            raise ValueError(f"invalid control character in environment variable value for {k!r}")
        pairs.append((k, v))
    return pairs


def _build_tmux_pane_shell_cmd(protected_pairs: list[tuple[str, str]]) -> str:
    """Build a shell-quoted initial pane command preserving tmux-overwritten env vars."""
    if not protected_pairs:
        return ""
    assigns = " ".join(f"{k}={shlex.quote(v)}" for k, v in protected_pairs)
    inner_sh = (
        '_kore_sh="${SHELL:-/bin/sh}"; '
        'command -v "$_kore_sh" >/dev/null 2>&1 || _kore_sh=/bin/sh; '
        f'exec env {assigns} "$_kore_sh"'
    )
    return shlex.quote(inner_sh)


def _mint_tmux_entity_ids(
    node_ip: str,
    full_name: str,
    *,
    entity_id: str = "",
    block_type: str = "terminal",
    rt_dir: str | None = None,
) -> tuple[str, str]:
    """Mint or retrieve immutable `session:` and `block:` entity IDs for a tmux session."""
    norm_ip = normalize_node_ip(node_ip)
    reg_path = default_local_entity_registry_path(rt_dir)
    reg = EntityRegistry(reg_path)
    sid = str(entity_id or "").strip() or reg.ensure(
        "session", f"{norm_ip}/{full_name}", label=full_name, block_type=block_type
    )
    bid = (
        sid
        if sid.startswith("block:")
        else reg.ensure(
            "block", f"{norm_ip}/{full_name}/0", label=full_name, block_type=block_type
        )
    )
    return sid, bid


def build_tmux_new_session_cmd(
    full_name: str,
    target_cwd: str,
    term_env: Mapping[str, str],
    *,
    cols: int | None = None,
    rows: int | None = None,
    inner: str = "",
    auto_enter: bool = False,
) -> str:
    """Build a POSIX shell command creating a tmux session with clean KORE_* env injection.

    Uses `tmux new-session -e K=V` (tmux >= 3.2) and automatically falls back on older tmux
    to `tmux new-session` + `tmux set-environment` + `tmux respawn-pane -k` so tokens are
    NEVER echoed into pane scrollback.
    """
    if not isinstance(full_name, str) or not _TMUX_SESSION_NAME_RE.match(full_name):
        raise ValueError(f"invalid tmux session name: {full_name!r}")
    if inner and ("\x00" in inner or "\r" in inner or "\n" in inner):
        raise ValueError("launch command must not contain NUL or newline characters")

    geom = ""
    if cols is not None and rows is not None:
        geom = f" -x {int(cols)} -y {int(rows)}"
    base_new = f"tmux new-session -d -s {full_name}{geom} -c {quote_path(target_cwd)}"

    clean_pairs = validate_tmux_env(term_env)
    protected_pairs = [
        (k, v)
        for k, v in clean_pairs
        if k in _TMUX_OVERRIDDEN_ENV_KEYS and k not in _SENSITIVE_TMUX_KEYS
    ]
    pane_cmd = _build_tmux_pane_shell_cmd(protected_pairs)
    pane_suffix = f" {pane_cmd}" if pane_cmd else ""

    if clean_pairs:
        e_flags = " ".join(f"-e {shlex.quote(f'{k}={v}')}" for k, v in clean_pairs)
        set_env_cmds = " && ".join(
            f"tmux set-environment -t ={full_name} -- {shlex.quote(k)} {shlex.quote(v)}"
            for k, v in clean_pairs
        )
        # Try `-e` first (tmux >= 3.2); if rejected on tmux < 3.2, fall back to
        # `set-environment` + `respawn-pane -k` (restarts pane shell with env, zero echo!).
        # Also apply `set-environment` on the `-e` path so subsequent windows/panes inherit KORE_*.
        # Launch the initial pane shell via `exec env TERM_PROGRAM=...` so tmux >= 3.2 cannot
        # overwrite TERM_PROGRAM / TERM_PROGRAM_VERSION back to "tmux".
        create_part = (
            f"(({base_new} {e_flags}{pane_suffix} 2>/dev/null && {set_env_cmds}) || "
            f"({base_new} && {set_env_cmds} && tmux respawn-pane -k -t ={full_name}:{pane_suffix}))"
        )
    else:
        create_part = base_new

    parts = [create_part]
    if inner:
        parts.append(f"tmux send-keys -t ={full_name}: -l -- {shlex.quote(inner)}")
        if auto_enter:
            parts.append(f"tmux send-keys -t ={full_name}: Enter")
    parts.append("echo OK")
    return " && ".join(parts)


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
            f"tmux display-message -p -t ={full_name}: '{fmt}' 2>/dev/null",
            20,
        )
        if int(r.get("rc") or 0) != 0:
            return None
        out = (r.get("stdout") or "").strip()
        if not out:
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
            row_ip = str(row.get("node_ip") or ip)
            eid = str(row.get("entity_id") or "")
            if not eid:
                try:
                    eid = EntityRegistry(default_local_entity_registry_path()).key_to_id(
                        "session", f"{normalize_node_ip(row_ip)}/{name}"
                    ) or ""
                except Exception:  # noqa: BLE001
                    eid = ""
            metas.append(
                SessionMeta(
                    id=name,
                    name=name,
                    backend="tmux",
                    provider=_infer_provider(command, fallback="claude"),
                    node_ip=row_ip,
                    cwd=cwd,
                    cols=int(facts.get("cols") or 120),
                    rows=int(facts.get("rows") or 36),
                    status=str(row.get("state") or "idle"),
                    pid=facts.get("pid"),
                    created_at=0.0,
                    role=str(row.get("role") or ""),
                    default_view="terminal",
                    entity_id=eid,
                )
            )
        return metas

    def create(self, spec: SessionSpec, *, auto_enter: bool = False) -> SessionMeta:
        ip = self.node_ip
        full_name = self._norm(spec.name)
        target_cwd = self._target_cwd(spec.cwd)
        cols = max(1, int(spec.cols or 120))
        rows = max(1, int(spec.rows or 36))
        validated_spec_env = dict(validate_tmux_env(spec.env))

        with self._bridge.session_lock(ip, full_name):
            if self._bridge.has_session(ip, full_name):
                raise FileExistsError(f"session {full_name!r} already exists on {ip}")

            entity_id, block_id = _mint_tmux_entity_ids(
                ip,
                full_name,
                entity_id=spec.entity_id,
                block_type=spec.block_type or "terminal",
            )
            osc7577_token = generate_osc7577_token()
            prop_env = validated_spec_env
            prop_fn = getattr(self._bridge, "_build_propagated_cluster_env", None)
            if callable(prop_fn):
                try:
                    prop_env = dict(validate_tmux_env(prop_fn(ip, validated_spec_env)))
                except Exception:  # noqa: BLE001
                    prop_env = validated_spec_env
            term_env = build_kore_terminal_env(
                session_name=full_name,
                block_id=block_id,
                entity_id=entity_id,
                backend="tmux",
                node_ip=ip,
                node_label=prop_env.get("KORE_NODE_LABEL", ""),
                server_url=prop_env.get("KORE_SERVER_URL", ""),
                wb_token=prop_env.get("KORE_WB_TOKEN", ""),
                osc7577_token=osc7577_token,
                provider=spec.provider,
                base_env=os.environ,
                extra_env=prop_env,
                include_base=False,
                strip_tmux=False,
            )

            # All validated caller env vars are injected cleanly via tmux `-e` / `set-environment`;
            # never echo caller env vars into pane scrollback via `send-keys`.
            inner = ""
            if spec.command:
                cmd_str = " ".join(shlex.quote(str(a)) for a in spec.command)
                inner = f"cd {quote_path(target_cwd)} && {cmd_str}"
            elif spec.provider != "shell":
                inner = build_provider_shell_cmd(
                    spec.provider,
                    target_cwd,
                    resume_id=spec.resume_id,
                )

            cmd = build_tmux_new_session_cmd(
                full_name,
                target_cwd,
                term_env,
                cols=cols,
                rows=rows,
                inner=inner,
                auto_enter=auto_enter,
            )

            r = self._bridge.sh(ip, cmd, 30)
            if "OK" not in (r.get("stdout") or ""):
                err = (r.get("stderr") or r.get("stdout") or "tmux new-session failed").strip()
                raise RuntimeError(err)

            try:
                self._bridge.register(
                    full_name,
                    ip,
                    spec.cwd,
                    spec.role,
                    provider=spec.provider,
                    runtime="tmux",
                    view=spec.view,
                )
            except TypeError:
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
            entity_id=entity_id,
            block_type=spec.block_type or "terminal",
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
                    ip, f"tmux send-keys -t ={full_name}: -H {hex_tokens}", 20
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
                f"tmux resize-window -t ={full_name}: -x {c:d} -y {r_count:d} 2>&1",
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
        eid = ""
        try:
            eid = EntityRegistry(default_local_entity_registry_path()).key_to_id(
                "session", f"{normalize_node_ip(ip)}/{full_name}"
            ) or ""
        except Exception:  # noqa: BLE001
            eid = ""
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
            entity_id=eid,
        )
