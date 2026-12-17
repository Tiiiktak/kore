"""Automation & introspection commands for the unified `kore` multiplexer CLI.

Commands:
- `events`  (live WS `/ws/control` streaming + HTTP fallback, unbuffered NDJSON)
- `wait`    (event-driven WS + HTTP polling, child exit code pass-through + `--state idle|done|blocked|exited`)
- `api`     (`list|ls`, `describe`, `call` with inline/@file/`-` JSON args)
- `actions` (server, block, and client action catalog)
- `prompt`  (cross-client Human-in-the-Loop modals: `input|pick|confirm`)

100% Python stdlib only. Never imports `kore.workbench.server`.
"""
from __future__ import annotations

import argparse
import inspect
import sys
import time
import urllib.parse
from typing import Any, Sequence

import kore.cli_runtime as cli_runtime
from kore.cli_runtime import (
    EXIT_ERR,
    EXIT_OK,
    CliContext,
    CliError,
    NotFoundError,
    UsageError,
    emit_json,
    emit_ndjson,
    emit_table,
    extract_global_flags,
    load_json_arg,
    parse_duration,
    use_color,
)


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


class _ArgParser(argparse.ArgumentParser):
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


# ----------------------------------------------------------------- events


def cmd_events(argv: Sequence[str], ctx: CliContext) -> int:
    ap = _ArgParser(
        prog="kore events",
        description="Stream unbuffered NDJSON control, chat, layout, and activity events (WS with HTTP fallback).",
    )
    ap.add_argument("-f", "--follow", action="store_true", help="follow live events until interrupted")
    ap.add_argument("--after-seq", type=int, default=0, help="start strictly after sequence number")
    ap.add_argument("--types", default="", help="comma-separated event type filter (e.g. activity_update,layout_sync)")
    ap.add_argument("--all", dest="include_all", action="store_true", help="include client join/leave/change events")
    ap.add_argument("--node", default="", help="filter by node IP")
    ap.add_argument("--name", default="", help="filter by session name")
    ap.add_argument("--limit", type=int, default=100, help="max events per HTTP fetch")
    ap.add_argument("--max-events", type=int, default=0, help="stop after emitting N events (0 = unlimited)")
    args, ctx = _parse_with_globals(ap, argv, ctx)

    ctx.ensure_host_resolved()

    # Server-wide opt-in: intentionally does NOT default to KORE_BLOCK unless -s or --name explicitly passed!
    session_filter = ""
    block_filter = ""
    node_filter = args.node.strip() or ctx.target_node_ip
    if ctx.opts.session or args.name:
        tgt = ctx.resolve_target(args.name or ctx.opts.session, kind="session", allow_env=False, allow_sole=False, explicit_node=node_filter)
        session_filter = tgt.session_key
        block_filter = tgt.block_id
        node_filter = tgt.node_ip
        sess_name = tgt.name
    else:
        sess_name = ""

    type_filter = {t.strip().lower() for t in args.types.split(",") if t.strip()}
    cursor = max(0, int(args.after_seq or 0))
    max_events = max(0, int(args.max_events or 0))
    emitted = 0

    def _matches(ev: dict[str, Any]) -> bool:
        ev_type = str(ev.get("t") or ev.get("kind") or ev.get("type") or "").lower()
        if type_filter and ev_type not in type_filter:
            return False
        if not args.include_all and ev_type in ("client_join", "client_leave", "client_change"):
            return False
        if session_filter:
            sk = str(ev.get("session_key") or "")
            bid = str(ev.get("block_id") or "")
            if sk == session_filter or (block_filter and bid == block_filter):
                return True
            if ev_type == "activity_update" and isinstance(ev.get("records"), list):
                for rec in ev["records"]:
                    if isinstance(rec, dict):
                        rsk = str(rec.get("session_key") or "")
                        rbid = str(rec.get("block_id") or "")
                        if rsk == session_filter or (block_filter and rbid == block_filter):
                            return True
            return False
        if node_filter:
            sk = str(ev.get("session_key") or "")
            nip = str(ev.get("node_ip") or (sk.split("/", 1)[0] if "/" in sk else ""))
            if nip and nip != node_filter:
                return False
        return True

    # Live WebSocket streaming path when --follow is set!
    if args.follow:
        ws = None
        try:
            ws = ctx.client.open_ws("/ws/control", timeout=min(5.0, ctx.opts.timeout))
            try:
                ws.send_json({
                    "t": "roster_sub",
                    "after_seq": cursor,
                    "session_key": session_filter,
                    "all": bool(args.include_all),
                })
            except OSError:
                pass
            while True:
                msg = ws.recv_json(timeout=1.0)
                if msg is None:
                    continue
                seq = int(msg.get("seq") or 0) if isinstance(msg.get("seq"), (int, float)) else 0
                if seq and seq <= cursor:
                    continue
                if seq > cursor:
                    cursor = seq
                if _matches(msg):
                    emit_ndjson(msg)
                    emitted += 1
                    if max_events and emitted >= max_events:
                        return EXIT_OK
        except KeyboardInterrupt:
            return EXIT_OK
        except EOFError:
            return EXIT_OK
        except Exception:
            # Automatic transparent fallback to HTTP polling below
            pass
        finally:
            if ws is not None:
                ws.close()

    # HTTP snapshot or HTTP polling fallback
    seen_acts: set[tuple[str, str, float]] = set()
    try:
        while True:
            if sess_name:
                qs = urllib.parse.urlencode({
                    "node_ip": node_filter,
                    "name": sess_name,
                    "after_seq": cursor,
                    "limit": args.limit,
                })
                code, res = ctx.client.request("GET", f"/api/kore/events?{qs}", check=False)
                if code in (0, 401, 403):
                    ctx.client._check_response(code, res, "/api/kore/events")
                if not args.follow and code >= 400:
                    ctx.client._check_response(code, res, "/api/kore/events")
                if code == 200 and isinstance(res, dict):
                    for ev in res.get("events") or []:
                        if not isinstance(ev, dict):
                            continue
                        seq = int(ev.get("seq") or 0)
                        if seq > cursor:
                            cursor = seq
                        rec = {"kind": "chat_event", "session_key": session_filter, **ev}
                        if _matches(rec):
                            emit_ndjson(rec)
                            emitted += 1
                            if max_events and emitted >= max_events:
                                return EXIT_OK
            else:
                code, res = ctx.client.request("GET", "/api/kore/activity?include_idle=1", check=False)
                if code in (0, 401, 403):
                    ctx.client._check_response(code, res, "/api/kore/activity")
                if not args.follow and code >= 400:
                    ctx.client._check_response(code, res, "/api/kore/activity")
                if code == 200 and isinstance(res, dict):
                    for rec in res.get("records") or []:
                        if not isinstance(rec, dict):
                            continue
                        sig = (str(rec.get("session_key") or ""), str(rec.get("id") or ""), float(rec.get("updated_at") or 0))
                        if sig not in seen_acts:
                            seen_acts.add(sig)
                            ev = {"kind": "activity", **rec}
                            if _matches(ev):
                                emit_ndjson(ev)
                                emitted += 1
                                if max_events and emitted >= max_events:
                                    return EXIT_OK
            if not args.follow:
                return EXIT_OK
            time.sleep(0.5)
    except KeyboardInterrupt:
        return EXIT_OK


