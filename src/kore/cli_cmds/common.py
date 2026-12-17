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
import io
import os
import re
import secrets
import shlex
import sys
import tarfile
import tempfile
import time
import urllib.parse
from typing import Any, Sequence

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
)

_SPLIT_DIRS = ("right", "left", "above", "below")
_URL_RE = re.compile(r"^[a-zA-Z][a-zA-Z0-9+.-]*://")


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
    ap.add_argument("--provider", default="shell", help="provider (shell|claude|codex|agy|acp)")
    ap.add_argument("--runtime", default="native-pty", help="runtime (native-pty|tmux|structured)")
    ap.add_argument("--model", default="", help="optional provider model override")
    ap.add_argument("--keep-open", action="store_true", help="keep pane open after command exits")
    ap.add_argument("--shell", default="", help="run command via shell login env (`none` execs directly)")
    ap.add_argument("--interactive", action="store_true", help="load interactive shell rc files")
    ap.add_argument("--env", dest="env_vars", action="append", default=[], metavar="K=V",
                    help="set env var K=V or copy K from caller (repeatable)")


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


def _await_start_ready(
    ctx: CliContext,
    res: Any,
    *,
    node_ip: str,
    full_name: str,
    timeout_secs: float = 5.0,
) -> tuple[bool, Any, str, str]:
    """Wait briefly for an async `/api/kore/start` job to settle and fetch real minted IDs."""
    cur_res = res
    if isinstance(cur_res, dict):
        state = str(cur_res.get("state") or "").strip().lower()
        jid = str(cur_res.get("id") or "").strip()
        if state in ("queued", "running") and jid:
            deadline = time.monotonic() + max(0.2, float(timeout_secs))
            while time.monotonic() < deadline:
                j_code, j_doc = ctx.client.request("GET", f"/api/kore/job?id={urllib.parse.quote(jid, safe='')}")
                if j_code == 404:
                    j_code, j_doc = ctx.client.request("GET", f"/api/kore/jobs/{urllib.parse.quote(jid, safe='')}")
                if j_code != 200 or not isinstance(j_doc, dict):
                    break
                j_state = str(j_doc.get("state") or "").strip().lower()
                if j_state not in ("queued", "running"):
                    cur_res = {**cur_res, **j_doc}
                    break
                time.sleep(0.06)

    ok = bool(isinstance(cur_res, dict) and cur_res.get("ok") is not False and str(cur_res.get("state") or "").lower() != "failed")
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
    ap.add_argument("--window", dest="window_label", default="", help="label for initial window/workspace")
    ap.add_argument("--node", default="", help="target node IP or host alias")
    _add_terminal_creation_args(ap)

    # Separate `--` before parsing: options anywhere before `--` are parsed as flags;
    # ONLY tokens after `--` become CMD... (REX CLI rule).
    pre, post_cmd = _split_double_dash(argv)
    args, ctx = _parse_with_globals(ap, pre, ctx, skip_flags=frozenset({"--window"}))
    cmd_str = _join_cmd_parts(post_cmd)

    node_ip = ctx.effective_node_ip(args.node)
    raw_name = (args.name or "").strip() or f"s-{secrets.token_hex(4)}"
    full = full_session_name(raw_name)
    cwd = os.path.abspath(os.path.expanduser(args.cwd)) if args.cwd else os.getcwd()

    payload: dict[str, Any] = {
        "node_ip": node_ip,
        "name": full,
        "confirm": f"start:{node_ip}:{full}",
        "cwd": cwd,
        "provider": args.provider,
        "runtime": args.runtime,
        "wait_ready": True,
    }
    if args.model:
        payload["model"] = args.model
    if args.keep_open:
        payload["keep_open"] = True
    if args.shell:
        payload["shell"] = args.shell
    if args.interactive:
        payload["interactive"] = True
    if args.window_label:
        payload["window"] = args.window_label
    env_map = _collect_env_map(args.env_vars, ctx.env)
    if env_map:
        payload["env"] = env_map
    if cmd_str:
        payload["role"] = cmd_str[:200]
        payload["command"] = cmd_str

    code, res = ctx.client.request("POST", "/api/kore/start", body=payload, check=True)
    ok = bool(code in (200, 202) and isinstance(res, dict) and res.get("ok") is not False)
    skey = f"{node_ip}/{full}"
    session_id = ""
    block_id = ""
    if ok:
        ok, res, session_id, block_id = _await_start_ready(ctx, res, node_ip=node_ip, full_name=full)
        if ok:
            tab_kind = "chat" if args.runtime == "structured" else "terminal"
            ctx.client.request(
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
                        "provider": args.provider,
                        "runtime": args.runtime,
                        "cwd": cwd,
                    },
                },
            )
    out = {
        "ok": ok,
        "session_id": session_id,
        "entity_id": session_id,
        "block_id": block_id,
        "session_key": skey,
        "node_ip": node_ip,
        "name": full,
        "cwd": cwd,
        "provider": args.provider,
        "runtime": args.runtime,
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


def cmd_ls(argv: Sequence[str], ctx: CliContext) -> int:
    ap = _ArgParser(prog="kore ls", description="List Kore sessions across local or cluster nodes.")
    ap.add_argument("-A", "--all", dest="all_nodes", action="store_true", help="include all cluster nodes")
    ap.add_argument("--provider", default="", help="filter by provider")
    ap.add_argument("--state", default="", help="filter by live activity/session state")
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
        provider = str(s.get("provider") or "shell")
        state = str(activity_by_key.get(skey) or s.get("state") or ("running" if s.get("alive", True) else "exited"))
        if prov_filter and provider.lower() != prov_filter:
            continue
        if state_filter and state.lower() != state_filter:
            continue
        enriched = dict(s)
        enriched["session_key"] = skey
        enriched["state"] = state
        enriched["host_label"] = str(labels.get(nip) or s.get("node_label") or nip)
        filtered.append(enriched)

    if ctx.opts.as_json:
        emit_json({"ok": True, "count": len(filtered), "sessions": filtered})
        return EXIT_OK
    if ctx.opts.quiet:
        for s in filtered:
            ident = str(s.get("session_id") or s.get("entity_id") or s.get("session_key") or s.get("name") or "")
            sys.stdout.write(f"{ident}\n")
        return EXIT_OK

    rows = []
    for s in filtered:
        ident = str(s.get("session_id") or s.get("entity_id") or s.get("block_id") or s.get("session_key") or "")
        rows.append([
            short_id(ident, short=ctx.opts.short),
            s.get("host_label") or s.get("node_ip") or "-",
            s.get("name") or "-",
            s.get("provider") or "shell",
            s.get("runtime") or s.get("backend") or "native-pty",
            s.get("state") or "-",
            s.get("cwd") or "-",
        ])
    emit_table(["ID", "HOST", "NAME", "PROVIDER", "RUNTIME", "STATE", "CWD"], rows, empty_message="No sessions.")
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
    cwd = os.path.abspath(os.path.expanduser(args.cwd)) if args.cwd else os.getcwd()

    payload: dict[str, Any] = {
        "node_ip": node_ip,
        "name": full,
        "confirm": f"start:{node_ip}:{full}",
        "cwd": cwd,
        "provider": args.provider,
        "runtime": args.runtime,
        "wait_ready": True,
    }
    if args.model:
        payload["model"] = args.model
    if args.keep_open:
        payload["keep_open"] = True
    if args.shell:
        payload["shell"] = args.shell
    if args.interactive:
        payload["interactive"] = True
    env_map = _collect_env_map(args.env_vars, ctx.env)
    if env_map:
        payload["env"] = env_map
    if cmd_str:
        payload["role"] = cmd_str[:200]
        payload["command"] = cmd_str

    code, res = ctx.client.request("POST", "/api/kore/start", body=payload, check=True)
    ok = bool(code in (200, 202) and isinstance(res, dict) and res.get("ok") is not False)
    skey = f"{node_ip}/{full}"

    entity_id = ""
    block_id = ""
    if ok:
        ok, res, entity_id, block_id = _await_start_ready(ctx, res, node_ip=node_ip, full_name=full)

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
                "kind": "chat" if args.runtime == "structured" else "terminal",
                "session_key": skey,
                "node_ip": node_ip,
                "name": full,
                "label": args.label or full,
                "block_id": block_id,
                "session_id": entity_id,
                "entity_id": entity_id,
                "provider": args.provider,
                "runtime": args.runtime,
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
        _, layout_res = ctx.client.request("POST", "/api/kore/layout/op", body=split_body)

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
        timeout_secs=0.0,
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
    if len(args.args) == 0:
        text = sys.stdin.read()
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
    if not args.raw and ("\n" in payload_text or "\r" in payload_text or raw_len > 64):
        payload_text = "\x1b[200~" + payload_text + "\x1b[201~"
    if args.submit and (not payload_text or payload_text[-1] not in ("\r", "\n")):
        payload_text += "\r"

    hex_str = encode_text_to_hex(payload_text)
    body: dict[str, Any] = {
        "node_ip": target.node_ip,
        "name": target.name,
        "confirm": f"input:{target.node_ip}:{target.name}",
        "hex": hex_str,
        "echo": False,
        "submit": False,
    }
    if target.block_id:
        body["block_id"] = target.block_id
    code, res = ctx.client.request("POST", "/api/kore/input", body=body, check=True)
    ok = bool(code == 200 and isinstance(res, dict) and res.get("ok") is not False)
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

    body: dict[str, Any] = {
        "node_ip": target.node_ip,
        "name": target.name,
        "confirm": f"input:{target.node_ip}:{target.name}",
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
            "lines": max(1, min(100000, int(args.lines))),
            "screen": "1" if args.screen else "0",
            "trim": "1" if args.trim else "0",
            "unwrap": "1" if args.unwrap else "0",
        })
        code, res = ctx.client.request("GET", f"/api/kore/pty/format?{qs}")
        if code == 404:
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

    output = str(res.get("output") if res.get("output") is not None else res.get("content") or "")
    if args.unwrap and not res.get("unwrapped"):
        output = _unwrap_soft_lines(output)
    if args.trim:
        output = _trim_trailing_blank_lines(output)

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
    ap.add_argument("--node", default="", help="target node IP or host alias")

    # Normalize optional `--undoable [SECS]` so `--undoable target` uses 60s instead of failing int parse
    norm_argv: list[str] = []
    i = 0
    raw_list = list(argv)
    while i < len(raw_list):
        tok = raw_list[i]
        if tok == "--undoable":
            if i + 1 < len(raw_list) and raw_list[i + 1].isdigit():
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
        if args.undoable is not None and not args.force:
            secs = max(0, int(args.undoable))
            full_nm = full_session_name(tgt.name)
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
                "name": tgt.name,
                "confirm": f"stop:{tgt.node_ip}:{tgt.name}",
                "force": bool(args.force),
            },
            check=True,
        )
        ok = bool(code in (200, 202) and isinstance(res, dict) and res.get("ok") is not False)
        if not ok:
            all_ok = False
        results.append({"ok": ok, "target": tgt.to_dict(), "response": res})

    if ctx.opts.as_json:
        emit_json({"ok": all_ok, "killed": results})
    else:
        for item in results:
            t = item["target"]
            mode = "held (undoable)" if item.get("undoable") else "killed"
            sys.stdout.write(f"{mode}: {t['session_key'] or t['session_id']}\n")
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
                "path": val,
                "node_ip": node_ip,
                "session": session_name,
            }
            if ctx.opts.client:
                body_f["client_id"] = ctx.opts.client
            code, res = ctx.client.request("POST", "/api/kore/open-url", body=body_f)
            if code == 400 or (isinstance(res, dict) and res.get("ok") is False):
                # Fallback to client.file.open action
                code, res = ctx.client.request(
                    "POST",
                    "/api/kore/client/perform",
                    body={
                        "client_id": ctx.opts.client or None,
                        "action": "client.file.open",
                        "args": {"path": val, "node_ip": node_ip},
                    },
                    check=True,
                )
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


