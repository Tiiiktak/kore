"""Common commands for the unified `kore` multiplexer CLI.

Commands:
- `new`, `ls`/`list`, `run`, `split`, `send`, `send-key`, `capture`,
  `kill`, `open`, `cp`, `forward`/`fwd`, `do`, `adopt`.

100% Python stdlib only. Never imports `kore.workbench.server`.
"""
from __future__ import annotations

import argparse
import base64
import gzip
import html
import inspect
import io
import os
import re
import secrets
import shlex
import sys
import tarfile
import tempfile
import time
import unicodedata
import urllib.parse
from typing import Any, Mapping, Sequence

import kore.cli_runtime as cli_runtime
from kore.cli_runtime import (
    EXIT_ERR,
    EXIT_OK,
    CliContext,
    CliError,
    NotFoundError,
    UsageError,
    emit_json,
    emit_table,
    encode_bytes_to_hex,
    encode_key_chord,
    encode_text_to_hex,
    extract_global_flags,
    full_session_name,
    load_json_arg,
    parse_kv_args,
    short_id,
    use_color,
)

_SPLIT_DIRS = ("right", "left", "above", "below")
_URL_RE = re.compile(r"^[a-zA-Z][a-zA-Z0-9+.-]*://")


class _FallbackStyle:
    """Fallback ANSI styler matching `cli_runtime.Style` while parallel runtime lands."""

    def __init__(self, enabled: bool = False) -> None:
        self.enabled = bool(enabled)

    @classmethod
    def for_ctx(cls, ctx_or_opts: Any = "auto", *, stream: Any = None) -> "_FallbackStyle":
        try:
            return cls(enabled=bool(use_color(ctx_or_opts, stream=stream)))
        except TypeError:
            mode = getattr(getattr(ctx_or_opts, "opts", ctx_or_opts), "color", ctx_or_opts)
            return cls(enabled=bool(use_color(str(mode or "auto"), stream=stream)))

    def wrap(self, code: str, text: Any) -> str:
        s = str(text)
        return f"{code}{s}\x1b[0m" if (self.enabled and s) else s

    def bold(self, text: Any) -> str: return self.wrap("\x1b[1m", text)
    def dim(self, text: Any) -> str: return self.wrap("\x1b[2m", text)
    def red(self, text: Any) -> str: return self.wrap("\x1b[31m", text)
    def green(self, text: Any) -> str: return self.wrap("\x1b[32m", text)
    def yellow(self, text: Any) -> str: return self.wrap("\x1b[33m", text)
    def cyan(self, text: Any) -> str: return self.wrap("\x1b[36m", text)

    def state(self, value: Any) -> str:
        s = str(value or "")
        low = s.strip().lower()
        if low in ("dormant", "sleeping", "sleep"):
            return self.cyan(s)
        if low in ("online", "working", "busy", "running", "current", "ok", "active", "connected", "reachable", "done", "installed", "pass", "ready"):
            return self.green(s)
        if low in ("blocked", "waiting", "outdated", "paused", "suspended", "grace", "away", "orphaned", "warn", "missing", "tmux_only"):
            return self.yellow(s)
        if low in ("offline", "error", "foreign", "failed", "dead", "down", "unreadable", "fail", "refused"):
            return self.red(s)
        if low in ("idle", "stopped", "exited", "-", ""):
            return self.dim(s)
        return s


def _style_for_ctx(ctx: CliContext, *, stream: Any = None) -> Any:
    style_cls = getattr(cli_runtime, "Style", None)
    if style_cls is not None:
        return style_cls.for_ctx(ctx, stream=stream)
    return _FallbackStyle.for_ctx(ctx, stream=stream)


def _emit_table(
    headers: Sequence[str],
    rows: Sequence[Sequence[Any]],
    *,
    empty_message: str = "",
    style: Any = None,
) -> None:
    if "style" in inspect.signature(emit_table).parameters:
        emit_table(headers, rows, empty_message=empty_message, style=style)
    else:
        emit_table(headers, rows, empty_message=empty_message)


def _display_width(text: str) -> int:
    fn = getattr(cli_runtime, "display_width", None)
    if fn is not None:
        return int(fn(text))
    w = 0
    for ch in str(text):
        if unicodedata.combining(ch) or unicodedata.category(ch) in ("Mn", "Me", "Cf"):
            continue
        w += 2 if unicodedata.east_asian_width(ch) in ("W", "F") else 1
    return w


def _truncate_display(text: str, max_width: int, *, ellipsis: str = "…") -> str:
    fn = getattr(cli_runtime, "truncate_display", None)
    if fn is not None:
        return str(fn(text, max_width, ellipsis=ellipsis))
    s = str(text)
    if _display_width(s) <= max_width:
        return s
    ell_w = _display_width(ellipsis)
    budget = max(0, max_width - ell_w)
    out: list[str] = []
    cur = 0
    for ch in s:
        cw = _display_width(ch)
        if cur + cw > budget:
            break
        out.append(ch)
        cur += cw
    return "".join(out) + ellipsis


def _compact_path(path: str, *, max_width: int = 40, full: bool = False) -> str:
    fn = getattr(cli_runtime, "compact_path", None)
    if fn is not None:
        try:
            return str(fn(path, max_width=max_width, full=full))
        except TypeError:
            return str(fn(path, max_len=max_width, long=full))
    s = str(path or "")
    if not s or s == "-":
        return s
    if s != "/":
        s = s.rstrip("/")
    if full:
        return s
    home_dir = (os.environ.get("HOME") or os.path.expanduser("~")).rstrip("/")
    if home_dir and s == home_dir:
        s = "~"
    elif home_dir and s.startswith(home_dir + "/"):
        s = "~/" + s[len(home_dir) + 1 :]
    if _display_width(s) <= max_width:
        return s
    if s.startswith("~/"):
        prefix, parts = "~", s[2:].split("/")
    elif s.startswith("/"):
        segs = s.lstrip("/").split("/")
        prefix, parts = "/" + segs[0], segs[1:]
    else:
        segs = s.split("/")
        prefix, parts = segs[0], segs[1:]
    if not parts:
        return _truncate_display(s, max_width)
    tail: list[str] = []
    for seg in reversed(parts):
        cand = f"{prefix}/…/{'/'.join([seg, *tail])}" if tail else f"{prefix}/…/{seg}"
        if _display_width(cand) <= max_width or not tail:
            tail.insert(0, seg)
        else:
            break
    compacted = f"{prefix}/…/{'/'.join(tail)}"
    if _display_width(compacted) <= max_width:
        return compacted
    return _truncate_display(f"…/{parts[-1]}", max_width)


def _resolve_node_label(
    node_ip: str,
    labels: Mapping[str, Any] | None = None,
    nodes: Sequence[Mapping[str, Any]] = (),
    *,
    fallback: str = "",
) -> str:
    fn = getattr(cli_runtime, "resolve_node_label", None)
    if fn is not None:
        return str(fn(node_ip, labels, nodes, fallback=fallback))
    if isinstance(labels, Mapping):
        nodes_bucket = labels.get("nodes")
        if isinstance(nodes_bucket, Mapping):
            rec = nodes_bucket.get(node_ip)
            if isinstance(rec, Mapping) and str(rec.get("name") or "").strip():
                return str(rec["name"]).strip()
            if isinstance(rec, str) and rec.strip():
                return rec.strip()
        flat_rec = labels.get(node_ip) if node_ip not in ("nodes", "sessions") else None
        if isinstance(flat_rec, str) and flat_rec.strip():
            return flat_rec.strip()
        if isinstance(flat_rec, Mapping) and str(flat_rec.get("name") or "").strip():
            return str(flat_rec["name"]).strip()
    if fallback and fallback != node_ip:
        return fallback
    for n in nodes:
        if isinstance(n, Mapping) and (n.get("node_ip") == node_ip or n.get("ip") == node_ip):
            cand = str(n.get("label") or n.get("hostname") or "").strip()
            if cand:
                return cand
    return fallback or node_ip or "-"


def _wait_for_job(ctx: CliContext, job_id: str, *, timeout: float | None = None) -> dict[str, Any]:
    fn = getattr(cli_runtime, "wait_for_job", None)
    if fn is not None:
        try:
            return dict(fn(ctx, job_id, timeout=timeout))
        except TypeError:
            return dict(fn(ctx.client, job_id, timeout=float(timeout if timeout is not None else ctx.opts.timeout)))
    eff_timeout = float(ctx.opts.timeout if timeout is None else timeout)
    deadline = time.monotonic() + max(0.2, eff_timeout)
    q_id = urllib.parse.quote(job_id, safe="")
    while True:
        code, doc = ctx.client.request("GET", f"/api/kore/jobs/{q_id}")
        if code == 404:
            code, doc = ctx.client.request("GET", f"/api/kore/job?id={q_id}")
        if code == 200 and isinstance(doc, dict):
            st = str(doc.get("state") or "").strip().lower()
            if st not in ("queued", "running"):
                return doc
        elif code not in (0, 200):
            return doc if isinstance(doc, dict) else {"ok": False, "id": job_id, "state": "failed", "error": f"HTTP {code}"}
        if time.monotonic() >= deadline:
            return {"ok": False, "id": job_id, "state": "timeout", "timed_out": True, "error": f"timed out waiting for job {job_id}"}
        time.sleep(0.06)


def _resolve_launch_cwd(raw_cwd: str, *, ctx: CliContext, node_ip: str, explicit_node: str = "") -> str:
    is_remote = bool(
        ctx.remote_host_explicit
        or (explicit_node and explicit_node.strip())
        or (node_ip and ctx.local_node_ip and node_ip != ctx.local_node_ip and (ctx.opts.host or explicit_node))
    )
    if is_remote:
        return raw_cwd.strip() if (raw_cwd and raw_cwd.strip()) else "~"
    return os.path.abspath(os.path.expanduser(raw_cwd)) if raw_cwd else os.getcwd()


class _ArgParser(argparse.ArgumentParser):
    """ArgumentParser that raises `UsageError` (exit 2) instead of calling sys.exit(2)."""

    def error(self, message: str) -> None:  # type: ignore[override]
        raise UsageError(f"{self.prog}: {message}")


def _parse_with_globals(
    parser: argparse.ArgumentParser,
    argv: Sequence[str],
    ctx: CliContext,
    *,
    skip_flags: frozenset[str] = frozenset(),
) -> tuple[argparse.Namespace, CliContext]:
    new_opts, cleaned = extract_global_flags(argv, base=ctx.opts, skip_flags=skip_flags)
    if new_opts != ctx.opts:
        ctx = CliContext(new_opts, env=ctx.env)
    try:
        ns = parser.parse_args(cleaned)
    except SystemExit as exc:
        code = int(exc.code) if isinstance(exc.code, int) else 0
        if code == 0:
            raise
        raise UsageError("invalid command arguments") from exc
    return ns, ctx