# ----------------------------------------------------------------- wait


def _check_exit_status(res: Any) -> tuple[bool, int]:
    if not isinstance(res, dict):
        return False, 0
    state_str = str(res.get("state") or "").strip().lower()
    is_live_state = state_str in ("running", "idle", "working", "busy")
    exited = (
        state_str in ("exited", "dead", "stopped")
        or (res.get("alive") is False)
        or (res.get("exit_code") is not None)
        or (res.get("ok") is True and res.get("tmux") is False and res.get("alive") is not True and not is_live_state)
    )
    if not exited:
        return False, 0
    try:
        rc = int(res["exit_code"]) if res.get("exit_code") is not None else 0
    except (TypeError, ValueError):
        rc = 0
    return True, rc


def wait_for_target(
    ctx: CliContext,
    *,
    node_ip: str,
    name: str,
    block_id: str = "",
    timeout_secs: float = 0.0,
    interval: float = 0.2,
    target_state: str = "exited",
    emit_output: bool = True,
) -> tuple[int, dict[str, Any]]:
    """Wait for a session/block to reach `target_state` (`exited|idle|done|blocked`).

    Uses immediate HTTP check + optional live WS event wakeups with HTTP polling fallback.
    Returns `(exit_code, payload)`.
    """
    skey = f"{node_ip}/{name}" if node_ip and name else (block_id or name)
    deadline = (time.monotonic() + timeout_secs) if timeout_secs > 0 else None
    step = max(0.05, min(2.0, float(interval)))
    want_state = target_state.strip().lower()

    def _poll_once() -> tuple[bool, int, dict[str, Any]]:
        if want_state == "exited":
            qs = urllib.parse.urlencode({"node_ip": node_ip, "name": name, "fresh": "1"})
            code, res = ctx.client.request("GET", f"/api/kore/status?{qs}")
            if code == 404 or (isinstance(res, dict) and res.get("code") == "not_found"):
                raise NotFoundError(f"target not found: {skey}")
            if code == 200 and isinstance(res, dict):
                exited, rc = _check_exit_status(res)
                if exited:
                    out = {"ok": True, "exited": True, "state": "exited", "exit_code": rc, "session_key": skey, "status": res}
                    return True, rc % 256, out
            return False, 0, {}

        # Waiting for activity state (idle | done | blocked)
        code_a, act = ctx.client.request("GET", "/api/kore/activity?include_idle=1")
        if code_a == 200 and isinstance(act, dict):
            for rec in act.get("records") or []:
                if not isinstance(rec, dict):
                    continue
                rsk = str(rec.get("session_key") or "")
                rbid = str(rec.get("block_id") or "")
                if (skey and rsk == skey) or (block_id and rbid == block_id):
                    st = str(rec.get("state") or "").strip().lower()
                    if st == want_state:
                        return True, EXIT_OK, {"ok": True, "state": st, "session_key": skey, "record": rec}
        # Also check if process exited while waiting for idle/done/blocked
        qs = urllib.parse.urlencode({"node_ip": node_ip, "name": name, "fresh": "1"})
        code_s, res_s = ctx.client.request("GET", f"/api/kore/status?{qs}")
        if code_s == 404 or (isinstance(res_s, dict) and res_s.get("code") == "not_found"):
            raise NotFoundError(f"target not found: {skey}")
        if code_s == 200 and isinstance(res_s, dict):
            exited, rc = _check_exit_status(res_s)
            if exited:
                return True, rc % 256, {"ok": True, "exited": True, "state": "exited", "exit_code": rc, "session_key": skey, "status": res_s}
        return False, 0, {}

    # 1) Immediate poll before opening WS (handles already-exited targets with zero extra latency)
    done, rc, payload = _poll_once()
    if done:
        if emit_output and ctx.opts.as_json:
            emit_json(payload, compact=True)
        return rc, payload

    # 2) Try event-driven WS wakeup (silently falls back to polling if WS unavailable)
    ws = None
    try:
        ws = ctx.client.open_ws("/ws/control", timeout=min(2.0, ctx.opts.timeout))
        try:
            ws.send_json({"t": "roster_sub", "after_seq": 0})
        except OSError:
            pass
    except Exception:
        ws = None

    try:
        while True:
            if deadline is not None and time.monotonic() >= deadline:
                out = {"ok": False, "exited": False, "timed_out": True, "exit_code": 124, "session_key": skey}
                if emit_output:
                    if ctx.opts.as_json:
                        emit_json(out, compact=True)
                    else:
                        sys.stderr.write(f"kore wait: timed out waiting for {skey}\n")
                return 124, out

            wait_slice = step
            if deadline is not None:
                wait_slice = min(wait_slice, max(0.01, deadline - time.monotonic()))

            if ws is not None:
                try:
                    frame = ws.recv_json(timeout=wait_slice)
                    if isinstance(frame, dict):
                        ft = str(frame.get("t") or "")
                        fsk = str(frame.get("session_key") or "")
                        fbid = str(frame.get("block_id") or "")
                        if want_state == "exited" and ft in ("child_exited", "session_exited") and (
                            (skey and fsk == skey) or (block_id and fbid == block_id)
                        ):
                            exit_c = int(frame.get("exit_code") or 0) % 256
                            out = {"ok": True, "exited": True, "state": "exited", "exit_code": exit_c, "session_key": skey, "event": frame}
                            if emit_output and ctx.opts.as_json:
                                emit_json(out, compact=True)
                            return exit_c, out
                        if want_state != "exited" and ft == "activity_update" and (not fsk or fsk == skey):
                            for rec in frame.get("records") or []:
                                if not isinstance(rec, dict):
                                    continue
                                rsk = str(rec.get("session_key") or "")
                                rbid = str(rec.get("block_id") or "")
                                target_matches = (
                                    (skey and rsk == skey)
                                    or (block_id and rbid == block_id)
                                    or (not rsk and not rbid and bool(skey) and fsk == skey)
                                )
                                if target_matches and str(rec.get("state") or "").lower() == want_state:
                                    out = {"ok": True, "state": want_state, "session_key": skey, "record": rec}
                                    if emit_output and ctx.opts.as_json:
                                        emit_json(out, compact=True)
                                    return EXIT_OK, out
                except Exception:
                    ws.close()
                    ws = None
            else:
                time.sleep(wait_slice)

            done, rc, payload = _poll_once()
            if done:
                if emit_output and ctx.opts.as_json:
                    emit_json(payload, compact=True)
                return rc, payload
    except KeyboardInterrupt:
        return 130, {"ok": False, "interrupted": True}
    finally:
        if ws is not None:
            ws.close()


