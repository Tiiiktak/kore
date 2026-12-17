"""Resource CRUD commands for the unified `kore` multiplexer CLI.

Commands:
- `session`: new | ls, list | inspect | rename | move | kill | undo-close
- `window`:  new | ls, list | inspect | focus | move | rename | close
- `block`:   new | ls, list | inspect | focus | types | send | send-key |
             capture | zoom | move | swap | stream | call | rename | close
- `client`:  ls, list | inspect  (+ 100% legacy worker-node `kore client --server ... --token ...` compat!)

100% Python stdlib only. Never imports `kore.workbench.server`.
"""
from __future__ import annotations

import argparse
import inspect
import secrets
import sys
import time
import urllib.parse
from typing import Any, Sequence

import kore.cli_runtime as cli_runtime
from kore.cli_runtime import (
    EXIT_ERR,
    EXIT_OK,
    CliContext,
    NotFoundError,
    UsageError,
    emit_json,
    emit_table,
    extract_global_flags,
    full_session_name,
    load_json_arg,
    short_id,
    use_color,
)


def _style_for_ctx(ctx: CliContext, *, stream: Any = None) -> Any:
    style_cls = getattr(cli_runtime, "Style", None)
    if style_cls is not None:
        return style_cls.for_ctx(ctx, stream=stream)
    return None


def _emit_table(
    headers: Sequence[str],
    rows: Sequence[Sequence[Any]],
    *,
    empty_message: str = "",
    style: Any = None,
) -> None:
    if style is not None and "style" in inspect.signature(emit_table).parameters:
        emit_table(headers, rows, empty_message=empty_message, style=style)
    else:
        emit_table(headers, rows, empty_message=empty_message)


class _ArgParser(argparse.ArgumentParser):
    def error(self, message: str) -> None:  # type: ignore[override]
        raise UsageError(f"{self.prog}: {message}")


def _parse_with_globals(
    parser: argparse.ArgumentParser, argv: Sequence[str], ctx: CliContext
) -> tuple[argparse.Namespace, CliContext]:
    new_opts, cleaned = extract_global_flags(argv, base=ctx.opts)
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


# ----------------------------------------------------------------- session