def _add_terminal_creation_args(ap: argparse.ArgumentParser) -> None:
    ap.add_argument("-c", "--cwd", default="", help="working directory (default: current directory)")
    ap.add_argument("--provider", default="", help="provider (shell|claude|codex|agy|acp)")
    ap.add_argument("--runtime", default="", help="runtime (native-pty|tmux|structured)")
    ap.add_argument("--binary", default="", help="override executable binary for provider/profile")
    ap.add_argument("--profile", dest="profile_id", default="", help="agent profile id from server config")
    ap.add_argument("--model", default="", help="optional provider model override")
    ap.add_argument("--keep-open", action="store_true", help="keep pane open after command exits")
    ap.add_argument("--shell", default="", help="run command via shell login env (`none` execs directly)")
    ap.add_argument("--interactive", action="store_true", help="load interactive shell rc files")
    ap.add_argument("--env", dest="env_vars", action="append", default=[], metavar="K=V",
                    help="set env var K=V or copy K from caller (repeatable)")


def _build_start_payload(
    args: argparse.Namespace,
    ctx: CliContext,
    *,
    node_ip: str,
    full_name: str,
    cwd: str,
    cmd_str: str,
    window_label: str = "",
) -> dict[str, Any]:
    """Build a unified `/api/kore/start` payload for `kore new`, `kore run`, and `kore split`."""
    profile_id = str(getattr(args, "profile_id", "") or "").strip()
    provider = str(getattr(args, "provider", "") or "").strip()
    runtime = str(getattr(args, "runtime", "") or "").strip()
    binary = str(getattr(args, "binary", "") or "").strip()

    payload: dict[str, Any] = {
        "node_ip": node_ip,
        "name": full_name,
        "confirm": f"start:{node_ip}:{full_name}",
        "cwd": cwd,
        "wait_ready": True,
    }
    if profile_id:
        payload["profile_id"] = profile_id
        if provider:
            payload["provider"] = provider
        if runtime:
            payload["runtime"] = runtime
    else:
        payload["provider"] = provider or "shell"
        payload["runtime"] = runtime or "native-pty"
    if binary:
        payload["binary"] = binary
    if getattr(args, "model", ""):
        payload["model"] = args.model
    if getattr(args, "keep_open", False):
        payload["keep_open"] = True
    if getattr(args, "shell", ""):
        payload["shell"] = args.shell
    if getattr(args, "interactive", False):
        payload["interactive"] = True
    if window_label:
        payload["window"] = window_label
    env_map = _collect_env_map(getattr(args, "env_vars", []) or [], ctx.env)
    if env_map:
        payload["env"] = env_map
    if cmd_str:
        payload["role"] = cmd_str[:200]
        payload["command"] = cmd_str
    return payload


def _collect_env_map(env_specs: Sequence[str], caller_env: Any) -> dict[str, str]:
    out: dict[str, str] = {}
    for spec in env_specs:
        if "=" in spec:
            k, v = spec.split("=", 1)
            k = k.strip()
            if not k:
                raise UsageError(f"invalid --env specification: {spec!r}")
            out[k] = v
        else:
            k = spec.strip()
            if k in caller_env:
                out[k] = str(caller_env[k])
    return out


def _join_cmd_parts(raw_parts: Sequence[str]) -> str:
    parts = list(raw_parts)
    if parts and parts[0] == "--":
        parts = parts[1:]
    if not parts:
        return ""
    if len(parts) == 1:
        return str(parts[0]).strip()
    return shlex.join(parts).strip()


def _extract_ids_from_start_response(res: Any) -> tuple[str, str]:
    if not isinstance(res, dict):
        return "", ""
    result = res.get("result") if isinstance(res.get("result"), dict) else {}
    sess = result.get("session") if isinstance(result.get("session"), dict) else {}
    session_id = str(
        res.get("session_id")
        or res.get("entity_id")
        or sess.get("entity_id")
        or sess.get("session_id")
        or result.get("session_id")
        or result.get("entity_id")
        or ""
    )
    block_id = str(
        res.get("block_id")
        or sess.get("block_id")
        or result.get("block_id")
        or ""
    )
    return session_id, block_id


def _extract_start_error(res: Any) -> str:
    if not isinstance(res, dict):
        return ""
    inner = res.get("result") if isinstance(res.get("result"), dict) else {}
    for cand in (
        res.get("error"),
        res.get("refused"),
        inner.get("error"),
        inner.get("refused"),
    ):
        s = str(cand or "").strip()
        if s:
            return s
    return ""


def _await_start_ready(
    ctx: CliContext,
    res: Any,
    *,
    node_ip: str,
    full_name: str,
    timeout_secs: float | None = None,
) -> tuple[bool, Any, str, str]:
    """Wait for an async `/api/kore/start` job to settle and fetch real minted IDs.

    Raises `CliError` (exit 1) when the job fails (`state == "failed"` or `ok is False`)
    or remains `queued`/`running` past the deadline.
    """
    if timeout_secs is None:
        raw_timeout = float(getattr(ctx.opts, "timeout", 15.0) or 15.0)
        if getattr(ctx.opts, "timeout_explicit", False):
            eff_timeout = max(0.05, min(raw_timeout, 60.0))
        else:
            eff_timeout = min(max(15.0, raw_timeout), 60.0)
    else:
        eff_timeout = max(0.05, float(timeout_secs))

    cur_res = res
    timed_out = False
    final_state = ""
    if isinstance(cur_res, dict):
        state = str(cur_res.get("state") or "").strip().lower()
        final_state = state
        jid = str(cur_res.get("id") or "").strip()
        if state in ("queued", "running") and jid:
            deadline = time.monotonic() + eff_timeout
            while time.monotonic() < deadline:
                j_code, j_doc = ctx.client.request("GET", f"/api/kore/job?id={urllib.parse.quote(jid, safe='')}")
                if j_code == 404:
                    j_code, j_doc = ctx.client.request("GET", f"/api/kore/jobs/{urllib.parse.quote(jid, safe='')}")
                if j_code != 200 or not isinstance(j_doc, dict):
                    break
                cur_res = {**cur_res, **j_doc}
                j_state = str(j_doc.get("state") or "").strip().lower()
                final_state = j_state
                if j_state not in ("queued", "running"):
                    break
                time.sleep(0.06)
            final_state = str(cur_res.get("state") or "").strip().lower()
            if final_state in ("queued", "running"):
                timed_out = True

    if timed_out:
        jid_str = str(cur_res.get("id") or "").strip() if isinstance(cur_res, dict) else ""
        detail = _extract_start_error(cur_res)
        msg = (
            f"start timed out after {eff_timeout:.1f}s while job "
            f"{jid_str or full_name!r} was still {final_state}"
        )
        if detail:
            msg = f"{msg}: {detail}"
        raise CliError(msg, code=EXIT_ERR, payload=cur_res if isinstance(cur_res, dict) else None)

    inner_res = cur_res.get("result") if isinstance(cur_res, dict) and isinstance(cur_res.get("result"), dict) else {}
    failed = (
        not isinstance(cur_res, dict)
        or cur_res.get("ok") is False
        or str(cur_res.get("state") or "").strip().lower() == "failed"
        or inner_res.get("ok") is False
    )
    if failed:
        detail = _extract_start_error(cur_res) or f"start failed for {full_name}"
        raise CliError(detail, code=EXIT_ERR, payload=cur_res if isinstance(cur_res, dict) else None)

    ok = True
    session_id, block_id = _extract_ids_from_start_response(cur_res)

    if ok and (not session_id or not block_id):
        skey = f"{node_ip}/{full_name}"
        r_code, r_doc = ctx.client.request(
            "POST",
            "/api/kore/resolve",
            body={"queries": [skey], "kinds": ["session", "block"], "context": {"node_ip": node_ip}},
        )
        if r_code == 200 and isinstance(r_doc, dict) and r_doc.get("ok"):
            items = r_doc.get("resolved") or []
            if isinstance(items, list) and items and isinstance(items[0], dict):
                hit = items[0]
                session_id = session_id or str(hit.get("session_id") or hit.get("entity_id") or "")
                block_id = block_id or str(hit.get("block_id") or "")

    return ok, cur_res, session_id, block_id


# ----------------------------------------------------------------- new


def cmd_new(argv: Sequence[str], ctx: CliContext) -> int:
    ap = _ArgParser(
        prog="kore new",
        description="Create a new session/workspace with one terminal block.",
    )
    ap.add_argument("name", nargs="?", default="", help="session/workspace name (auto-generated if omitted)")
    ap.add_argument("-w", "--window", dest="window_label", default="", help="label for initial window/workspace")
    ap.add_argument("--node", default="", help="target node IP or host alias")
    _add_terminal_creation_args(ap)

    # Separate `--` before parsing: options anywhere before `--` are parsed as flags;
    # ONLY tokens after `--` become CMD... (REX CLI rule).
    pre, post_cmd = _split_double_dash(argv)
    args, ctx = _parse_with_globals(ap, pre, ctx, skip_flags=frozenset({"-w", "--window"}))
    cmd_str = _join_cmd_parts(post_cmd)

    node_ip = ctx.effective_node_ip(args.node)
    raw_name = (args.name or "").strip() or f"s-{secrets.token_hex(4)}"
    full = full_session_name(raw_name)
    cwd = _resolve_launch_cwd(args.cwd, ctx=ctx, node_ip=node_ip, explicit_node=args.node)

    payload = _build_start_payload(
        args,
        ctx,
        node_ip=node_ip,
        full_name=full,
        cwd=cwd,
        cmd_str=cmd_str,
        window_label=args.window_label,
    )

    code, res = ctx.client.request("POST", "/api/kore/start", body=payload, check=True)
    ok = bool(code in (200, 202) and isinstance(res, dict) and res.get("ok") is not False)
    skey = f"{node_ip}/{full}"
    session_id = ""
    block_id = ""
    eff_provider = str(args.provider or "").strip() or (str(res.get("provider") or "").strip() if isinstance(res, dict) else "") or "shell"
    eff_runtime = str(args.runtime or "").strip() or (str(res.get("runtime") or "").strip() if isinstance(res, dict) else "") or "native-pty"
    if ok:
        ok, res, session_id, block_id = _await_start_ready(ctx, res, node_ip=node_ip, full_name=full)
        eff_provider = str(args.provider or "").strip() or (str(res.get("provider") or "").strip() if isinstance(res, dict) else "") or eff_provider
        eff_runtime = str(args.runtime or "").strip() or (str(res.get("runtime") or "").strip() if isinstance(res, dict) else "") or eff_runtime
        if ok:
            tab_kind = "chat" if eff_runtime == "structured" else "terminal"
            l_code, l_res = ctx.client.request(
                "POST",
                "/api/kore/layout/op",
                body={
                    "op": "window.new",
                    "label": args.window_label or full,
                    "focus": True,
                    "node_ip": node_ip,
                    "cwd": cwd,
                    "tab": {
                        "kind": tab_kind,
                        "session_key": skey,
                        "node_ip": node_ip,
                        "name": full,
                        "label": args.window_label or full,
                        "block_id": block_id,
                        "session_id": session_id,
                        "entity_id": session_id,
                        "provider": eff_provider,
                        "runtime": eff_runtime,
                        "cwd": cwd,
                    },
                },
            )
            if l_code in (0, 401, 403, 502, 503, 504):
                ctx.client._check_response(l_code, l_res, "/api/kore/layout/op")
            elif (l_code >= 400 and l_code != 404) or (isinstance(l_res, dict) and l_res.get("ok") is False):
                ok = False
                res = {"start": res, "layout": l_res}
    out = {
        "ok": ok,
        "session_id": session_id,
        "entity_id": session_id,
        "block_id": block_id,
        "session_key": skey,
        "node_ip": node_ip,
        "name": full,
        "cwd": cwd,
        "provider": eff_provider,
        "runtime": eff_runtime,
        "command": cmd_str,
        "response": res,
    }
    if ctx.opts.as_json:
        emit_json(out)
    else:
        ident = session_id or skey
        sys.stdout.write(f"{ident}\n")
    return EXIT_OK if ok else EXIT_ERR