def cmd_wait(argv: Sequence[str], ctx: CliContext) -> int:
    ap = _ArgParser(
        prog="kore wait",
        description="Wait for a session/block to exit (returning child exit code) or reach an agent state.",
    )
    ap.add_argument("target", nargs="?", default="", help="session/block target")
    ap.add_argument("--for", dest="for_dur", default="", help="maximum wait duration (e.g. 30s, 5m)")
    ap.add_argument("--timeout", dest="wait_timeout", default="", help="alias for --for (seconds or duration)")
    ap.add_argument("--state", default="exited", choices=["exited", "idle", "done", "blocked"],
                    help="state to wait for (default: exited)")
    ap.add_argument("--interval", type=float, default=0.25, help="fallback poll interval seconds")
    ap.add_argument("--node", default="", help="target node IP")
    # Reserve --timeout for wait duration so it does not conflict with RPC timeout
    args, ctx = _parse_with_globals(ap, argv, ctx, skip_flags=frozenset({"--timeout"}))

    dur_raw = args.for_dur or args.wait_timeout
    wait_secs = parse_duration(dur_raw, default=0.0) if dur_raw else 0.0
    tgt = ctx.resolve_target(args.target, kind="block", explicit_node=args.node)

    rc, _ = wait_for_target(
        ctx,
        node_ip=tgt.node_ip,
        name=tgt.name,
        block_id=tgt.block_id,
        timeout_secs=wait_secs,
        interval=args.interval,
        target_state=args.state,
        emit_output=True,
    )
    return rc