def cmd_session(argv: Sequence[str], ctx: CliContext) -> int:
    pre_opts, rem = extract_global_flags(argv, base=ctx.opts, stop_at_positional=True)
    if pre_opts != ctx.opts:
        ctx = CliContext(pre_opts, env=ctx.env)

    if not rem or rem[0] in ("-h", "--help"):
        sys.stdout.write(
            "usage: kore session <subcommand> [options]\n\n"
            "Subcommands:\n"
            "  new         Create a new session/workspace\n"
            "  ls, list    List sessions\n"
            "  inspect     Inspect session, layout, windows, and attached clients\n"
            "  rename      Rename a session label/title\n"
            "  move        Reorder a session/workspace (--before|--after|--index)\n"
            "  kill        Kill one or more sessions\n"
            "  undo-close  List or restore live-PTY sessions held in grace window\n"
        )
        return EXIT_OK

    sub = rem[0]
    rest = list(rem[1:])

    from kore.cli_cmds import common as common_cmds  # noqa: PLC0415

    if sub == "new":
        return common_cmds.cmd_new(rest, ctx)
    if sub in ("ls", "list"):
        return common_cmds.cmd_ls(rest, ctx)
    if sub == "kill":
        return common_cmds.cmd_kill(rest, ctx)

    if sub == "inspect":
        ap = _ArgParser(prog="kore session inspect", description="Inspect a session, layout, and attached clients.")
        ap.add_argument("target", nargs="?", default="", help="session ID, name, or block ID")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        tgt = ctx.resolve_target(args.target, kind="session")

        _, layout_res = ctx.client.request("GET", "/api/kore/layout")
        qs_cli = urllib.parse.urlencode({"session": tgt.session_key or tgt.session_id})
        _, cli_res = ctx.client.request("GET", f"/api/kore/clients?{qs_cli}")
        qs_st = urllib.parse.urlencode({"node_ip": tgt.node_ip, "name": tgt.name})
        _, st_res = ctx.client.request("GET", f"/api/kore/status?{qs_st}")

        payload = layout_res.get("payload") if isinstance(layout_res, dict) and isinstance(layout_res.get("payload"), dict) else (layout_res if isinstance(layout_res, dict) else {})
        active_ws = payload.get("activeWorkspaceId") or payload.get("active_workspace_id") or ""
        workspaces = payload.get("workspaces") if isinstance(payload.get("workspaces"), dict) else {}
        ws_order = payload.get("workspaceOrder") if isinstance(payload.get("workspaceOrder"), list) else list(workspaces.keys())
        windows_out = []
        focused_block_id = ""
        for idx, wid in enumerate(ws_order, 1):
            ws = workspaces.get(wid) if isinstance(workspaces.get(wid), dict) else {}
            fg = ws.get("focusedGroupId") or ""
            if wid == active_ws and fg:
                focused_block_id = str(fg)
            windows_out.append({
                "index": idx,
                "id": wid,
                "label": ws.get("label") or ws.get("name") or wid,
                "active": wid == active_ws,
                "focused_block_id": fg,
                "groups": list((ws.get("groups") or {}).keys()) if isinstance(ws.get("groups"), dict) else [],
            })

        out = {
            "ok": True,
            "session_id": tgt.session_id,
            "session_key": tgt.session_key,
            "node_ip": tgt.node_ip,
            "name": tgt.name,
            "label": tgt.label,
            "active_workspace_id": active_ws,
            "active_window_id": active_ws,
            "focused_block_id": focused_block_id or tgt.block_id,
            "windows": windows_out,
            "clients": cli_res.get("clients") if isinstance(cli_res, dict) else [],
            "status": st_res if isinstance(st_res, dict) else {},
            "layout": payload,
        }
        if ctx.opts.as_json:
            emit_json(out)
        else:
            sys.stdout.write(
                f"Session:   {out['session_key']} ({out['session_id'] or '-'})\n"
                f"Node:      {out['node_ip']}\n"
                f"Workspace: {out['active_workspace_id'] or '-'}\n"
                f"Focused:   {out['focused_block_id'] or '-'}\n"
                f"Windows:   {len(windows_out)}\n"
                f"Clients:   {len(out['clients'])}\n"
            )
        return EXIT_OK

    if sub == "rename":
        ap = _ArgParser(prog="kore session rename", description="Rename a session label/title.")
        ap.add_argument("args", nargs="+", help="[SESSION] LABEL")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        if len(args.args) == 1:
            sess_ref, label = "", args.args[0]
        elif len(args.args) == 2:
            sess_ref, label = args.args[0], args.args[1]
        else:
            raise UsageError("usage: kore session rename [SESSION] LABEL")
        tgt = ctx.resolve_target(sess_ref, kind="session")
        body = {
            "node_ip": tgt.node_ip,
            "name": tgt.name,
            "session_key": tgt.session_key,
            "title": label,
            "label": label,
        }
        _, res = ctx.client.request("POST", "/api/kore/session/title", body=body, check=True)
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": True, "session_key": tgt.session_key, "label": label})
        else:
            sys.stdout.write(f"renamed {tgt.session_key} -> {label}\n")
        return EXIT_OK

    if sub == "move":
        ap = _ArgParser(prog="kore session move", description="Reorder a session/workspace.")
        ap.add_argument("target", nargs="?", default="", help="session/workspace target")
        grp = ap.add_mutually_exclusive_group(required=True)
        grp.add_argument("--before", default="", help="place before target")
        grp.add_argument("--after", default="", help="place after target")
        grp.add_argument("--index", type=int, default=None, help="1-based position")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        tgt = ctx.resolve_target(args.target, kind="session")
        body: dict[str, Any] = {"op": "window.move", "workspace_id": tgt.window_id or tgt.session_id or tgt.session_key}
        if args.before:
            body["before"] = args.before
        if args.after:
            body["after"] = args.after
        if args.index is not None:
            body["index"] = int(args.index)
        _, res = ctx.client.request("POST", "/api/kore/layout/op", body=body, check=True)
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": True})
        else:
            sys.stdout.write(f"moved {tgt.session_key}\n")
        return EXIT_OK

    if sub == "undo-close":
        ap = _ArgParser(prog="kore session undo-close", description="List or restore held live-PTY sessions.")
        ap.add_argument("action", nargs="?", default="ls", choices=["ls", "list", "restore"])
        ap.add_argument("target_id", nargs="?", default="", help="undo-close entry ID to restore")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        if args.action in ("ls", "list"):
            _, res = ctx.client.request("GET", "/api/kore/undo-close", check=True)
            entries = res.get("entries") or res.get("items") or [] if isinstance(res, dict) else []
            if ctx.opts.as_json:
                emit_json({"ok": True, "entries": entries})
                return EXIT_OK
            now = time.time()
            rows = []
            for e in entries:
                if not isinstance(e, dict):
                    continue
                eid = str(e.get("undo_id") or e.get("id") or "")
                skey = str(
                    e.get("session_key")
                    or (f"{e.get('node_ip')}/{e.get('name')}" if e.get("node_ip") and e.get("name") else "")
                    or e.get("name")
                    or "-"
                )
                ttl = e.get("ttl_remaining")
                if ttl is None:
                    ttl = e.get("expires_in")
                if ttl is None and e.get("expires_at") is not None:
                    try:
                        ttl = max(0, int(round(float(e["expires_at"]) - now)))
                    except (TypeError, ValueError):
                        ttl = "-"
                rows.append([short_id(eid, short=ctx.opts.short), skey, "-" if ttl is None else f"{ttl}s"])
            emit_table(["ID", "SESSION", "TTL"], rows, empty_message="No undoable closed sessions.")
            return EXIT_OK
        if not args.target_id:
            raise UsageError("usage: kore session undo-close restore <ID>")
        _, res = ctx.client.request(
            "POST",
            "/api/kore/undo-close",
            body={"action": "restore", "undo_id": args.target_id, "id": args.target_id},
            check=True,
        )
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": True, "id": args.target_id})
        else:
            sys.stdout.write(f"restored {args.target_id}\n")
        return EXIT_OK

    raise UsageError(f"unknown session subcommand: {sub!r}")