# ----------------------------------------------------------------- ls / list


def _resolve_session_title(s: Mapping[str, Any], labels: Mapping[str, Any], skey: str) -> str:
    # 1. User custom session label
    sess_labels = labels.get("sessions") if isinstance(labels, Mapping) else None
    if isinstance(sess_labels, Mapping):
        rec = sess_labels.get(skey)
        if isinstance(rec, Mapping):
            nm = str(rec.get("name") or "").strip()
            if nm:
                return nm
        elif isinstance(rec, str) and rec.strip():
            return rec.strip()
    # 2. LLM / non-cwd generated title
    gen_title = str(s.get("generated_title") or "").strip()
    title_src = str(s.get("title_source") or "").strip().lower()
    if gen_title and title_src != "cwd":
        return gen_title
    # 3. First prompt (collapsed whitespace)
    first_prompt = re.sub(r"\s+", " ", str(s.get("first_prompt") or "")).strip()
    if first_prompt:
        return first_prompt
    # 4. cwd-derived generated title
    if gen_title:
        return gen_title
    # 5. Fallback to session name
    return str(s.get("name") or "-").strip() or "-"


def cmd_ls(argv: Sequence[str], ctx: CliContext) -> int:
    ap = _ArgParser(prog="kore ls", description="List Kore sessions across local or cluster nodes.")
    ap.add_argument("-A", "--all", dest="all_nodes", action="store_true", help="include all cluster nodes")
    ap.add_argument("--provider", default="", help="filter by provider")
    ap.add_argument("--state", default="", help="filter by live activity/session state")
    ap.add_argument("-l", "--long", dest="long_fmt", action="store_true",
                    help="show raw session name, runtime, full IP, and full CWD")
    args, ctx = _parse_with_globals(ap, argv, ctx)

    ctx.ensure_host_resolved()
    _, ros = ctx.client.request("GET", "/api/kore/roster?scan=cluster", check=True)
    _, act_res = ctx.client.request("GET", "/api/kore/activity?include_idle=1")

    activity_by_key: dict[str, str] = {}
    if isinstance(act_res, dict):
        for rec in act_res.get("records") or []:
            if isinstance(rec, dict):
                sk = str(rec.get("session_key") or "")
                st = str(rec.get("state") or "")
                if sk and st:
                    activity_by_key[sk] = st

    sessions = ros.get("sessions") if isinstance(ros, dict) else []
    nodes_raw = ros.get("nodes") if isinstance(ros, dict) and isinstance(ros.get("nodes"), list) else []
    labels = ros.get("labels") if isinstance(ros, dict) and isinstance(ros.get("labels"), dict) else {}
    if not isinstance(sessions, list):
        sessions = []

    node_filter = "" if args.all_nodes else (ctx.target_node_ip or "")
    prov_filter = args.provider.strip().lower()
    state_filter = args.state.strip().lower()

    filtered: list[dict[str, Any]] = []
    for s in sessions:
        if not isinstance(s, dict):
            continue
        nip = str(s.get("node_ip") or "").strip()
        if node_filter and nip != node_filter:
            continue
        name = str(s.get("name") or "").strip()
        skey = str(s.get("session_key") or (f"{nip}/{name}" if nip and name else name))
        raw_provider = str(s.get("provider") or "shell")
        effective_provider = str(s.get("detected_provider") or raw_provider or "shell")
        effective_cwd = str(s.get("live_cwd") or s.get("cwd") or "-")
        state = str(activity_by_key.get(skey) or s.get("state") or ("running" if s.get("alive", True) else "exited"))
        if prov_filter and prov_filter not in (effective_provider.lower(), raw_provider.lower()):
            continue
        if state_filter and state.lower() != state_filter:
            continue
        enriched = dict(s)
        enriched["session_key"] = skey
        enriched["state"] = state
        enriched["host_label"] = _resolve_node_label(nip, labels, nodes_raw, fallback=str(s.get("node_label") or ""))
        enriched["display_title"] = _resolve_session_title(s, labels, skey)
        enriched["effective_cwd"] = effective_cwd
        enriched["effective_provider"] = effective_provider
        filtered.append(enriched)

    if ctx.opts.as_json:
        emit_json({"ok": True, "count": len(filtered), "sessions": filtered})
        return EXIT_OK
    if ctx.opts.quiet:
        for s in filtered:
            ident = str(s.get("session_id") or s.get("entity_id") or s.get("session_key") or s.get("name") or "")
            sys.stdout.write(f"{ident}\n")
        return EXIT_OK

    st = _style_for_ctx(ctx)
    rows = []
    for s in filtered:
        ident = str(s.get("session_id") or s.get("entity_id") or s.get("block_id") or s.get("session_key") or "")
        title_cell = _truncate_display(str(s.get("display_title") or "-"), 60 if args.long_fmt else 36)
        if args.long_fmt:
            rows.append([
                st.dim(short_id(ident, short=ctx.opts.short)),
                s.get("host_label") or s.get("node_ip") or "-",
                s.get("node_ip") or "-",
                s.get("name") or "-",
                title_cell,
                s.get("effective_provider") or "shell",
                s.get("runtime") or s.get("backend") or "native-pty",
                st.state(s.get("state") or "-"),
                s.get("effective_cwd") or "-",
            ])
        else:
            rows.append([
                st.dim(short_id(ident, short=ctx.opts.short)),
                s.get("host_label") or s.get("node_ip") or "-",
                title_cell,
                s.get("effective_provider") or "shell",
                st.state(s.get("state") or "-"),
                _compact_path(str(s.get("effective_cwd") or "-"), max_width=40, full=not ctx.opts.short),
            ])
    headers = (
        ["ID", "HOST", "IP", "NAME", "TITLE", "PROVIDER", "RUNTIME", "STATE", "CWD"]
        if args.long_fmt
        else ["ID", "HOST", "TITLE", "PROVIDER", "STATE", "CWD"]
    )
    _emit_table(headers, rows, empty_message="No sessions.", style=st)
    return EXIT_OK


# ----------------------------------------------------------------- run & split


def _split_double_dash(argv: Sequence[str]) -> tuple[list[str], list[str]]:
    lst = list(argv)
    if "--" in lst:
        idx = lst.index("--")
        return lst[:idx], lst[idx + 1 :]
    return lst, []


def _cmd_run_or_split(argv: Sequence[str], ctx: CliContext, *, is_split: bool) -> int:
    prog = "kore split" if is_split else "kore run"
    ap = _ArgParser(
        prog=prog,
        description=(
            "Split a pane with a shell or command."
            if is_split
            else "Run a command in a new terminal block (optionally splitting beside an anchor)."
        ),
    )
    ap.add_argument("--split", dest="split_dir", default=("right" if is_split else ""),
                    choices=["", *_SPLIT_DIRS], help="split direction (right|left|above|below)")
    ap.add_argument("--ratio", type=int, default=50, help="split ratio percentage 1..99 (default: 50)")
    ap.add_argument("--node", default="", help="target node IP or host alias")
    ap.add_argument("--label", "--name", dest="label", default="", help="session/block name or label")
    ap.add_argument("--focus", dest="focus", action="store_true", default=True, help="focus new block (default)")
    ap.add_argument("--no-focus", dest="focus", action="store_false", help="do not change focus")
    ap.add_argument("--wait", action="store_true", help="emit creation JSON/info first, then wait & exit with child exit code")
    ap.add_argument("--tmux-pane", action="store_true", help="when splitting tmux session, split tmux pane")
    _add_terminal_creation_args(ap)

    pre, post_cmd = _split_double_dash(argv)
    # Allow `--focus=false` syntax
    normalized_pre: list[str] = []
    for tok in pre:
        if tok.startswith("--focus="):
            val = tok.split("=", 1)[1].strip().lower()
            normalized_pre.append("--focus" if val in ("1", "true", "yes") else "--no-focus")
        else:
            normalized_pre.append(tok)

    args, ctx = _parse_with_globals(ap, normalized_pre, ctx)
    if not (1 <= int(args.ratio) <= 99):
        raise UsageError(f"--ratio must be between 1 and 99 (got {args.ratio})")

    cmd_str = _join_cmd_parts(post_cmd)
    node_ip = ctx.effective_node_ip(args.node)
    raw_name = (args.label or "").strip() or (f"split-{secrets.token_hex(4)}" if is_split else f"run-{secrets.token_hex(4)}")
    full = full_session_name(raw_name)
    cwd = _resolve_launch_cwd(args.cwd, ctx=ctx, node_ip=node_ip, explicit_node=args.node)

    payload = _build_start_payload(
        args,
        ctx,
        node_ip=node_ip,
        full_name=full,
        cwd=cwd,
        cmd_str=cmd_str,
    )

    code, res = ctx.client.request("POST", "/api/kore/start", body=payload, check=True)
    ok = bool(code in (200, 202) and isinstance(res, dict) and res.get("ok") is not False)
    skey = f"{node_ip}/{full}"

    entity_id = ""
    block_id = ""
    eff_provider = str(args.provider or "").strip() or (str(res.get("provider") or "").strip() if isinstance(res, dict) else "") or "shell"
    eff_runtime = str(args.runtime or "").strip() or (str(res.get("runtime") or "").strip() if isinstance(res, dict) else "") or "native-pty"
    if ok:
        ok, res, entity_id, block_id = _await_start_ready(ctx, res, node_ip=node_ip, full_name=full)
        eff_provider = str(args.provider or "").strip() or (str(res.get("provider") or "").strip() if isinstance(res, dict) else "") or eff_provider
        eff_runtime = str(args.runtime or "").strip() or (str(res.get("runtime") or "").strip() if isinstance(res, dict) else "") or eff_runtime

    layout_res: Any = None
    if ok and args.split_dir:
        explicit_block = (ctx.opts.block or "").strip()
        explicit_session = (ctx.opts.session or "").strip()
        anchor_block = explicit_block or ctx.inherited_block()
        anchor_session = explicit_session or ctx.inherited_session()
        split_body: dict[str, Any] = {
            "op": "split",
            "direction": args.split_dir,
            "ratio": int(args.ratio),
            "focus": bool(args.focus),
            "tab": {
                "kind": "chat" if eff_runtime == "structured" else "terminal",
                "session_key": skey,
                "node_ip": node_ip,
                "name": full,
                "label": args.label or full,
                "block_id": block_id,
                "session_id": entity_id,
                "entity_id": entity_id,
                "provider": eff_provider,
                "runtime": eff_runtime,
                "cwd": cwd,
            },
        }
        if anchor_block:
            split_body["anchor_block_id"] = anchor_block
        if anchor_session:
            split_body["anchor_session"] = anchor_session
            split_body["anchor_session_key"] = anchor_session
        if not explicit_block and not explicit_session:
            split_body["fallback_focused"] = True
        l_code, layout_res = ctx.client.request("POST", "/api/kore/layout/op", body=split_body)
        if l_code in (0, 401, 403, 502, 503, 504):
            ctx.client._check_response(l_code, layout_res, "/api/kore/layout/op")
        elif (l_code >= 400 and l_code != 404) or (isinstance(layout_res, dict) and layout_res.get("ok") is False):
            ok = False

    out: dict[str, Any] = {
        "ok": ok,
        "session_key": skey,
        "entity_id": entity_id,
        "session_id": entity_id,
        "block_id": block_id,
        "node_ip": node_ip,
        "name": full,
        "cwd": cwd,
        "command": cmd_str,
        "response": res,
    }
    if layout_res is not None:
        out["layout"] = layout_res

    # Emit creation JSON/info BEFORE waiting on --wait!
    if ctx.opts.as_json or not args.wait:
        if ctx.opts.as_json:
            emit_json(out)
        else:
            sys.stdout.write(f"{block_id or skey}\n")
            sys.stdout.flush()
    else:
        sys.stdout.write(f"{block_id or skey}\n")
        sys.stdout.flush()

    if not ok:
        return EXIT_ERR
    if not args.wait:
        return EXIT_OK

    # Wait for child exit and return child exit_code % 256
    from kore.cli_cmds.automation import wait_for_target  # noqa: PLC0415

    wait_rc, _wait_payload = wait_for_target(
        ctx,
        node_ip=node_ip,
        name=full,
        block_id=block_id,
        timeout_secs=float(ctx.opts.timeout) if ctx.opts.timeout_explicit else 0.0,
        target_state="exited",
        emit_output=False,
    )
    return wait_rc % 256 if wait_rc >= 0 else EXIT_ERR