# ----------------------------------------------------------------- api


def cmd_api(argv: Sequence[str], ctx: CliContext) -> int:
    ap = _ArgParser(
        prog="kore api",
        description="Self-describing API client backed by /api/help (with offline fallback).",
    )
    ap.add_argument("action", nargs="?", default="list", choices=["list", "ls", "describe", "call"])
    ap.add_argument("target", nargs="*", help="endpoint filter or METHOD PATH [JSON|@file|-]")
    args, ctx = _parse_with_globals(ap, argv, ctx)

    try:
        from kore import __version__ as version_str  # noqa: PLC0415
    except Exception:
        version_str = "?"

    if args.action in ("list", "ls"):
        code, res = ctx.client.request("GET", "/api/help")
        if code != 200 or not isinstance(res, dict):
            from kore.workbench.help_schema import build_api_help_schema  # noqa: PLC0415
            res = build_api_help_schema(version=version_str)
        if ctx.opts.as_json:
            emit_json(res)
            return EXIT_OK
        if ctx.opts.quiet:
            for ep in res.get("endpoints") or []:
                sys.stdout.write(f"{ep['method']} {ep['path']}\n")
            return EXIT_OK
        rows = [
            [ep.get("method", ""), ep.get("path", ""), ep.get("auth", ""), ep.get("summary", "")]
            for ep in (res.get("endpoints") or [])
            if isinstance(ep, dict)
        ]
        emit_table(["METHOD", "PATH", "AUTH", "SUMMARY"], rows)
        return EXIT_OK

    if args.action == "describe":
        q = args.target[0] if args.target else ""
        qs = urllib.parse.urlencode({"endpoint": q})
        code, res = ctx.client.request("GET", f"/api/help?{qs}")
        if code != 200 or not isinstance(res, dict):
            from kore.workbench.help_schema import build_api_help_schema  # noqa: PLC0415
            res = build_api_help_schema(version=version_str, endpoint_filter=q)
        emit_json(res)
        return EXIT_OK

    # call
    if len(args.target) < 2:
        raise UsageError("usage: kore api call <METHOD> <PATH> [JSON|@file|-]")
    method, path = args.target[0].upper(), args.target[1]
    body = None
    if len(args.target) >= 3:
        body = load_json_arg(args.target[2])
    # If -s explicitly passed and body is a dict without session_id, inject it (REX parity)
    if ctx.opts.session and isinstance(body, dict) and "session_id" not in body:
        body["session_id"] = ctx.opts.session
    code, res = ctx.client.request(method, path, body=body)
    if isinstance(res, (dict, list)) or ctx.opts.as_json:
        emit_json(res)
    else:
        sys.stdout.write(str(res) + ("" if str(res).endswith("\n") else "\n"))
    if code == 0:
        raise CliError(f"api call failed: {res}", code=4)
    return EXIT_OK if (200 <= code < 300) else EXIT_ERR