# ----------------------------------------------------------------- window


def _load_workspaces(ctx: CliContext) -> tuple[str, list[dict[str, Any]]]:
    _, layout_res = ctx.client.request("GET", "/api/kore/layout", check=True)
    payload = (
        layout_res.get("payload")
        if isinstance(layout_res, dict) and isinstance(layout_res.get("payload"), dict)
        else (layout_res if isinstance(layout_res, dict) else {})
    )
    active_ws = str(payload.get("activeWorkspaceId") or payload.get("active_workspace_id") or "")
    workspaces = payload.get("workspaces") if isinstance(payload.get("workspaces"), dict) else {}
    ws_order = payload.get("workspaceOrder") if isinstance(payload.get("workspaceOrder"), list) else list(workspaces.keys())
    items: list[dict[str, Any]] = []
    for idx, wid in enumerate(ws_order, 1):
        ws = workspaces.get(wid) if isinstance(workspaces.get(wid), dict) else {}
        groups = ws.get("groups") if isinstance(ws.get("groups"), dict) else {}
        items.append({
            "index": idx,
            "id": wid,
            "label": ws.get("label") or ws.get("name") or wid,
            "active": wid == active_ws,
            "focused_group_id": ws.get("focusedGroupId") or "",
            "zoomed_group_id": ws.get("zoomedGroupId") or "",
            "group_count": len(groups),
            "groups": list(groups.keys()),
            "raw": ws,
        })
    return active_ws, items