def cmd_run(argv: Sequence[str], ctx: CliContext) -> int:
    return _cmd_run_or_split(argv, ctx, is_split=False)


def cmd_split(argv: Sequence[str], ctx: CliContext) -> int:
    return _cmd_run_or_split(argv, ctx, is_split=True)


# ----------------------------------------------------------------- send & send-key


def cmd_send(argv: Sequence[str], ctx: CliContext) -> int:
    ap = _ArgParser(
        prog="kore send",
        description="Send exact literal bytes to a terminal (no trailing Enter unless --submit).",
    )
    ap.add_argument("args", nargs="*", help="[TARGET] [TEXT] (reads stdin if TEXT omitted)")
    ap.add_argument("--node", default="", help="target node IP or host alias")
    ap.add_argument("--submit", action="store_true", help="append Enter (CR) atomically")
    ap.add_argument("--raw", action="store_true", help="send raw bytes without bracketed paste wrapping")
    args, ctx = _parse_with_globals(ap, argv, ctx)

    explicit_ref = ""
    text: str | None = None
    has_explicit_target = bool((ctx.opts.block or "").strip() or (ctx.opts.session or "").strip())
    if len(args.args) == 0:
        text = sys.stdin.read()
    elif has_explicit_target:
        # When -b or -s is explicitly set, all positional tokens are literal text
        text = " ".join(args.args)
    elif len(args.args) == 1:
        text = args.args[0]
    elif len(args.args) == 2:
        # Legacy positional: `kore send <session> <text>`
        explicit_ref = args.args[0]
        text = args.args[1]
    else:
        raise UsageError("kore send accepts at most 2 positional arguments: [SESSION] [TEXT]")

    target = ctx.resolve_target(explicit_ref, kind="block", explicit_node=args.node)
    payload_text = str(text or "")
    raw_len = len(payload_text.encode("utf-8"))
    paste_wrapped = False
    if not args.raw and ("\n" in payload_text or "\r" in payload_text or raw_len > 64):
        # Strip embedded bracketed-paste markers to prevent paste-escape injection
        clean_text = payload_text.replace("\x1b[200~", "").replace("\x1b[201~", "")
        payload_text = "\x1b[200~" + clean_text + "\x1b[201~"
        paste_wrapped = True
    separate_cr = False
    if args.submit and (not payload_text or payload_text[-1] not in ("\r", "\n")):
        if paste_wrapped:
            separate_cr = True
        else:
            payload_text += "\r"

    full_nm = full_session_name(target.name)
    # Chunk into <= 4096 codepoints per /api/kore/input request to respect max_input_codepoints
    chunks: list[str] = [payload_text[i : i + 4096] for i in range(0, len(payload_text), 4096)] or [""]
    if separate_cr:
        chunks.append("\r")

    ok = True
    res: Any = None
    for idx, chunk in enumerate(chunks):
        if separate_cr and idx == len(chunks) - 1 and idx > 0:
            time.sleep(0.02)
        body: dict[str, Any] = {
            "node_ip": target.node_ip,
            "name": full_nm,
            "confirm": f"input:{target.node_ip}:{full_nm}",
            "hex": encode_text_to_hex(chunk),
            "echo": False,
            "submit": False,
        }
        if target.block_id:
            body["block_id"] = target.block_id
        code, res = ctx.client.request("POST", "/api/kore/input", body=body, check=True)
        if not (code == 200 and isinstance(res, dict) and res.get("ok") is not False):
            ok = False
            break
    if ctx.opts.as_json:
        emit_json(res if isinstance(res, dict) else {"ok": ok, "target": target.to_dict()})
    return EXIT_OK if ok else EXIT_ERR


def cmd_send_key(argv: Sequence[str], ctx: CliContext) -> int:
    ap = _ArgParser(
        prog="kore send-key",
        description="Send structured key chords (enter, ctrl+c, shift+tab, alt+b, [KeyQ], ...).",
    )
    ap.add_argument("--action", default="press", choices=["press", "release", "repeat"],
                    help="key event action (default: press)")
    ap.add_argument("--node", default="", help="target node IP or host alias")
    ap.add_argument("keys", nargs="+", help="one or more REX key chords")
    args, ctx = _parse_with_globals(ap, argv, ctx)

    encoded_parts = [encode_key_chord(k, action=args.action) for k in args.keys]
    raw_bytes = b"".join(encoded_parts)
    target = ctx.resolve_target("", kind="block", explicit_node=args.node)
    full_nm = full_session_name(target.name)

    body: dict[str, Any] = {
        "node_ip": target.node_ip,
        "name": full_nm,
        "confirm": f"input:{target.node_ip}:{full_nm}",
        "hex": encode_bytes_to_hex(raw_bytes),
        "echo": False,
        "submit": False,
    }
    if target.block_id:
        body["block_id"] = target.block_id
    code, res = ctx.client.request("POST", "/api/kore/input", body=body, check=True)
    ok = bool(code == 200 and isinstance(res, dict) and res.get("ok") is not False)
    if ctx.opts.as_json:
        emit_json({
            "ok": ok,
            "keys": list(args.keys),
            "action": args.action,
            "bytes_hex": raw_bytes.hex(),
            "target": target.to_dict(),
            "response": res,
        })
    return EXIT_OK if ok else EXIT_ERR


# ----------------------------------------------------------------- capture


def _trim_trailing_blank_lines(text: str) -> str:
    lines = text.splitlines()
    while lines and not lines[-1].strip():
        lines.pop()
    return "\n".join(lines)


def _unwrap_soft_lines(text: str) -> str:
    lines = text.splitlines()
    out: list[str] = []
    for ln in lines:
        if out and out[-1].endswith("\\"):
            out[-1] = out[-1][:-1] + ln
        else:
            out.append(ln)
    return "\n".join(out)


def cmd_capture(argv: Sequence[str], ctx: CliContext) -> int:
    ap = _ArgParser(prog="kore capture", description="Capture terminal viewport and scrollback.")
    ap.add_argument("target", nargs="?", default="", help="optional target block or session")
    ap.add_argument("--node", default="", help="target node IP or host alias")
    ap.add_argument("--lines", type=int, default=200, help="number of scrollback lines (default: 200)")
    ap.add_argument("--format", dest="fmt", default="text",
                    choices=["text", "ansi", "vt", "html", "json"], help="output format (default: text)")
    ap.add_argument("--ansi", action="store_true", help="preserve ANSI escape codes (alias for --format ansi)")
    ap.add_argument("--screen", action="store_true", help="visible screen only")
    ap.add_argument("--trim", action="store_true", help="strip trailing blank lines")
    ap.add_argument("--unwrap", action="store_true", help="join soft-wrapped lines")
    args, ctx = _parse_with_globals(ap, argv, ctx)

    fmt = "ansi" if args.ansi else args.fmt
    as_json = ctx.opts.as_json or fmt == "json"
    target = ctx.resolve_target(args.target, kind="block", explicit_node=args.node)

    res: Any = None
    code = 0

    # Use /api/kore/pty/format for rich formats (vt/html) with fallback to /api/kore/read
    if fmt in ("vt", "html"):
        qs = urllib.parse.urlencode({
            "node_ip": target.node_ip,
            "name": target.name,
            "format": fmt,
            "mode": "viewport" if args.screen else "scrollback",
            "ansi": "1" if fmt in ("ansi", "vt") else "0",
            "lines": max(1, min(50000, int(args.lines))),
            "screen": "1" if args.screen else "0",
            "trim": "1" if args.trim else "0",
            "unwrap": "1" if args.unwrap else "0",
        })
        code, res = ctx.client.request("GET", f"/api/kore/pty/format?{qs}")
        if code == 404 or (code >= 400 and isinstance(res, dict) and not res.get("refused")):
            code = 0

    if code == 0:
        qs = urllib.parse.urlencode({
            "node_ip": target.node_ip,
            "name": target.name,
            "lines": max(1, min(5000, int(args.lines))),
            "ansi": "1" if fmt in ("ansi", "vt") else "0",
            "screen": "1" if args.screen else "0",
        })
        code, res = ctx.client.request("GET", f"/api/kore/read?{qs}", check=True)

    if code != 200 or not isinstance(res, dict) or res.get("ok") is False:
        if as_json:
            emit_json(res if isinstance(res, dict) else {"ok": False, "output": res})
        else:
            raise CliError(f"capture failed: {res}")
        return EXIT_ERR

    output = ""
    for key in ("output", "content", "text"):
        if res.get(key) is not None:
            output = str(res.get(key))
            break

    blob_id = str(res.get("blob_id") or "").strip()
    if not output and blob_id:
        parts: list[str] = []
        offset = 0
        while True:
            b_qs = urllib.parse.urlencode({
                "node_ip": target.node_ip,
                "blob_id": blob_id,
                "offset": offset,
                "max_bytes": 262144,
            })
            b_code, b_res = ctx.client.request("GET", f"/api/kore/pty/blob?{b_qs}", check=True)
            if b_code != 200 or not isinstance(b_res, dict) or b_res.get("ok") is False:
                raise CliError(f"capture blob read failed: {b_res}")
            chunk_txt = b_res.get("text")
            if chunk_txt is None and b_res.get("data_b64"):
                chunk_txt = base64.b64decode(str(b_res["data_b64"])).decode("utf-8", errors="replace")
            if chunk_txt:
                parts.append(str(chunk_txt))
            next_off = b_res.get("next_offset")
            if b_res.get("eof") or next_off is None or int(next_off) <= offset:
                break
            offset = int(next_off)
        output = "".join(parts)

    if args.unwrap and not res.get("unwrapped"):
        output = _unwrap_soft_lines(output)
    if args.trim:
        output = _trim_trailing_blank_lines(output)
    if fmt == "html" and res.get("format") != "html" and not output.lstrip().startswith("<"):
        output = f"<pre>{html.escape(output)}</pre>\n"

    if as_json:
        out_obj = dict(res)
        out_obj["output"] = output
        emit_json(out_obj)
        return EXIT_OK

    sys.stdout.write(output + ("" if output.endswith("\n") else "\n"))
    return EXIT_OK