def cmd_forward(argv: Sequence[str], ctx: CliContext) -> int:
    if not argv or argv[0] in ("-h", "--help"):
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

    sub = argv[0]
    rest = list(argv[1:])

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
        for direction, specs in (("local", args.local_specs), ("remote", args.remote_specs)):
            for spec in specs:
                body = {
                    "action": "create",
                    "direction": direction,
                    "spec": spec,
                    "node_ip": node_ip,
                    "session": session_ref,
                }
                _, res = ctx.client.request("POST", "/api/kore/tunnels", body=body, check=True)
                created.append(res if isinstance(res, dict) else {"ok": True, "spec": spec, "direction": direction})
        if ctx.opts.as_json:
            emit_json({"ok": True, "tunnels": created})
        else:
            for t in created:
                tid = t.get("id") or t.get("tunnel_id") or t.get("spec")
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

        spec = f"{args.bind_addr}:{args.local_port}:{host}:{port}"
        _, tres = ctx.client.request(
            "POST",
            "/api/kore/tunnels",
            body={"action": "create", "direction": "local", "spec": spec, "node_ip": node_ip, "session": session_name},
            check=True,
        )
        local_port = int(tres.get("local_port") or args.local_port or port) if isinstance(tres, dict) else port
        fwd_url = f"{scheme}://{args.bind_addr}:{local_port}"
        if not args.url_only:
            ctx.client.request("POST", "/api/kore/open-url", body={"url": fwd_url, "node_ip": node_ip, "session": session_name})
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
        spec = f"{args.bind_addr}:{args.remote_port}:{host}:{port}"
        node_ip = ctx.effective_node_ip()
        _, tres = ctx.client.request(
            "POST",
            "/api/kore/tunnels",
            body={
                "action": "create",
                "direction": "remote",
                "spec": spec,
                "node_ip": node_ip,
                "session": ctx.opts.session or ctx.inherited_session(),
            },
            check=True,
        )
        rport = int(tres.get("remote_port") or args.remote_port or port) if isinstance(tres, dict) else port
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
        rows = [
            [
                short_id(str(t.get("id") or t.get("tunnel_id") or ""), short=ctx.opts.short),
                t.get("state") or "active",
                t.get("direction") or "-",
                t.get("listen") or t.get("bind") or "-",
                t.get("connect") or t.get("target") or "-",
            ]
            for t in tunnels
            if isinstance(t, dict)
        ]
        emit_table(["ID", "STATE", "DIRECTION", "LISTEN", "CONNECT"], rows, empty_message="No active forwards.")
        return EXIT_OK

    if sub == "close":
        ap = _ArgParser(prog="kore forward close", description="Close tunnels by ID, --orphaned, or --all.")
        ap.add_argument("ids", nargs="*", help="tunnel ID(s) to close")
        ap.add_argument("--orphaned", action="store_true", help="close orphaned tunnels")
        ap.add_argument("--all", dest="close_all", action="store_true", help="close all tunnels")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        if not args.ids and not args.orphaned and not args.close_all:
            raise UsageError("specify tunnel ID(s), --orphaned, or --all")
        body = {
            "action": "close",
            "ids": list(args.ids),
            "orphaned": bool(args.orphaned),
            "all": bool(args.close_all),
        }
        if ctx.opts.session:
            body["session"] = ctx.opts.session
        _, res = ctx.client.request("POST", "/api/kore/tunnels", body=body, check=True)
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": True})
        else:
            sys.stdout.write("forwards closed.\n")
        return EXIT_OK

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
                    if isinstance(entry, dict) and entry.get("name") == action_name:
                        sch = entry.get("args") or entry.get("schema")
                        if isinstance(sch, dict):
                            action_schema = sch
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
    # Check if remote (-S) or --json requested; otherwise delegate to legacy local tmux adopt
    new_opts, cleaned = extract_global_flags(argv, base=ctx.opts)
    if new_opts != ctx.opts:
        ctx = CliContext(new_opts, env=ctx.env)

    if not ctx.opts.host and not ctx.opts.as_json:
        from kore import cli as cli_mod  # noqa: PLC0415
        return cli_mod._adopt(cleaned)

    ap = _ArgParser(prog="kore adopt", description="Adopt unmanaged tmux sessions on local or remote node.")
    ap.add_argument("names", nargs="*", help="session name(s) to adopt")
    ap.add_argument("--all", dest="adopt_all", action="store_true", help="adopt all unmanaged sessions")
    args = ap.parse_args(cleaned)

    node_ip = ctx.effective_node_ip()
    body: dict[str, Any] = {
        "node_ip": node_ip,
        "names": list(args.names),
        "all": bool(args.adopt_all),
    }
    _, res = ctx.client.request("POST", "/api/kore/adopt", body=body, check=True)
    if ctx.opts.as_json:
        emit_json(res if isinstance(res, dict) else {"ok": True, "result": res})
    else:
        sys.stdout.write(f"adopted on {node_ip}: {res}\n")
    return EXIT_OK