def cmd_window(argv: Sequence[str], ctx: CliContext) -> int:
    pre_opts, rem = extract_global_flags(argv, base=ctx.opts, stop_at_positional=True)
    if pre_opts != ctx.opts:
        ctx = CliContext(pre_opts, env=ctx.env)

    if not rem or rem[0] in ("-h", "--help"):
        sys.stdout.write(
            "usage: kore window <subcommand> [options]\n\n"
            "Subcommands:\n"
            "  new       Create a new window/workspace\n"
            "  ls, list  List windows/workspaces\n"
            "  inspect   Inspect a window/workspace\n"
            "  focus     Focus a window (by ID, label, index, next, or prev)\n"
            "  move      Reorder or move a window\n"
            "  rename    Rename a window label\n"
            "  close     Close one or more windows\n"
        )
        return EXIT_OK

    sub = rem[0]
    rest = list(rem[1:])

    if sub == "new":
        from kore.cli_cmds import common as common_cmds  # noqa: PLC0415

        ap = _ArgParser(prog="kore window new", description="Create a new window/workspace (with optional command block).")
        ap.add_argument("label", nargs="?", default="", help="window label")
        ap.add_argument("--node", default="", help="target node IP or host alias")
        ap.add_argument("--focus", dest="focus", action="store_true", default=True)
        ap.add_argument("--no-focus", dest="focus", action="store_false")
        ap.add_argument("--empty", action="store_true", help="create an empty window without spawning a terminal block")
        common_cmds._add_terminal_creation_args(ap)

        pre_win, post_cmd = common_cmds._split_double_dash(rest)
        norm_pre_win: list[str] = []
        for tok in pre_win:
            if tok.startswith("--focus="):
                val = tok.split("=", 1)[1].strip().lower()
                norm_pre_win.append("--focus" if val in ("1", "true", "yes") else "--no-focus")
            else:
                norm_pre_win.append(tok)
        args, ctx = _parse_with_globals(ap, norm_pre_win, ctx)
        cmd_str = common_cmds._join_cmd_parts(post_cmd)
        win_label = args.label or "Workspace"

        session_id = ""
        block_id = ""
        skey = ""
        node_ip = ""
        full = ""
        cwd = ""
        tab_obj: dict[str, Any] | None = None

        if not args.empty:
            node_ip = ctx.effective_node_ip(args.node)
            raw_name = (args.label or "").strip() or f"w-{secrets.token_hex(4)}"
            full = full_session_name(raw_name)
            cwd = common_cmds._resolve_launch_cwd(args.cwd, ctx=ctx, node_ip=node_ip, explicit_node=args.node)
            start_payload: dict[str, Any] = {
                "node_ip": node_ip,
                "name": full,
                "confirm": f"start:{node_ip}:{full}",
                "cwd": cwd,
                "provider": args.provider,
                "runtime": args.runtime,
                "window": win_label,
                "wait_ready": True,
            }
            if args.model:
                start_payload["model"] = args.model
            if args.keep_open:
                start_payload["keep_open"] = True
            if args.shell:
                start_payload["shell"] = args.shell
            if args.interactive:
                start_payload["interactive"] = True
            env_map = common_cmds._collect_env_map(args.env_vars, ctx.env)
            if env_map:
                start_payload["env"] = env_map
            if cmd_str:
                start_payload["role"] = cmd_str[:200]
                start_payload["command"] = cmd_str

            s_code, s_res = ctx.client.request("POST", "/api/kore/start", body=start_payload, check=True)
            s_ok = bool(s_code in (200, 202) and isinstance(s_res, dict) and s_res.get("ok") is not False)
            if not s_ok:
                if ctx.opts.as_json:
                    emit_json(s_res if isinstance(s_res, dict) else {"ok": False})
                return EXIT_ERR
            s_ok, s_res, session_id, block_id = common_cmds._await_start_ready(ctx, s_res, node_ip=node_ip, full_name=full)
            if not s_ok:
                if ctx.opts.as_json:
                    emit_json(s_res if isinstance(s_res, dict) else {"ok": False})
                return EXIT_ERR
            skey = f"{node_ip}/{full}"
            tab_obj = {
                "kind": "chat" if args.runtime == "structured" else "terminal",
                "session_key": skey,
                "node_ip": node_ip,
                "name": full,
                "label": win_label,
                "block_id": block_id,
                "session_id": session_id,
                "entity_id": session_id,
                "provider": args.provider,
                "runtime": args.runtime,
                "cwd": cwd,
            }

        body: dict[str, Any] = {"op": "window.new", "label": win_label, "focus": bool(args.focus)}
        if ctx.opts.session:
            body["session"] = ctx.opts.session
        if node_ip:
            body["node_ip"] = node_ip
        if cwd:
            body["cwd"] = cwd
        if tab_obj is not None:
            body["tab"] = tab_obj
        _, res = ctx.client.request("POST", "/api/kore/layout/op", body=body, check=True)
        wid = str(res.get("workspace_id") or "") if isinstance(res, dict) else ""
        if ctx.opts.as_json:
            out: dict[str, Any] = dict(res) if isinstance(res, dict) else {"ok": True}
            out["ok"] = bool(out.get("ok", True))
            if wid:
                out["workspace_id"] = wid
                out["window_id"] = wid
            if not args.empty:
                out["session_id"] = session_id
                out["entity_id"] = session_id
                out["block_id"] = block_id
                out["block_ids"] = [block_id] if block_id else []
                out["session_key"] = skey
                out["node_ip"] = node_ip
                out["name"] = full
                out["cwd"] = cwd
                out["command"] = cmd_str
            emit_json(out)
        else:
            sys.stdout.write(f"{wid or block_id or 'created'}\n")
        return EXIT_OK

    if sub in ("ls", "list"):
        ap = _ArgParser(prog="kore window ls", description="List windows/workspaces.")
        ap.add_argument("-A", "--all", dest="all_wins", action="store_true")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        active_ws, items = _load_workspaces(ctx)
        if ctx.opts.as_json:
            emit_json({"ok": True, "active_workspace_id": active_ws, "windows": [{k: v for k, v in it.items() if k != "raw"} for it in items]})
            return EXIT_OK
        if ctx.opts.quiet:
            for it in items:
                sys.stdout.write(f"{it['id']}\n")
            return EXIT_OK
        rows = [
            [
                str(it["index"]),
                short_id(str(it["id"]), short=ctx.opts.short),
                it["label"],
                "*" if it["active"] else "",
                str(it["group_count"]),
            ]
            for it in items
        ]
        emit_table(["#", "ID", "LABEL", "ACTIVE", "PANES"], rows, empty_message="No windows.")
        return EXIT_OK

    if sub == "inspect":
        ap = _ArgParser(prog="kore window inspect", description="Inspect a window/workspace.")
        ap.add_argument("target", nargs="?", default="", help="window ID, label, or 1-based index")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        active_ws, items = _load_workspaces(ctx)
        q = args.target or ctx.opts.window or active_ws
        matched = _match_window(items, q)
        if matched is None:
            raise NotFoundError(f"window not found: {q}")
        out = {"ok": True, **{k: v for k, v in matched.items() if k != "raw"}, "layout": matched["raw"]}
        if ctx.opts.as_json:
            emit_json(out)
        else:
            sys.stdout.write(f"Window: {out['id']} ({out['label']}) panes={out['group_count']} active={out['active']}\n")
        return EXIT_OK

    if sub == "focus":
        ap = _ArgParser(prog="kore window focus", description="Focus a window by ID, label, index, next, or prev.")
        ap.add_argument("target", help="window ID, label, 1-based index, next, or prev")
        ap.add_argument("--wrap", action="store_true")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        body: dict[str, Any] = {"op": "window.focus", "wrap": bool(args.wrap)}
        raw = args.target.strip()
        if raw.lower() in ("next", "prev"):
            body["direction"] = raw.lower()
        elif raw.isdigit() and int(raw) >= 1:
            body["index"] = int(raw)
        else:
            body["workspace_id"] = raw
            body["label"] = raw
        _, res = ctx.client.request("POST", "/api/kore/layout/op", body=body, check=True)
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": True})
        else:
            sys.stdout.write(f"focused window: {res.get('workspace_id', raw) if isinstance(res, dict) else raw}\n")
        return EXIT_OK

    if sub == "move":
        ap = _ArgParser(prog="kore window move", description="Reorder or move a window.")
        ap.add_argument("target", nargs="?", default="", help="window ID/label/index")
        ap.add_argument("--before", default="")
        ap.add_argument("--after", default="")
        ap.add_argument("--index", type=int, default=None)
        ap.add_argument("--to", dest="to_session", default="", help="target session")
        ap.add_argument("--focus", action="store_true")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        if not (args.before or args.after or args.index is not None or args.to_session):
            raise UsageError("specify --before, --after, --index, or --to")
        body: dict[str, Any] = {"op": "window.move"}
        if args.target or ctx.opts.window:
            body["workspace_id"] = args.target or ctx.opts.window
        if args.before:
            body["before"] = args.before
        if args.after:
            body["after"] = args.after
        if args.index is not None:
            body["index"] = int(args.index)
        if args.to_session:
            body["to_session"] = args.to_session
            body["focus"] = bool(args.focus)
        _, res = ctx.client.request("POST", "/api/kore/layout/op", body=body, check=True)
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": True})
        else:
            sys.stdout.write("moved window.\n")
        return EXIT_OK

    if sub == "rename":
        ap = _ArgParser(prog="kore window rename", description="Rename a window/workspace.")
        ap.add_argument("args", nargs="+", help="[WINDOW] LABEL")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        if len(args.args) == 1:
            win_ref, label = ctx.opts.window, args.args[0]
        elif len(args.args) == 2:
            win_ref, label = args.args[0], args.args[1]
        else:
            raise UsageError("usage: kore window rename [WINDOW] LABEL")
        body: dict[str, Any] = {"op": "window.rename", "label": label}
        if win_ref:
            body["workspace_id"] = win_ref
        _, res = ctx.client.request("POST", "/api/kore/layout/op", body=body, check=True)
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": True, "label": label})
        else:
            sys.stdout.write(f"renamed window -> {label}\n")
        return EXIT_OK

    if sub == "close":
        ap = _ArgParser(prog="kore window close", description="Close one or more windows/workspaces.")
        ap.add_argument("targets", nargs="+", help="window ID(s), label(s), or index(es)")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        results = []
        for t in args.targets:
            body: dict[str, Any] = {"op": "window.close"}
            if t.isdigit() and int(t) >= 1:
                body["index"] = int(t)
            else:
                body["workspace_id"] = t
            _, res = ctx.client.request("POST", "/api/kore/layout/op", body=body, check=True)
            results.append(res if isinstance(res, dict) else {"ok": True, "target": t})
        if ctx.opts.as_json:
            emit_json({"ok": True, "closed": results})
        else:
            sys.stdout.write(f"closed {len(results)} window(s).\n")
        return EXIT_OK

    raise UsageError(f"unknown window subcommand: {sub!r}")