# ----------------------------------------------------------------- actions


def cmd_actions(argv: Sequence[str], ctx: CliContext) -> int:
    ap = _ArgParser(
        prog="kore actions",
        description="List available server actions, block methods, and connected client actions.",
    )
    _, ctx = _parse_with_globals(ap, argv, ctx)

    qs = f"?client_id={urllib.parse.quote(ctx.opts.client)}" if ctx.opts.client else ""
    _, res = ctx.client.request("GET", f"/api/kore/actions{qs}", check=True)
    if ctx.opts.as_json:
        emit_json(res if isinstance(res, dict) else {"ok": True, "actions": res})
        return EXIT_OK

    st = _style_for_ctx(ctx)
    rows: list[list[str]] = []
    if isinstance(res, dict):
        buckets = (
            [("client", res.get("client_actions") or [])]
            if ctx.opts.client
            else [
                ("server", res.get("server_actions") or []),
                ("client", res.get("client_actions") or []),
                ("block", res.get("block_methods") or []),
            ]
        )
        for scope, items in buckets:
            if scope == "server":
                scope_cell = st.cyan(scope)
            elif scope == "client":
                scope_cell = st.green(scope)
            else:
                scope_cell = st.yellow(scope)
            for item in items:
                if isinstance(item, str):
                    rows.append([scope_cell, item, st.dim("-"), ""])
                elif isinstance(item, dict):
                    name = str(item.get("id") or item.get("name") or "")
                    desc = str(item.get("summary") or item.get("description") or "")
                    args_spec = item.get("schema") or item.get("args") or item.get("params") or {}
                    arg_names = _format_arg_summary(args_spec)
                    arg_cell = st.dim("-") if arg_names == "-" else arg_names
                    rows.append([scope_cell, name, arg_cell, desc])
    _emit_table(["SCOPE", "ACTION", "ARGS", "DESCRIPTION"], rows, empty_message="No actions registered.", style=st)
    return EXIT_OK