# ----------------------------------------------------------------- kill


def cmd_kill(argv: Sequence[str], ctx: CliContext) -> int:
    ap = _ArgParser(
        prog="kore kill",
        description="Kill one or more sessions (atomic pre-resolution; supports --undoable grace hold).",
    )
    ap.add_argument("targets", nargs="+", help="one or more session IDs, names, or suffixes")
    ap.add_argument("--undoable", default=None, type=int, metavar="SECS",
                    help="hold live PTY for SECS seconds (default: 60) so it can be restored via undo-close")
    ap.add_argument("--force", action="store_true", help="force immediate termination")
    ap.add_argument("--async", dest="async_mode", action="store_true",
                    help="return immediately without waiting for kill job completion")
    ap.add_argument("--node", default="", help="target node IP or host alias")

    # Normalize optional `--undoable [SECS]` so `--undoable target` uses 60s instead of failing int parse,
    # and `--undoable 12345` without a following target treats `12345` as the session target.
    norm_argv: list[str] = []
    i = 0
    raw_list = list(argv)
    while i < len(raw_list):
        tok = raw_list[i]
        if tok == "--undoable":
            if (
                i + 1 < len(raw_list)
                and raw_list[i + 1].isdigit()
                and any(not t.startswith("-") for t in raw_list[i + 2 :])
            ):
                norm_argv.append(f"--undoable={raw_list[i + 1]}")
                i += 2
                continue
            norm_argv.append("--undoable=60")
            i += 1
            continue
        norm_argv.append(tok)
        i += 1

    args, ctx = _parse_with_globals(ap, norm_argv, ctx)
    if args.undoable is not None and int(args.undoable) < 0:
        raise UsageError(f"--undoable must be non-negative (got {args.undoable})")

    # Atomic pre-resolution BEFORE killing any target!
    resolved = ctx.resolve_many(args.targets, kind="session", explicit_node=args.node)

    results: list[dict[str, Any]] = []
    all_ok = True
    for tgt in resolved:
        full_nm = full_session_name(tgt.name)
        if args.undoable is not None and not args.force:
            secs = max(0, int(args.undoable))
            code, res = ctx.client.request(
                "POST",
                "/api/kore/undo-close",
                body={
                    "action": "close",
                    "node_ip": tgt.node_ip,
                    "name": full_nm,
                    "session_key": tgt.session_key or f"{tgt.node_ip}/{full_nm}",
                    "undoable_for_secs": secs,
                    "confirm": f"undo-close:{tgt.node_ip}:{full_nm}",
                },
                check=True,
            )
            ok = bool(code in (200, 202) and isinstance(res, dict) and res.get("ok") is not False)
            if not ok:
                all_ok = False
            results.append({"ok": ok, "undoable": True, "target": tgt.to_dict(), "response": res})
            continue

        code, res = ctx.client.request(
            "POST",
            "/api/kore/stop",
            body={
                "node_ip": tgt.node_ip,
                "name": full_nm,
                "confirm": f"stop:{tgt.node_ip}:{full_nm}",
                "force": bool(args.force),
                "wait_ready": not args.async_mode,
                "wait_ready_timeout_s": min(30.0, float(ctx.opts.timeout)),
            },
            check=False,
        )
        if code in (0, 401, 403, 502, 503, 504):
            ctx.client._check_response(code, res, "/api/kore/stop")
        if (
            not args.async_mode
            and isinstance(res, dict)
            and str(res.get("state") or "").strip().lower() in ("queued", "running")
            and res.get("id")
        ):
            j_doc = _wait_for_job(ctx, str(res["id"]), timeout=ctx.opts.timeout)
            res = {**res, **j_doc}

        st_val = str(res.get("state") or ("" if args.async_mode else "done")).strip().lower() if isinstance(res, dict) else ""
        if args.async_mode:
            ok = bool(code in (200, 202) and isinstance(res, dict) and res.get("ok") is not False and st_val != "failed")
        else:
            ok = bool(
                code in (200, 202)
                and isinstance(res, dict)
                and res.get("ok") is not False
                and st_val not in ("failed", "queued", "running", "timeout")
            )
        err_msg = ""
        if not ok:
            all_ok = False
            if isinstance(res, dict):
                nested = res.get("result") if isinstance(res.get("result"), dict) else {}
                err_msg = str(res.get("error") or nested.get("error") or "")
        results.append({"ok": ok, "error": err_msg, "target": tgt.to_dict(), "response": res})

    if ctx.opts.as_json:
        emit_json({"ok": all_ok, "killed": results})
    else:
        st = _style_for_ctx(ctx)
        st_err = _style_for_ctx(ctx, stream=sys.stderr)
        for item in results:
            t = item["target"]
            label = t["session_key"] or t["session_id"]
            if item.get("ok"):
                mode = st.yellow("held (undoable)") if item.get("undoable") else st.green("killed")
                sys.stdout.write(f"{mode}: {label}\n")
            else:
                err_msg = item.get("error") or "kill failed"
                sys.stderr.write(f"{st_err.red('failed')}: {label}: {err_msg}\n")
    return EXIT_OK if all_ok else EXIT_ERR


# ----------------------------------------------------------------- open


def cmd_open(argv: Sequence[str], ctx: CliContext) -> int:
    ap = _ArgParser(
        prog="kore open",
        description="Open URLs or local files on the connected Kore client browser/machine.",
    )
    ap.add_argument("targets", nargs="+", help="URL(s) or local file path(s)")
    ap.add_argument("--node", default="", help="origin node IP")
    ap.add_argument("--session", dest="session_arg", default="", help="origin session name")
    args, ctx = _parse_with_globals(ap, argv, ctx)

    # Pre-validate ALL local paths before opening any!
    classified: list[tuple[str, str]] = []
    for raw in args.targets:
        if _URL_RE.match(raw):
            classified.append(("url", raw))
        else:
            expanded = os.path.abspath(os.path.expanduser(raw))
            if not os.path.exists(expanded):
                raise NotFoundError(f"local path does not exist: {raw}")
            classified.append(("file", expanded))

    node_ip = ctx.effective_node_ip(args.node)
    session_name = args.session_arg or ctx.opts.session or ctx.inherited_session()
    results: list[dict[str, Any]] = []
    all_ok = True

    for kind, val in classified:
        if kind == "url":
            body: dict[str, Any] = {
                "kind": "url",
                "url": val,
                "node_ip": node_ip,
                "session": session_name,
            }
            if ctx.opts.client:
                body["client_id"] = ctx.opts.client
            code, res = ctx.client.request("POST", "/api/kore/open-url", body=body, check=True)
            ok = bool(code == 200 and isinstance(res, dict) and res.get("ok") is not False)
            if not ok:
                all_ok = False
            results.append({"kind": "url", "target": val, "ok": ok, "response": res})
        else:
            body_f: dict[str, Any] = {
                "kind": "file",
                "path": val,
                "node_ip": node_ip,
                "session": session_name,
            }
            if ctx.opts.client:
                body_f["client_id"] = ctx.opts.client
            code, res = ctx.client.request("POST", "/api/kore/open-url", body=body_f, check=True)
            ok = bool(code == 200 and isinstance(res, dict) and res.get("ok") is not False)
            if not ok:
                all_ok = False
            results.append({"kind": "file", "target": val, "ok": ok, "response": res})

    if ctx.opts.as_json:
        if len(results) == 1 and isinstance(results[0].get("response"), dict):
            emit_json(results[0]["response"])
        else:
            emit_json({"ok": all_ok, "opened": results})
    else:
        for item in results:
            sys.stdout.write(f"opened {item['kind']}: {item['target']}\n")
    return EXIT_OK if all_ok else EXIT_ERR


# ----------------------------------------------------------------- cp (file & -r tar streaming)


def _parse_cp_spec(spec: str, ctx: CliContext) -> tuple[str | None, str]:
    """Parse `HOST:/path`, `:path` (with `-S`), `<ip>:/path`, or local path.

    Returns `(node_ip_or_None, path)`.
    """
    if spec.startswith(":"):
        remote_path = spec[1:]
        if not remote_path:
            raise UsageError(f"empty remote path in {spec!r}")
        if not ctx.opts.host:
            raise UsageError(f"shorthand {spec!r} requires -S/--host HOST")
        return ctx.effective_node_ip(), remote_path
    if ":" in spec and not os.path.exists(spec):
        host, path = spec.split(":", 1)
        # Avoid Windows drive letter or empty path
        if host and path and len(host) > 1:
            return ctx.resolve_node_alias(host), path
    return None, spec


def _safe_extract_tar(tar_bytes: bytes, dest_dir: str, *, gzipped: bool = True) -> list[str]:
    """Safely extract tar archive blocking path traversal, absolute paths, devices, and escaping links."""
    mode = "r:gz" if gzipped else "r:"
    dest_real = os.path.realpath(dest_dir)
    os.makedirs(dest_real, exist_ok=True)
    extracted: list[str] = []
    with tarfile.open(fileobj=io.BytesIO(tar_bytes), mode=mode) as tf:
        members = tf.getmembers()
        for m in members:
            norm = os.path.normpath(m.name)
            if os.path.isabs(m.name) or norm.startswith("..") or "/../" in f"/{norm}/":
                raise CliError(f"unsafe tar path rejected: {m.name!r}")
            if m.isdev() or m.ischr() or m.isblk() or m.isfifo():
                raise CliError(f"unsafe device/FIFO entry rejected: {m.name!r}")
            target_path = os.path.realpath(os.path.join(dest_real, norm))
            if target_path != dest_real and not target_path.startswith(dest_real + os.sep):
                raise CliError(f"tar entry escapes destination: {m.name!r}")
            if m.issym() or m.islnk():
                link_target = os.path.realpath(
                    os.path.join(os.path.dirname(target_path), m.linkname)
                    if m.issym()
                    else os.path.join(dest_real, m.linkname)
                )
                if link_target != dest_real and not link_target.startswith(dest_real + os.sep):
                    raise CliError(f"tar link escapes destination: {m.name!r} -> {m.linkname!r}")
        for m in members:
            tf.extract(m, path=dest_real)
            extracted.append(m.name)
    return extracted