def _match_window(items: list[dict[str, Any]], query: str) -> dict[str, Any] | None:
    if not items:
        return None
    if not query:
        return next((i for i in items if i["active"]), items[0])
    if query.isdigit():
        idx = int(query)
        for it in items:
            if it["index"] == idx:
                return it
    ql = query.lower()
    for it in items:
        if str(it["id"]).lower() == ql or str(it["label"]).lower() == ql or str(it["id"]).endswith(query):
            return it
    return None


# ----------------------------------------------------------------- block

_BUILTIN_BLOCK_TYPES = [
    {"type": "terminal", "description": "Interactive PTY or tmux terminal pane", "methods": ["process", "modes", "ports", "format", "clear", "reset", "program_status", "program_resume", "pwd"]},
    {"type": "chat", "description": "Structured AI agent chat block (Claude/Codex/AGY/ACP)", "methods": ["send", "interrupt", "history"]},
    {"type": "files", "description": "Remote filesystem browser block", "methods": ["list", "read", "stat"]},
    {"type": "browser", "description": "Embedded web preview / localhost tunnel block", "methods": ["navigate", "reload"]},
    {"type": "tunnel", "description": "Port or SSH-agent forwarding tunnel block", "methods": ["status", "close"]},
]


def cmd_block(argv: Sequence[str], ctx: CliContext) -> int:
    pre_opts, rem = extract_global_flags(argv, base=ctx.opts, stop_at_positional=True)
    if pre_opts != ctx.opts:
        ctx = CliContext(pre_opts, env=ctx.env)

    if not rem or rem[0] in ("-h", "--help"):
        sys.stdout.write(
            "usage: kore block <subcommand> [options]\n\n"
            "Subcommands:\n"
            "  new        Create a block (terminal|chat|files|browser|tunnel)\n"
            "  ls, list   List blocks\n"
            "  inspect    Inspect block metadata and exposed methods\n"
            "  focus      Focus a block\n"
            "  types      List available block types and methods\n"
            "  send       Send literal bytes to a terminal block\n"
            "  send-key   Send key chords to a terminal block\n"
            "  capture    Capture terminal block output\n"
            "  zoom       Zoom/unzoom a block\n"
            "  move       Move a block relative to an anchor\n"
            "  swap       Swap two blocks\n"
            "  stream     Stream raw block output\n"
            "  call       Invoke a block RPC method (process, modes, ports, clear, reset, ...)\n"
            "  rename     Rename a block label\n"
            "  close      Close one or more blocks\n"
        )
        return EXIT_OK

    sub = rem[0]
    rest = list(rem[1:])

    from kore.cli_cmds import common as common_cmds  # noqa: PLC0415
    from kore.cli_cmds import layout as layout_cmds  # noqa: PLC0415

    # Shorthand delegations
    if sub == "send":
        return common_cmds.cmd_send(rest, ctx)
    if sub == "send-key":
        return common_cmds.cmd_send_key(rest, ctx)
    if sub == "capture":
        return common_cmds.cmd_capture(rest, ctx)
    if sub == "focus":
        return layout_cmds.cmd_focus(rest, ctx)
    if sub == "zoom":
        return layout_cmds.cmd_zoom(rest, ctx)
    if sub == "move":
        return layout_cmds.cmd_move(rest, ctx)
    if sub == "swap":
        return layout_cmds.cmd_swap(rest, ctx)

    if sub == "new":
        ap = _ArgParser(prog="kore block new", description="Create a new block of flavor terminal|chat|files|browser|tunnel.")
        ap.add_argument("flavor", nargs="?", default="terminal", choices=["terminal", "chat", "files", "browser", "tunnel"])
        ap.add_argument("--label", default="", help="block label")
        ap.add_argument("--split", dest="split_dir", default="right", choices=["right", "left", "above", "below"])
        ap.add_argument("--ratio", type=int, default=50)
        args, ctx = _parse_with_globals(ap, rest, ctx)
        if args.flavor == "terminal":
            return common_cmds.cmd_split(["--split", args.split_dir, "--ratio", str(args.ratio)] + (["--label", args.label] if args.label else []), ctx)
        body = {
            "op": "split",
            "direction": args.split_dir,
            "ratio": int(args.ratio),
            "tab": {"kind": args.flavor, "label": args.label or args.flavor},
        }
        if ctx.opts.block or ctx.inherited_block():
            body["anchor_block_id"] = ctx.opts.block or ctx.inherited_block()
        _, res = ctx.client.request("POST", "/api/kore/layout/op", body=body, check=True)
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": True, "flavor": args.flavor})
        else:
            sys.stdout.write(f"created {args.flavor} block: {res.get('group_id', '') if isinstance(res, dict) else ''}\n")
        return EXIT_OK

    if sub in ("ls", "list"):
        ap = _ArgParser(prog="kore block ls", description="List blocks.")
        ap.add_argument("-A", "--all", dest="all_blocks", action="store_true", help="include all nodes/sessions")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        ctx.ensure_host_resolved()
        params: dict[str, str] = {"kind": "block"}
        if not args.all_blocks and ctx.target_node_ip:
            params["node_ip"] = ctx.target_node_ip
        code, res = ctx.client.request("GET", f"/api/kore/entities?{urllib.parse.urlencode(params)}")
        blocks = res.get("entities") if (code == 200 and isinstance(res, dict) and isinstance(res.get("entities"), list)) else []
        if not blocks:
            # Fallback to roster sessions as terminal blocks
            _, ros = ctx.client.request("GET", "/api/kore/roster?scan=cluster", check=True)
            for s in (ros.get("sessions") or []) if isinstance(ros, dict) else []:
                if not isinstance(s, dict):
                    continue
                s_nip = str(s.get("node_ip") or "")
                if not args.all_blocks and ctx.target_node_ip and s_nip != ctx.target_node_ip:
                    continue
                blocks.append({
                    "id": s.get("block_id") or s.get("entity_id") or s.get("session_key"),
                    "kind": "terminal",
                    "node_ip": s_nip,
                    "session_key": s.get("session_key") or f"{s_nip}/{s.get('name', '')}",
                    "label": s.get("title") or s.get("name") or "",
                })
        if ctx.opts.as_json:
            emit_json({"ok": True, "blocks": blocks})
            return EXIT_OK
        if ctx.opts.quiet:
            for b in blocks:
                if isinstance(b, dict):
                    sys.stdout.write(f"{b.get('id') or b.get('block_id') or ''}\n")
            return EXIT_OK
        rows = [
            [
                short_id(str(b.get("id") or b.get("block_id") or ""), short=ctx.opts.short),
                b.get("kind") or b.get("flavor") or "terminal",
                b.get("node_ip") or "-",
                b.get("session_key") or b.get("name") or "-",
                b.get("label") or "-",
            ]
            for b in blocks
            if isinstance(b, dict)
        ]
        emit_table(["ID", "TYPE", "NODE", "SESSION", "LABEL"], rows, empty_message="No blocks.")
        return EXIT_OK

    if sub == "inspect":
        ap = _ArgParser(prog="kore block inspect", description="Inspect block metadata and methods.")
        ap.add_argument("target", nargs="?", default="", help="block ID or session")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        tgt = ctx.resolve_target(args.target, kind="block")
        _, act_res = ctx.client.request("GET", "/api/kore/actions")
        methods = act_res.get("block_methods") if isinstance(act_res, dict) else _BUILTIN_BLOCK_TYPES[0]["methods"]
        out = {"ok": True, "block": tgt.to_dict(), "methods": methods}
        if ctx.opts.as_json:
            emit_json(out)
        else:
            sys.stdout.write(
                f"Block:   {tgt.block_id or tgt.session_key}\n"
                f"Session: {tgt.session_key} ({tgt.session_id or '-'})\n"
                f"Node:    {tgt.node_ip}\n"
                f"Label:   {tgt.label}\n"
            )
        return EXIT_OK

    if sub == "types":
        ap = _ArgParser(prog="kore block types", description="List available block types.")
        _, ctx = _parse_with_globals(ap, rest, ctx)
        if ctx.opts.as_json:
            emit_json({"ok": True, "types": _BUILTIN_BLOCK_TYPES})
            return EXIT_OK
        rows = [[t["type"], ", ".join(t["methods"]), t["description"]] for t in _BUILTIN_BLOCK_TYPES]
        emit_table(["TYPE", "METHODS", "DESCRIPTION"], rows)
        return EXIT_OK

    if sub == "stream":
        ap = _ArgParser(prog="kore block stream", description="Stream raw block output bytes.")
        ap.add_argument("target", nargs="?", default="", help="block ID or session")
        ap.add_argument("data_ref", nargs="?", default="", help="optional data reference")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        tgt = ctx.resolve_target(args.target, kind="block")
        qs = urllib.parse.urlencode({"node_ip": tgt.node_ip, "name": tgt.name, "ansi": "1", "lines": "5000"})
        code, res = ctx.client.request("GET", f"/api/kore/read?{qs}", check=True)
        out = str(res.get("output") or "") if isinstance(res, dict) else str(res)
        sys.stdout.write(out)
        sys.stdout.flush()
        return EXIT_OK if code == 200 else EXIT_ERR

    if sub == "call":
        ap = _ArgParser(prog="kore block call", description="Invoke a block RPC method (e.g. process, modes, ports, clear, reset).")
        ap.add_argument("method", help="block method name (e.g. process, terminal.clear)")
        ap.add_argument("raw_args", nargs="?", default="", help="JSON object, @file, or '-' (stdin)")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        tgt = ctx.resolve_target("", kind="block")
        call_args: dict[str, Any] = {}
        if args.raw_args:
            loaded = load_json_arg(args.raw_args)
            if not isinstance(loaded, dict):
                raise UsageError("block call ARGS must be a JSON object")
            call_args = loaded
        method_name = args.method if "." in args.method else f"terminal.{args.method}"
        body: dict[str, Any] = {
            "action": method_name,
            "args": call_args,
            "session_key": tgt.session_key,
            "block_id": tgt.block_id,
            "timeout_ms": int(ctx.opts.timeout * 1000),
        }
        _, res = ctx.client.request("POST", "/api/kore/client/perform", body=body, check=True)
        emit_json(res if isinstance(res, dict) else {"ok": True, "result": res})
        return EXIT_OK

    if sub == "rename":
        ap = _ArgParser(prog="kore block rename", description="Rename a block label.")
        ap.add_argument("args", nargs="+", help="[BLOCK] LABEL")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        if len(args.args) == 1:
            ref, label = "", args.args[0]
        elif len(args.args) == 2:
            ref, label = args.args[0], args.args[1]
        else:
            raise UsageError("usage: kore block rename [BLOCK] LABEL")
        tgt = ctx.resolve_target(ref, kind="block")
        _, res = ctx.client.request(
            "POST",
            "/api/kore/session/title",
            body={"node_ip": tgt.node_ip, "name": tgt.name, "title": label, "block_id": tgt.block_id},
            check=True,
        )
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": True, "label": label})
        else:
            sys.stdout.write(f"renamed block -> {label}\n")
        return EXIT_OK

    if sub == "close":
        ap = _ArgParser(prog="kore block close", description="Close one or more blocks.")
        ap.add_argument("targets", nargs="+", help="block target(s)")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        resolved = ctx.resolve_many(args.targets, kind="block")
        results = []
        all_ok = True
        for tgt in resolved:
            l_code, l_res = ctx.client.request(
                "POST",
                "/api/kore/layout/op",
                body={"op": "close_group", "block_id": tgt.block_id or tgt.session_key, "session_key": tgt.session_key},
                check=False,
            )
            if l_code in (0, 401, 403, 502, 503, 504):
                ctx.client._check_response(l_code, l_res, "/api/kore/layout/op")
            ok_item = bool(l_code == 200 or (l_code == 404))
            if l_code >= 400 and l_code != 404:
                ok_item = False
            if tgt.node_ip and tgt.name:
                full_nm = full_session_name(tgt.name)
                s_code, s_res = ctx.client.request(
                    "POST",
                    "/api/kore/stop",
                    body={"node_ip": tgt.node_ip, "name": full_nm, "confirm": f"stop:{tgt.node_ip}:{full_nm}", "wait_ready": True},
                    check=False,
                )
                if s_code in (0, 401, 403, 502, 503, 504):
                    ctx.client._check_response(s_code, s_res, "/api/kore/stop")
                if s_code >= 400 or (isinstance(s_res, dict) and s_res.get("ok") is False):
                    ok_item = False
            if not ok_item:
                all_ok = False
            results.append({**tgt.to_dict(), "ok": ok_item})
        if ctx.opts.as_json:
            emit_json({"ok": all_ok, "closed": results})
        else:
            sys.stdout.write(f"closed {sum(1 for r in results if r['ok'])}/{len(results)} block(s).\n")
        return EXIT_OK if all_ok else EXIT_ERR

    raise UsageError(f"unknown block subcommand: {sub!r}")