def _format_arg_summary(schema: Any) -> str:
    if not isinstance(schema, dict):
        return "-"
    props = schema.get("properties") if isinstance(schema.get("properties"), dict) else schema
    req_list = [str(k) for k in (schema.get("required") or [])] if isinstance(schema.get("required"), list) else []
    req_set = set(req_list)
    skip_keys = ("type", "properties", "required", "additionalProperties")
    keys = [str(k) for k in props if k not in skip_keys]
    if not keys:
        return "-"
    req_parts = [f"{k}*" for k in keys if k in req_set]
    opt_parts = [k for k in keys if k not in req_set]
    return ", ".join(req_parts + opt_parts)


# ----------------------------------------------------------------- prompt


def _parse_confirm_bool(val: Any) -> bool:
    if isinstance(val, bool):
        return val
    if isinstance(val, (int, float)):
        return bool(val)
    low = str(val or "").strip().lower()
    if low in ("1", "true", "yes", "y", "on"):
        return True
    if low in ("0", "false", "no", "n", "off", ""):
        return False
    return False


def cmd_prompt(argv: Sequence[str], ctx: CliContext) -> int:
    ap = _ArgParser(
        prog="kore prompt",
        description="Display a cross-client Human-in-the-Loop modal (input|pick|confirm) and wait for response.",
    )
    ap.add_argument("kind", choices=["input", "pick", "confirm"], help="prompt kind")
    ap.add_argument("--title", required=True, help="modal title")
    ap.add_argument("--message", default="", help="optional prompt description")
    ap.add_argument("--default", dest="default_val", default="", help="default input value")
    ap.add_argument("--option", dest="options", action="append", default=[], metavar="VALUE:LABEL",
                    help="choice for `pick` (repeatable, format VALUE:LABEL or VALUE)")
    ap.add_argument("--timeout", dest="prompt_timeout", default="120s", help="modal timeout (default: 120s)")
    args, ctx = _parse_with_globals(ap, argv, ctx, skip_flags=frozenset({"--timeout"}))

    timeout_secs = parse_duration(args.prompt_timeout, default=120.0)
    parsed_opts: list[dict[str, str]] = []
    for raw in args.options:
        if ":" in raw:
            val, lbl = raw.split(":", 1)
            parsed_opts.append({"value": val.strip(), "label": lbl.strip() or val.strip()})
        else:
            parsed_opts.append({"value": raw.strip(), "label": raw.strip()})

    if args.kind == "pick" and not parsed_opts:
        raise UsageError("kore prompt pick requires at least one --option VALUE:LABEL")

    body: dict[str, Any] = {
        "mode": args.kind,
        "kind": args.kind,
        "title": args.title,
        "placeholder": args.message,
        "default_value": args.default_val,
        "options": parsed_opts,
        "timeout_s": timeout_secs,
    }
    if ctx.opts.client:
        body["client_id"] = ctx.opts.client
    if ctx.opts.session or ctx.inherited_session():
        body["session_key"] = ctx.opts.session or ctx.inherited_session()

    _, res = ctx.client.request("POST", "/api/kore/ui-prompt", body=body, timeout=timeout_secs + 10.0, check=True)
    if ctx.opts.as_json:
        emit_json(res if isinstance(res, dict) else {"ok": True, "result": res})
        if args.kind == "confirm" and isinstance(res, dict) and res.get("cancelled"):
            return EXIT_ERR
    else:
        val = res.get("value") if isinstance(res, dict) else res
        if args.kind == "confirm":
            if isinstance(res, dict):
                if res.get("cancelled"):
                    accepted = False
                elif "confirmed" in res and res.get("confirmed") is not None:
                    accepted = _parse_confirm_bool(res.get("confirmed"))
                else:
                    accepted = _parse_confirm_bool(res.get("value"))
            else:
                accepted = _parse_confirm_bool(val)
            sys.stdout.write(("yes" if accepted else "no") + "\n")
            return EXIT_OK if accepted else EXIT_ERR
        if isinstance(res, dict) and res.get("cancelled"):
            return EXIT_ERR
        sys.stdout.write(f"{'' if val is None else val}\n")
    return EXIT_OK