def _pack_tar_gz(src_paths: Sequence[str]) -> bytes:
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as tf:
        for src in src_paths:
            abs_src = os.path.abspath(os.path.expanduser(src))
            arcname = os.path.basename(abs_src.rstrip(os.sep)) or "root"
            tf.add(abs_src, arcname=arcname, recursive=True)
    return buf.getvalue()


def cmd_cp(argv: Sequence[str], ctx: CliContext) -> int:
    ap = _ArgParser(
        prog="kore cp",
        description="Atomic file and recursive (-r) directory copy between local host and Kore nodes.",
    )
    ap.add_argument("-r", "--recursive", action="store_true", help="recursively copy directories via tar streaming")
    ap.add_argument("--progress", action="store_true", help="show transfer progress on stderr")
    ap.add_argument("paths", nargs="+", help="SOURCE... DEST (use HOST:/path or :path with -S)")
    args, ctx = _parse_with_globals(ap, argv, ctx)

    if len(args.paths) < 2:
        raise UsageError("kore cp requires at least SOURCE and DEST")

    srcs = args.paths[:-1]
    dst = args.paths[-1]
    dst_node, dst_path = _parse_cp_spec(dst, ctx)
    parsed_srcs = [_parse_cp_spec(s, ctx) for s in srcs]
    any_src_remote = any(n is not None for n, _ in parsed_srcs)
    all_src_local = all(n is None for n, _ in parsed_srcs)

    # Case 1: Local -> Remote
    if all_src_local and dst_node is not None:
        local_paths = [os.path.abspath(os.path.expanduser(p)) for _, p in parsed_srcs]
        for lp in local_paths:
            if not os.path.exists(lp):
                raise NotFoundError(f"local source not found: {lp}")
        needs_tar = args.recursive or len(local_paths) > 1 or any(os.path.isdir(lp) for lp in local_paths)
        if needs_tar:
            if not args.recursive and any(os.path.isdir(lp) for lp in local_paths):
                raise UsageError("copying directories requires -r/--recursive")
            tar_bytes = _pack_tar_gz(local_paths)
            if args.progress:
                sys.stderr.write(f"[kore cp] uploading tar.gz ({len(tar_bytes)} bytes) -> {dst_node}:{dst_path}\n")
            qs = urllib.parse.urlencode({"dest": dst_path, "node_ip": dst_node, "gzip": "1"})
            code, res = ctx.client.request(
                "POST",
                f"/api/kore/fs/tar?{qs}",
                raw_body=tar_bytes,
                extra_headers={"Content-Type": "application/gzip"},
                timeout=max(60.0, ctx.opts.timeout),
                check=True,
            )
            ok = bool(code == 200 and isinstance(res, dict) and res.get("ok") is not False)
            out = res if isinstance(res, dict) else {"ok": ok, "bytes": len(tar_bytes)}
            if ctx.opts.as_json:
                emit_json(out)
            else:
                sys.stdout.write(f"copied {len(local_paths)} item(s) ({len(tar_bytes)} bytes compressed) -> {dst_node}:{dst_path}\n")
            return EXIT_OK if ok else EXIT_ERR

        # Single regular file -> /api/kore/upload
        src_file = local_paths[0]
        with open(src_file, "rb") as fh:
            raw_bytes = fh.read()
        if dst_path.endswith("/"):
            cwd = dst_path.rstrip("/") or "/"
            fname = os.path.basename(src_file)
        else:
            cwd = os.path.dirname(dst_path) or "/"
            fname = os.path.basename(dst_path)
        if args.progress:
            sys.stderr.write(f"[kore cp] uploading {len(raw_bytes)} bytes -> {dst_node}:{dst_path}\n")
        code, res = ctx.client.request(
            "POST",
            "/api/kore/upload",
            raw_body=raw_bytes,
            extra_headers={
                "Content-Type": "application/octet-stream",
                "X-Kore-Node-Ip": dst_node,
                "X-Kore-Cwd": urllib.parse.quote(cwd, safe="/"),
                "X-Kore-Filename": urllib.parse.quote(fname, safe=""),
            },
            timeout=max(60.0, ctx.opts.timeout),
            check=True,
        )
        ok = bool(code == 200 and isinstance(res, dict) and res.get("ok") is not False)
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": ok, "bytes": len(raw_bytes)})
        else:
            sys.stdout.write(f"uploaded {src_file} ({len(raw_bytes)} bytes) -> {dst_node}:{dst_path}\n")
        return EXIT_OK if ok else EXIT_ERR

    # Case 2: Remote -> Local
    if any_src_remote and dst_node is None:
        if len(parsed_srcs) != 1:
            raise UsageError("remote-to-local copy supports one remote source at a time")
        src_node, remote_path = parsed_srcs[0]
        assert src_node is not None
        out_path = os.path.abspath(os.path.expanduser(dst_path))

        if args.recursive:
            qs = urllib.parse.urlencode({"path": remote_path, "node_ip": src_node, "gzip": "1"})
            code, raw_bytes, hdrs = ctx.client.request_raw("GET", f"/api/kore/fs/tar?{qs}", timeout=max(60.0, ctx.opts.timeout))
            if code != 200:
                ctx.client._check_response(code, raw_bytes.decode("utf-8", "replace"), "/api/kore/fs/tar")
            if args.progress:
                sys.stderr.write(f"[kore cp] downloaded tar.gz ({len(raw_bytes)} bytes) <- {src_node}:{remote_path}\n")
            is_gz = raw_bytes[:2] == b"\x1f\x8b" or "gzip" in hdrs.get("content-type", "")
            extracted = _safe_extract_tar(raw_bytes, out_path, gzipped=is_gz)
            out_obj = {"ok": True, "src": srcs[0], "dst": out_path, "entries": len(extracted), "bytes": len(raw_bytes)}
            if ctx.opts.as_json:
                emit_json(out_obj)
            else:
                sys.stdout.write(f"extracted {len(extracted)} entries -> {out_path}\n")
            return EXIT_OK

        # Single file pull via /api/kore/fs/readb + atomic os.replace
        if os.path.isdir(out_path):
            out_path = os.path.join(out_path, os.path.basename(remote_path))
        os.makedirs(os.path.dirname(out_path) or ".", exist_ok=True)
        tmp_path = f"{out_path}.kore-cp.{os.getpid()}.{secrets.token_hex(4)}"
        offset = 0
        total = 0
        try:
            with open(tmp_path, "wb") as out_f:
                while True:
                    qs = urllib.parse.urlencode({"node_ip": src_node, "path": remote_path, "offset": offset, "len": 524288})
                    code, res = ctx.client.request("GET", f"/api/kore/fs/readb?{qs}", timeout=max(30.0, ctx.opts.timeout), check=True)
                    if not isinstance(res, dict) or not res.get("ok"):
                        raise CliError(f"remote read failed: {res}")
                    chunk = base64.b64decode(str(res.get("data") or ""))
                    if chunk:
                        out_f.write(chunk)
                        offset += len(chunk)
                        total += len(chunk)
                        if args.progress:
                            sys.stderr.write(f"[kore cp] {total} bytes...\n")
                    if res.get("eof") or not chunk:
                        break
            os.replace(tmp_path, out_path)
        except Exception:
            try:
                if os.path.exists(tmp_path):
                    os.unlink(tmp_path)
            except OSError:
                pass
            raise
        out_obj = {"ok": True, "src": srcs[0], "dst": out_path, "bytes": total}
        if ctx.opts.as_json:
            emit_json(out_obj)
        else:
            sys.stdout.write(f"downloaded {srcs[0]} ({total} bytes) -> {out_path}\n")
        return EXIT_OK

    raise UsageError("specify either local -> HOST:/path or HOST:/path -> local")


# ----------------------------------------------------------------- forward / fwd


def _parse_port_or_url(raw: str) -> tuple[str, int, str]:
    """Return `(host, port, scheme)` from `'8080'`, `'127.0.0.1:8080'`, or `'http://localhost:3000/app'`."""
    s = raw.strip()
    if _URL_RE.match(s):
        sp = urllib.parse.urlsplit(s)
        scheme = sp.scheme or "http"
        host = sp.hostname or "127.0.0.1"
        port = sp.port or (443 if scheme == "https" else 80)
        return host, int(port), scheme
    if s.isdigit():
        return "127.0.0.1", int(s), "http"
    if ":" in s:
        h, p = s.rsplit(":", 1)
        if p.isdigit():
            return h or "127.0.0.1", int(p), "http"
    return "", 0, ""


def _parse_tunnel_spec(spec: str) -> tuple[str, int, str, int]:
    """Parse SSH-style forward spec `[bind_host:]bind_port:target_host:target_port`,
    `bind_port:target_port`, or `port` into `(bind_host, bind_port, target_host, target_port)`.
    """
    parts = [p.strip() for p in str(spec or "").split(":")]
    if len(parts) == 1 and parts[0].isdigit():
        p = int(parts[0])
        bind_host, bind_port, target_host, target_port = "127.0.0.1", p, "127.0.0.1", p
    elif len(parts) == 2 and parts[0].isdigit() and parts[1].isdigit():
        bind_host, bind_port, target_host, target_port = "127.0.0.1", int(parts[0]), "127.0.0.1", int(parts[1])
    elif len(parts) == 3 and parts[0].isdigit() and parts[2].isdigit():
        bind_host, bind_port, target_host, target_port = "127.0.0.1", int(parts[0]), parts[1] or "127.0.0.1", int(parts[2])
    elif len(parts) == 4 and parts[1].isdigit() and parts[3].isdigit():
        bind_host, bind_port, target_host, target_port = (
            parts[0] or "127.0.0.1",
            int(parts[1]),
            parts[2] or "127.0.0.1",
            int(parts[3]),
        )
    else:
        raise UsageError(f"invalid forward spec: {spec!r} (expected [bind_host:]bind_port:target_host:target_port)")
    if not (0 <= bind_port <= 65535) or not (1 <= target_port <= 65535):
        raise UsageError(f"port out of range in forward spec: {spec!r}")
    return bind_host, bind_port, target_host, target_port


def _extract_tunnel_id(res: Any, default: str = "") -> str:
    if not isinstance(res, dict):
        return default
    t_obj = res.get("tunnel") if isinstance(res.get("tunnel"), dict) else {}
    return str(t_obj.get("tunnel_id") or t_obj.get("id") or res.get("tunnel_id") or res.get("id") or default)