# ----------------------------------------------------------------- client (with 100% worker-join compat!)


def cmd_client(argv: Sequence[str], ctx: CliContext) -> int:
    """`kore client ls|list|inspect` for connected browser/CLI clients,
    with 100% backwards-compatible fallback to legacy worker-node join
    (`kore client --server <ip:port> --token <tok> [--foreground]`) whenever
    the first argument is NOT `ls`, `list`, or `inspect`!
    """
    pre_opts, rem = extract_global_flags(argv, base=ctx.opts, stop_at_positional=True)
    if not rem or rem[0] not in ("ls", "list", "inspect"):
        from kore import cli as cli_mod  # noqa: PLC0415
        return cli_mod._client(list(argv))

    if pre_opts != ctx.opts:
        ctx = CliContext(pre_opts, env=ctx.env)

    sub = rem[0]
    rest = list(rem[1:])

    if sub in ("ls", "list"):
        ap = _ArgParser(prog="kore client ls", description="List connected browser & CLI clients.")
        ap.add_argument("--all", dest="include_all", action="store_true", help="include CLI clients")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        # Intentionally does NOT default to KORE_BLOCK session!
        params: dict[str, str] = {}
        if ctx.opts.session:
            params["session"] = ctx.opts.session
        if args.include_all or ctx.opts.as_json:
            params["all"] = "1"
        qs = ("?" + urllib.parse.urlencode(params)) if params else ""
        _, res = ctx.client.request("GET", f"/api/kore/clients{qs}", check=True)
        clients = res.get("clients") if isinstance(res, dict) else []
        if not isinstance(clients, list):
            clients = []
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": True, "clients": clients})
            return EXIT_OK
        if ctx.opts.quiet:
            for c in clients:
                if isinstance(c, dict):
                    sys.stdout.write(f"{c.get('client_id') or c.get('id') or ''}\n")
            return EXIT_OK
        rows = [
            [
                short_id(str(c.get("client_id") or c.get("id") or ""), short=ctx.opts.short),
                c.get("kind") or "browser",
                c.get("label") or "-",
                c.get("ip") or "-",
                c.get("state") or ("connected" if c.get("connected", True) else "grace"),
                c.get("active_workspace_id") or "-",
            ]
            for c in clients
            if isinstance(c, dict)
        ]
        emit_table(["ID", "KIND", "LABEL", "IP", "STATE", "WORKSPACE"], rows, empty_message="No connected clients.")
        return EXIT_OK

    # inspect
    ap = _ArgParser(prog="kore client inspect", description="Inspect a connected client and its advertised actions.")
    ap.add_argument("target", nargs="?", default="", help="client ID, label, or suffix")
    args, ctx = _parse_with_globals(ap, rest, ctx)
    _, res = ctx.client.request("GET", "/api/kore/clients?all=1", check=True)
    clients = res.get("clients") if isinstance(res, dict) else []
    q = (args.target or ctx.opts.client).strip()
    matched = None
    if not q:
        if len(clients) == 1:
            matched = clients[0]
        elif not clients:
            raise NotFoundError("no connected clients")
        else:
            raise UsageError("multiple clients connected; specify CLIENT or -C/--client")
    else:
        ql = q.lower()
        for c in clients:
            if not isinstance(c, dict):
                continue
            cid = str(c.get("client_id") or c.get("id") or "")
            lbl = str(c.get("label") or "")
            if cid.lower() == ql or lbl.lower() == ql or cid.endswith(q):
                matched = c
                break
        if matched is None:
            raise NotFoundError(f"client not found: {q}")
    if ctx.opts.as_json:
        emit_json({"ok": True, "client": matched})
    else:
        cid = matched.get("client_id") or matched.get("id") or "-"
        acts = matched.get("actions") or []
        sys.stdout.write(
            f"Client:    {cid}\n"
            f"Kind:      {matched.get('kind', 'browser')}\n"
            f"Label:     {matched.get('label', '-')}\n"
            f"IP:        {matched.get('ip', '-')}\n"
            f"Actions:   {len(acts)}\n"
        )
    return EXIT_OK