def cmd_forward(argv: Sequence[str], ctx: CliContext) -> int:
    pre_opts, rem = extract_global_flags(argv, base=ctx.opts, stop_at_positional=True)
    if pre_opts != ctx.opts:
        ctx = CliContext(pre_opts, env=ctx.env)

    if not rem or rem[0] in ("-h", "--help"):
        sys.stdout.write(
            "usage: kore forward <subcommand> [options]\n\n"
            "Subcommands:\n"
            "  new        Create local (-L) or remote (-R) port/socket forwards\n"
            "  open       Forward a URL, port, or auto-discovered BLOCK port and open locally\n"
            "  share      Expose a local URL/port to a remote Kore session (-R)\n"
            "  ssh-agent  Bind or clear live virtual SSH_AUTH_SOCK forwarding\n"
            "  ls, list   List active/away/orphaned tunnels\n"
            "  close      Close tunnels by ID, --orphaned, or --all\n"
        )
        return EXIT_OK

    sub = rem[0]
    rest = list(rem[1:])

    if sub == "new":
        ap = _ArgParser(prog="kore forward new", description="Create -L (local) or -R (remote) port forwards.")
        ap.add_argument("-L", "--local", dest="local_specs", action="append", default=[], metavar="SPEC",
                        help="local forward spec [bind:]port:host:hostport")
        ap.add_argument("-R", "--remote", dest="remote_specs", action="append", default=[], metavar="SPEC",
                        help="remote forward spec [bind:]port:host:hostport")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        if not args.local_specs and not args.remote_specs:
            raise UsageError("kore forward new requires at least one -L or -R spec")
        node_ip = ctx.effective_node_ip()
        session_ref = ctx.opts.session or ctx.inherited_session()
        created: list[dict[str, Any]] = []
        for direction, specs in (("L", args.local_specs), ("R", args.remote_specs)):
            for spec in specs:
                bind_host, bind_port, target_host, target_port = _parse_tunnel_spec(spec)
                body: dict[str, Any] = {
                    "action": "create",
                    "direction": direction,
                    "bind_host": bind_host,
                    "bind_port": bind_port,
                    "target_host": target_host,
                    "target_port": target_port,
                    "node_ip": node_ip,
                    "session": session_ref,
                }
                _, res = ctx.client.request("POST", "/api/kore/tunnels", body=body, check=True)
                created.append(res if isinstance(res, dict) else {"ok": True, "spec": spec, "direction": direction})
        if ctx.opts.as_json:
            emit_json({"ok": True, "tunnels": created})
        else:
            for t in created:
                tid = _extract_tunnel_id(t, str(t.get("spec") or ""))
                sys.stdout.write(f"forward created: {tid}\n")
        return EXIT_OK

    if sub == "open":
        ap = _ArgParser(prog="kore forward open", description="Forward a URL, port, or block's auto-detected port.")
        ap.add_argument("target", nargs="?", default="", help="URL, [host:]port, or BLOCK")
        ap.add_argument("-b", "--bind", dest="bind_addr", default="127.0.0.1", help="local bind address")
        ap.add_argument("-p", "--port", dest="local_port", type=int, default=0, help="local port (0 = auto)")
        ap.add_argument("--url-only", action="store_true", help="print forwarded URL without opening browser")
        # Reserve -b for --bind in `forward open`!
        args, ctx = _parse_with_globals(ap, rest, ctx, skip_flags=frozenset({"-b"}))

        host, port, scheme = _parse_port_or_url(args.target) if args.target else ("", 0, "")
        node_ip = ctx.effective_node_ip()
        session_name = ctx.opts.session or ctx.inherited_session()
        if port == 0:
            # Auto-discover listening port of target block via /api/kore/ports!
            tgt = ctx.resolve_target(args.target, kind="block")
            node_ip = tgt.node_ip
            session_name = tgt.name
            qs = urllib.parse.urlencode({"node_ip": tgt.node_ip, "name": tgt.name})
            _, pres = ctx.client.request("GET", f"/api/kore/ports?{qs}", check=True)
            ports = pres.get("ports") if isinstance(pres, dict) else []
            if not ports:
                raise NotFoundError(f"no listening ports found for {tgt.session_key or tgt.block_id}")
            if len(ports) > 1:
                port_list = ", ".join(str(p.get("port") if isinstance(p, dict) else p) for p in ports)
                raise CliError(f"multiple listening ports detected ({port_list}); specify port explicitly")
            first = ports[0]
            port = int(first.get("port") if isinstance(first, dict) else first)
            host = str(first.get("host") or "127.0.0.1") if isinstance(first, dict) else "127.0.0.1"
            scheme = "http"

        _, tres = ctx.client.request(
            "POST",
            "/api/kore/tunnels",
            body={
                "action": "create",
                "direction": "L",
                "bind_host": args.bind_addr,
                "bind_port": int(args.local_port),
                "target_host": host,
                "target_port": int(port),
                "node_ip": node_ip,
                "session": session_name,
            },
            check=True,
        )
        t_obj = tres.get("tunnel") if isinstance(tres, dict) and isinstance(tres.get("tunnel"), dict) else (tres if isinstance(tres, dict) else {})
        local_port = int(
            t_obj.get("bind_port")
            or (tres.get("local_port") if isinstance(tres, dict) else 0)
            or args.local_port
            or port
        )
        fwd_url = f"{scheme}://{args.bind_addr}:{local_port}"
        if not args.url_only:
            ctx.client.request("POST", "/api/kore/open-url", body={"kind": "url", "url": fwd_url, "node_ip": node_ip, "session": session_name})
        if ctx.opts.as_json:
            emit_json({"ok": True, "url": fwd_url, "target_port": port, "tunnel": tres})
        else:
            sys.stdout.write(f"{fwd_url}\n")
        return EXIT_OK

    if sub == "share":
        ap = _ArgParser(prog="kore forward share", description="Expose a local URL or port to a remote session (-R).")
        ap.add_argument("target", help="URL or [host:]port")
        ap.add_argument("-b", "--bind", dest="bind_addr", default="127.0.0.1", help="remote bind address")
        ap.add_argument("-p", "--port", dest="remote_port", type=int, default=0, help="remote port (0 = auto)")
        args, ctx = _parse_with_globals(ap, rest, ctx, skip_flags=frozenset({"-b"}))
        host, port, scheme = _parse_port_or_url(args.target)
        if port == 0:
            raise UsageError(f"invalid port/URL to share: {args.target!r}")
        node_ip = ctx.effective_node_ip()
        _, tres = ctx.client.request(
            "POST",
            "/api/kore/tunnels",
            body={
                "action": "create",
                "direction": "R",
                "bind_host": args.bind_addr,
                "bind_port": int(args.remote_port),
                "target_host": host,
                "target_port": int(port),
                "node_ip": node_ip,
                "session": ctx.opts.session or ctx.inherited_session(),
            },
            check=True,
        )
        t_obj = tres.get("tunnel") if isinstance(tres, dict) and isinstance(tres.get("tunnel"), dict) else (tres if isinstance(tres, dict) else {})
        rport = int(
            t_obj.get("bind_port")
            or (tres.get("remote_port") if isinstance(tres, dict) else 0)
            or args.remote_port
            or port
        )
        url = f"{scheme}://{args.bind_addr}:{rport}"
        if ctx.opts.as_json:
            emit_json({"ok": True, "url": url, "tunnel": tres})
        else:
            sys.stdout.write(f"{url}\n")
        return EXIT_OK

    if sub == "ssh-agent":
        ap = _ArgParser(prog="kore forward ssh-agent", description="Bind/clear live virtual SSH_AUTH_SOCK forwarding.")
        ap.add_argument("session", nargs="?", default="", help="session name or <node_ip>/<session>")
        ap.add_argument("--agent", "--sock", dest="agent_sock", default="", help="upstream SSH_AUTH_SOCK path")
        ap.add_argument("--clear", action="store_true", help="unbind upstream socket")
        ap.add_argument("--node", default="", help="target node IP")
        args, ctx = _parse_with_globals(ap, rest, ctx)

        tgt = ctx.resolve_target(args.session, kind="session", explicit_node=args.node)
        body: dict[str, Any] = {"node_ip": tgt.node_ip, "session": tgt.name}
        if args.clear:
            body["target_sock"] = None
        elif args.agent_sock:
            body["target_sock"] = args.agent_sock
        elif os.environ.get("SSH_AUTH_SOCK"):
            body["target_sock"] = os.environ["SSH_AUTH_SOCK"]
        code, res = ctx.client.request("POST", "/api/kore/ssh-agent", body=body, check=True)
        ok = bool(code == 200 and isinstance(res, dict) and res.get("ok") is not False)
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": ok})
        else:
            vsock = res.get("virtual_sock", "") if isinstance(res, dict) else ""
            sys.stdout.write(f"ssh-agent {'cleared' if args.clear else 'bound'} for {tgt.session_key} {vsock}\n".strip() + "\n")
        return EXIT_OK if ok else EXIT_ERR

    if sub in ("ls", "list"):
        ap = _ArgParser(prog="kore forward ls", description="List port/socket forwards.")
        ap.add_argument("-A", "--all", dest="all_tunnels", action="store_true", help="include all sessions")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        params: dict[str, str] = {}
        if args.all_tunnels:
            params["all"] = "1"
        elif ctx.opts.session:
            params["session"] = ctx.opts.session
        qs = ("?" + urllib.parse.urlencode(params)) if params else ""
        _, res = ctx.client.request("GET", f"/api/kore/tunnels{qs}", check=True)
        tunnels = res.get("tunnels") if isinstance(res, dict) else []
        if not isinstance(tunnels, list):
            tunnels = []
        if ctx.opts.as_json:
            emit_json({"ok": True, "tunnels": tunnels})
            return EXIT_OK
        if ctx.opts.quiet:
            for t in tunnels:
                if isinstance(t, dict):
                    sys.stdout.write(f"{t.get('id') or t.get('tunnel_id') or ''}\n")
            return EXIT_OK
        st = _style_for_ctx(ctx)
        rows = []
        for t in tunnels:
            if not isinstance(t, dict):
                continue
            tid = str(t.get("tunnel_id") or t.get("id") or "")
            tstate = str(t.get("state") or "active")
            listen_str = t.get("listen") or t.get("bind")
            if not listen_str and t.get("bind_port") is not None:
                listen_str = f"{t.get('bind_host') or '127.0.0.1'}:{t.get('bind_port')}"
            connect_str = t.get("connect") or t.get("target")
            if not connect_str and t.get("target_port") is not None:
                connect_str = f"{t.get('target_host') or '127.0.0.1'}:{t.get('target_port')}"
            rows.append([
                st.dim(short_id(tid, short=ctx.opts.short)),
                st.state(tstate),
                t.get("direction") or "-",
                listen_str or "-",
                connect_str or "-",
            ])
        _emit_table(["ID", "STATE", "DIRECTION", "LISTEN", "CONNECT"], rows, empty_message="No active forwards.", style=st)
        return EXIT_OK

    if sub == "close":
        ap = _ArgParser(prog="kore forward close", description="Close tunnels by ID, --orphaned, or --all.")
        ap.add_argument("ids", nargs="*", help="tunnel ID(s) to close")
        ap.add_argument("--orphaned", action="store_true", help="close orphaned tunnels")
        ap.add_argument("--all", dest="close_all", action="store_true", help="close all tunnels")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        if not args.ids and not args.orphaned and not args.close_all:
            raise UsageError("specify tunnel ID(s), --orphaned, or --all")

        target_ids: list[str] = list(args.ids)
        if args.orphaned or args.close_all:
            _, list_res = ctx.client.request("GET", "/api/kore/tunnels", check=True)
            tunnels = list_res.get("tunnels") if isinstance(list_res, dict) and isinstance(list_res.get("tunnels"), list) else []
            for t in tunnels:
                if not isinstance(t, dict):
                    continue
                tid = str(t.get("tunnel_id") or t.get("id") or "").strip()
                if not tid:
                    continue
                tstate = str(t.get("state") or "").strip().lower()
                if args.orphaned and tstate != "orphaned":
                    continue
                if args.close_all and tstate == "stopped":
                    continue
                if tid not in target_ids:
                    target_ids.append(tid)

        closed_results: list[dict[str, Any]] = []
        all_ok = True
        for tid in target_ids:
            code_c, res_c = ctx.client.request(
                "POST",
                "/api/kore/tunnels",
                body={"action": "close", "tunnel_id": tid},
                check=False,
            )
            if code_c in (0, 401, 403, 502, 503, 504):
                ctx.client._check_response(code_c, res_c, "/api/kore/tunnels")
            ok_c = bool(code_c == 200 and isinstance(res_c, dict) and res_c.get("ok") is not False)
            if not ok_c:
                all_ok = False
            closed_results.append({"tunnel_id": tid, "ok": ok_c, "response": res_c})

        if ctx.opts.as_json:
            emit_json({"ok": all_ok, "closed": closed_results})
        else:
            if not target_ids:
                sys.stdout.write("no matching forwards to close.\n")
            else:
                st = _style_for_ctx(ctx)
                st_err = _style_for_ctx(ctx, stream=sys.stderr)
                for item in closed_results:
                    if item["ok"]:
                        sys.stdout.write(f"{st.green('closed')}: {item['tunnel_id']}\n")
                    else:
                        sys.stderr.write(f"{st_err.red('failed')}: {item['tunnel_id']}\n")
        return EXIT_OK if all_ok else EXIT_ERR

    raise UsageError(f"unknown forward subcommand: {sub!r}")


# ----------------------------------------------------------------- do


def cmd_do(argv: Sequence[str], ctx: CliContext) -> int:
    ap = _ArgParser(
        prog="kore do",
        description="Execute a server action, connected browser client action, or block method.",
    )
    ap.add_argument("action", help="action name (e.g. pane.split, session.select, terminal.clear) or @file.json")
    ap.add_argument("kv", nargs="*", help="typed KEY=VALUE arguments")
    ap.add_argument("--args", dest="raw_args", default="", help="JSON object args, @FILE, or '-' (stdin)")
    args, ctx = _parse_with_globals(ap, argv, ctx)

    action_name = args.action
    merged_args: dict[str, Any] = {}

    if action_name.startswith("@"):
        script_obj = load_json_arg(action_name)
        if not isinstance(script_obj, dict) or not script_obj.get("action"):
            raise UsageError("action JSON file must be an object with an 'action' field")
        action_name = str(script_obj["action"])
        if isinstance(script_obj.get("args"), dict):
            merged_args.update(script_obj["args"])

    if args.raw_args:
        loaded = load_json_arg(args.raw_args)
        if not isinstance(loaded, dict):
            raise UsageError("--args must decode to a JSON object")
        merged_args.update(loaded)

    # Try fetching schema for typed KV coercion (best-effort)
    action_schema: dict[str, Any] | None = None
    if args.kv:
        qs = f"?client_id={urllib.parse.quote(ctx.opts.client)}" if ctx.opts.client else ""
        code_a, act_doc = ctx.client.request("GET", f"/api/kore/actions{qs}")
        if code_a == 200 and isinstance(act_doc, dict):
            for bucket in ("server_actions", "client_actions", "block_methods"):
                for entry in act_doc.get(bucket) or []:
                    if isinstance(entry, dict) and (entry.get("id") == action_name or entry.get("name") == action_name):
                        sch = entry.get("schema") or entry.get("args")
                        if isinstance(sch, dict):
                            action_schema = sch
                        break
                if action_schema is not None:
                    break
        merged_args.update(parse_kv_args(args.kv, schema=action_schema))

    body: dict[str, Any] = {
        "action": action_name,
        "args": merged_args,
        "timeout_ms": int(ctx.opts.timeout * 1000),
    }
    if ctx.opts.client:
        body["client_id"] = ctx.opts.client
    if ctx.opts.session or ctx.inherited_session():
        body["session_key"] = ctx.opts.session or ctx.inherited_session()
    if ctx.opts.block or ctx.inherited_block():
        body["block_id"] = ctx.opts.block or ctx.inherited_block()

    _, res = ctx.client.request("POST", "/api/kore/client/perform", body=body, check=True)
    if ctx.opts.as_json:
        emit_json(res if isinstance(res, dict) else {"ok": True, "result": res})
    else:
        if isinstance(res, dict) and res.get("result") is not None:
            emit_json(res["result"])
        else:
            sys.stdout.write(f"ok: {action_name}\n")
    return EXIT_OK


# ----------------------------------------------------------------- adopt


def cmd_adopt(argv: Sequence[str], ctx: CliContext) -> int:
    # Check if remote (-S/--node), --json, or --async requested; otherwise delegate to legacy local tmux adopt
    new_opts, cleaned = extract_global_flags(argv, base=ctx.opts)
    if new_opts != ctx.opts:
        ctx = CliContext(new_opts, env=ctx.env)

    has_node_flag = any(t == "--node" or t.startswith("--node=") for t in cleaned)
    if not ctx.opts.host and not ctx.opts.as_json and "--async" not in cleaned and not has_node_flag:
        from kore import cli as cli_mod  # noqa: PLC0415
        return cli_mod._adopt(cleaned)

    ap = _ArgParser(prog="kore adopt", description="Adopt unmanaged tmux sessions on local or remote node.")
    ap.add_argument("names", nargs="*", help="session name(s) to adopt")
    ap.add_argument("--all", dest="adopt_all", action="store_true", help="adopt all unmanaged sessions")
    ap.add_argument("--async", dest="async_mode", action="store_true",
                    help="return immediately without waiting for adopt job")
    ap.add_argument("--node", default="", help="target node IP or host alias")
    try:
        args = ap.parse_args(cleaned)
    except SystemExit as exc:
        code = int(exc.code) if isinstance(exc.code, int) else 0
        if code == 0:
            raise
        raise UsageError("invalid command arguments") from exc

    node_ip = ctx.effective_node_ip(args.node)

    if not args.names and not args.adopt_all:
        qs = urllib.parse.urlencode({"node_ip": node_ip})
        _, u_res = ctx.client.request("GET", f"/api/kore/unmanaged?{qs}", check=True)
        raw_list = (
            u_res.get("sessions") or u_res.get("unmanaged") or []
            if isinstance(u_res, dict)
            else []
        )
        if ctx.opts.as_json:
            emit_json({"ok": True, "node_ip": node_ip, "unmanaged": raw_list})
            return EXIT_OK
        st = _style_for_ctx(ctx)
        rows = []
        for s in raw_list:
            if isinstance(s, dict):
                rows.append([
                    str(s.get("name") or "-"),
                    str(s.get("windows") if s.get("windows") is not None else "-"),
                    "yes" if s.get("attached") else "no",
                ])
            else:
                rows.append([str(s), "-", "-"])
        _emit_table(["SESSION", "WINDOWS", "ATTACHED"], rows, empty_message="No unmanaged tmux sessions.", style=st)
        return EXIT_OK

    if args.adopt_all:
        qs = urllib.parse.urlencode({"node_ip": node_ip})
        _, u_res = ctx.client.request("GET", f"/api/kore/unmanaged?{qs}", check=True)
        raw_list = (
            u_res.get("sessions") or u_res.get("unmanaged") or []
            if isinstance(u_res, dict)
            else []
        )
        targets = [
            str(s.get("name") if isinstance(s, dict) else s).strip()
            for s in raw_list
            if (s.get("name") if isinstance(s, dict) else s)
        ]
    else:
        targets = [str(n).strip() for n in args.names if str(n).strip()]

    results: list[dict[str, Any]] = []
    all_ok = True
    for name in targets:
        full_nm = full_session_name(name)
        body: dict[str, Any] = {
            "node_ip": node_ip,
            "name": name,
            "confirm": f"adopt:{node_ip}:{full_nm}",
            "wait_ready": not args.async_mode,
            "wait_ready_timeout_s": min(30.0, float(ctx.opts.timeout)),
        }
        code, res = ctx.client.request("POST", "/api/kore/adopt", body=body, check=False)
        if code in (0, 401, 403, 502, 503, 504):
            ctx.client._check_response(code, res, "/api/kore/adopt")
        if (
            not args.async_mode
            and isinstance(res, dict)
            and str(res.get("state") or "").strip().lower() in ("queued", "running")
            and res.get("id")
        ):
            j_doc = _wait_for_job(ctx, str(res["id"]), timeout=ctx.opts.timeout)
            res = {**res, **j_doc}

        st_val = str(res.get("state") or ("" if args.async_mode else "done")).strip().lower() if isinstance(res, dict) else ""
        if args.async_mode:
            ok = bool(code in (200, 202) and isinstance(res, dict) and res.get("ok") is not False and st_val != "failed")
        else:
            ok = bool(
                code in (200, 202)
                and isinstance(res, dict)
                and res.get("ok") is not False
                and st_val not in ("failed", "queued", "running", "timeout")
            )
        err_msg = ""
        if not ok:
            all_ok = False
            if isinstance(res, dict):
                nested = res.get("result") if isinstance(res.get("result"), dict) else {}
                err_msg = str(res.get("error") or nested.get("error") or "")
        results.append({"name": name, "full_name": full_nm, "ok": ok, "error": err_msg, "response": res})

    if ctx.opts.as_json:
        emit_json({"ok": all_ok, "node_ip": node_ip, "adopted": results})
    else:
        st = _style_for_ctx(ctx)
        st_err = _style_for_ctx(ctx, stream=sys.stderr)
        for item in results:
            if item["ok"]:
                sys.stdout.write(f"{st.green('adopted')}: {node_ip}/{item['name']}\n")
            else:
                sys.stderr.write(f"{st_err.red('failed')}: {node_ip}/{item['name']}: {item['error'] or 'adopt failed'}\n")
    return EXIT_OK if all_ok else EXIT_ERR
