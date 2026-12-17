"""Live workbench layout commands for the unified `kore` multiplexer CLI.

Commands:
- `focus`, `zoom`, `move`, `swap`, `resize`.

Drives live browser workbenches via `POST /api/kore/layout/op` -> `layout_sync`
(works headless too!). Also supports direct PTY resize via `--cols`/`--rows`.

100% Python stdlib only. Never imports `kore.workbench.server`.
"""
from __future__ import annotations

import argparse
import sys
from typing import Any, Sequence

from kore.cli_runtime import (
    EXIT_OK,
    CliContext,
    UsageError,
    emit_json,
    extract_global_flags,
    full_session_name,
)

_FOCUS_DIRS = ("left", "right", "up", "down", "next", "prev")
_MOVE_DIRS = ("right", "left", "above", "below")
_RESIZE_DIRS = ("left", "right", "up", "down")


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


def _attach_scope(body: dict[str, Any], ctx: CliContext) -> dict[str, Any]:
    if ctx.opts.window:
        body["workspace_id"] = ctx.opts.window
    if ctx.opts.client:
        body["client_id"] = ctx.opts.client
    if ctx.opts.session:
        body["session"] = ctx.opts.session
    return body


# ----------------------------------------------------------------- focus


def cmd_focus(argv: Sequence[str], ctx: CliContext) -> int:
    ap = _ArgParser(
        prog="kore focus",
        description="Focus a pane/block, workspace index (1-based), or direction (left|right|up|down|next|prev).",
    )
    ap.add_argument("target", help="direction (left|right|up|down|next|prev), 1-based workspace index, or block/window target")
    ap.add_argument("--wrap", action="store_true", help="wrap around when stepping next/prev")
    ap.add_argument("--pane", action="store_true", help="interpret numeric index as 1-based pane index instead of workspace index")
    args, ctx = _parse_with_globals(ap, argv, ctx)

    raw = args.target.strip()
    body: dict[str, Any] = {"op": "focus", "wrap": bool(args.wrap)}
    _attach_scope(body, ctx)

    if raw.lower() in _FOCUS_DIRS:
        body["direction"] = raw.lower()
        cur_block = ctx.opts.block or ctx.inherited_block()
        if cur_block:
            body["block_id"] = cur_block
    elif raw.isdigit() and int(raw) >= 1:
        if args.pane:
            body["op"] = "focus"
            body["index"] = int(raw)
        else:
            body = {"op": "window.focus", "index": int(raw), "wrap": bool(args.wrap)}
            _attach_scope(body, ctx)
    else:
        tgt = ctx.resolve_target(raw, kind="block", allow_env=False, allow_sole=False)
        if tgt.block_id:
            body["block_id"] = tgt.block_id
        if tgt.session_id:
            body["session_id"] = tgt.session_id
        if tgt.session_key:
            body["session_key"] = tgt.session_key
        if tgt.window_id:
            body["workspace_id"] = tgt.window_id

    _, res = ctx.client.request("POST", "/api/kore/layout/op", body=body, check=True)
    if ctx.opts.as_json:
        emit_json(res if isinstance(res, dict) else {"ok": True})
    else:
        focused = (res.get("focused_group_id") or res.get("workspace_id") or raw) if isinstance(res, dict) else raw
        sys.stdout.write(f"focused: {focused}\n")
    return EXIT_OK


# ----------------------------------------------------------------- zoom


def cmd_zoom(argv: Sequence[str], ctx: CliContext) -> int:
    ap = _ArgParser(prog="kore zoom", description="Toggle or set zoom on a pane/block.")
    ap.add_argument("block", nargs="?", default="", help="target block (defaults to KORE_BLOCK or focused)")
    grp = ap.add_mutually_exclusive_group()
    grp.add_argument("--on", dest="zoom_on", action="store_true", help="enable zoom")
    grp.add_argument("--off", dest="zoom_off", action="store_true", help="disable zoom")
    args, ctx = _parse_with_globals(ap, argv, ctx)

    mode = "on" if args.zoom_on else ("off" if args.zoom_off else "toggle")
    body: dict[str, Any] = {"op": "zoom", "mode": mode}
    _attach_scope(body, ctx)

    ref = args.block or ctx.opts.block or ctx.inherited_block()
    if ref:
        tgt = ctx.resolve_target(ref, kind="block", allow_env=False, allow_sole=False)
        if tgt.block_id:
            body["block_id"] = tgt.block_id
        if tgt.session_id:
            body["session_id"] = tgt.session_id
        if tgt.session_key:
            body["session_key"] = tgt.session_key

    _, res = ctx.client.request("POST", "/api/kore/layout/op", body=body, check=True)
    if ctx.opts.as_json:
        emit_json(res if isinstance(res, dict) else {"ok": True, "mode": mode})
    else:
        zid = res.get("zoomed_group_id") if isinstance(res, dict) else None
        sys.stdout.write(f"zoom: {zid or 'off'}\n")
    return EXIT_OK


# ----------------------------------------------------------------- move


def cmd_move(argv: Sequence[str], ctx: CliContext) -> int:
    ap = _ArgParser(
        prog="kore move",
        description="Move a block beside ANCHOR (right|left|above|below) without restarting its process.",
    )
    ap.add_argument("pos", nargs="+", help="[BLOCK] (right|left|above|below) ANCHOR")
    ap.add_argument("--ratio", type=int, default=50, help="split ratio percentage 1..99 (default: 50)")
    args, ctx = _parse_with_globals(ap, argv, ctx)

    if not (1 <= int(args.ratio) <= 99):
        raise UsageError(f"--ratio must be between 1 and 99 (got {args.ratio})")

    if len(args.pos) == 2:
        src_ref = ctx.opts.block or ctx.inherited_block()
        direction, anchor_ref = args.pos[0].lower(), args.pos[1]
    elif len(args.pos) == 3:
        src_ref, direction, anchor_ref = args.pos[0], args.pos[1].lower(), args.pos[2]
    else:
        raise UsageError("usage: kore move [BLOCK] (right|left|above|below) ANCHOR [--ratio PCT]")

    if direction not in _MOVE_DIRS:
        raise UsageError(f"move direction must be one of {_MOVE_DIRS}, got {direction!r}")

    src_tgt = ctx.resolve_target(src_ref, kind="block")
    anchor_tgt = ctx.resolve_target(anchor_ref, kind="block", allow_env=False, allow_sole=False)

    body: dict[str, Any] = {
        "op": "move",
        "direction": direction,
        "ratio": int(args.ratio),
        "source_block_id": src_tgt.block_id or src_tgt.session_key,
        "anchor_block_id": anchor_tgt.block_id or anchor_tgt.session_key,
    }
    if src_tgt.session_key:
        body["source_session_key"] = src_tgt.session_key
    if src_tgt.session_id:
        body["source_session_id"] = src_tgt.session_id
    if anchor_tgt.session_key:
        body["anchor_session_key"] = anchor_tgt.session_key
    if anchor_tgt.session_id:
        body["anchor_session_id"] = anchor_tgt.session_id
    _attach_scope(body, ctx)

    _, res = ctx.client.request("POST", "/api/kore/layout/op", body=body, check=True)
    if ctx.opts.as_json:
        emit_json(res if isinstance(res, dict) else {"ok": True})
    else:
        sys.stdout.write(f"moved {src_tgt.block_id or src_tgt.session_key} {direction} of {anchor_tgt.block_id or anchor_tgt.session_key}\n")
    return EXIT_OK


# ----------------------------------------------------------------- swap


def cmd_swap(argv: Sequence[str], ctx: CliContext) -> int:
    ap = _ArgParser(prog="kore swap", description="Atomically swap two panes/blocks in place.")
    ap.add_argument("block_a", help="first block")
    ap.add_argument("block_b", help="second block")
    args, ctx = _parse_with_globals(ap, argv, ctx)

    # Atomic pre-resolution of both targets
    resolved = ctx.resolve_many([args.block_a, args.block_b], kind="block")
    a, b = resolved[0], resolved[1]

    body: dict[str, Any] = {
        "op": "swap",
        "a_block_id": a.block_id or a.session_key,
        "b_block_id": b.block_id or b.session_key,
    }
    if a.session_key:
        body["a_session_key"] = a.session_key
    if a.session_id:
        body["a_session_id"] = a.session_id
    if b.session_key:
        body["b_session_key"] = b.session_key
    if b.session_id:
        body["b_session_id"] = b.session_id
    _attach_scope(body, ctx)

    _, res = ctx.client.request("POST", "/api/kore/layout/op", body=body, check=True)
    if ctx.opts.as_json:
        emit_json(res if isinstance(res, dict) else {"ok": True})
    else:
        sys.stdout.write(f"swapped {a.block_id or a.session_key} <-> {b.block_id or b.session_key}\n")
    return EXIT_OK


# ----------------------------------------------------------------- resize


def cmd_resize(argv: Sequence[str], ctx: CliContext) -> int:
    ap = _ArgParser(
        prog="kore resize",
        description="Resize a split pane ratio (--ratio, --delta, direction [STEP], --balance) or PTY (--cols/--rows).",
    )
    ap.add_argument("pos", nargs="*", help="[BLOCK] [left|right|up|down] [STEP]")
    ap.add_argument("--ratio", type=int, default=None, help="absolute split ratio 1..99")
    ap.add_argument("--delta", type=int, default=None, help="relative percentage delta (e.g. +10 or -10)")
    ap.add_argument("--balance", action="store_true", help="equalize all splits in active workspace")
    ap.add_argument("--cols", type=int, default=None, help="resize terminal PTY columns")
    ap.add_argument("--rows", type=int, default=None, help="resize terminal PTY rows")
    args, ctx = _parse_with_globals(ap, argv, ctx)

    # Parse flexible positional args: [BLOCK] [DIR] [STEP]
    block_ref = ""
    direction = ""
    step: int | None = None
    pos = list(args.pos)
    if pos:
        if pos[0].lower() in _RESIZE_DIRS:
            direction = pos[0].lower()
            if len(pos) >= 2:
                try:
                    step = int(pos[1])
                except ValueError as exc:
                    raise UsageError(f"resize step must be an integer, got {pos[1]!r}") from exc
        else:
            block_ref = pos[0]
            if len(pos) >= 2 and pos[1].lower() in _RESIZE_DIRS:
                direction = pos[1].lower()
                if len(pos) >= 3:
                    try:
                        step = int(pos[2])
                    except ValueError as exc:
                        raise UsageError(f"resize step must be an integer, got {pos[2]!r}") from exc
            elif len(pos) >= 2:
                raise UsageError(f"invalid resize argument: {pos[1]!r}")

    # Direct PTY cols/rows resize
    if args.cols is not None or args.rows is not None:
        if args.cols is None or args.rows is None:
            raise UsageError("--cols and --rows must be specified together")
        tgt = ctx.resolve_target(block_ref, kind="block")
        full_nm = full_session_name(tgt.name)
        body_pty = {
            "node_ip": tgt.node_ip,
            "name": full_nm,
            "cols": int(args.cols),
            "rows": int(args.rows),
            "confirm": f"resize:{tgt.node_ip}:{full_nm}",
        }
        _, res = ctx.client.request("POST", "/api/kore/resize", body=body_pty, check=True)
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": True, "cols": args.cols, "rows": args.rows})
        else:
            sys.stdout.write(f"resized PTY {tgt.session_key} to {args.cols}x{args.rows}\n")
        return EXIT_OK

    if args.balance:
        body_bal = _attach_scope({"op": "balance"}, ctx)
        _, res = ctx.client.request("POST", "/api/kore/layout/op", body=body_bal, check=True)
        if ctx.opts.as_json:
            emit_json(res if isinstance(res, dict) else {"ok": True})
        else:
            sys.stdout.write("balanced splits.\n")
        return EXIT_OK

    if args.ratio is None and args.delta is None and not direction:
        raise UsageError("specify --ratio PCT, --delta +-PCT, direction (left|right|up|down [STEP]), --balance, or --cols/--rows")

    if args.ratio is not None and not (1 <= int(args.ratio) <= 99):
        raise UsageError(f"--ratio must be between 1 and 99 (got {args.ratio})")

    body: dict[str, Any] = {"op": "resize"}
    _attach_scope(body, ctx)
    ref = block_ref or ctx.opts.block or ctx.inherited_block()
    if ref:
        tgt = ctx.resolve_target(ref, kind="block", allow_env=False, allow_sole=False)
        if tgt.block_id:
            body["block_id"] = tgt.block_id
        if tgt.session_id:
            body["session_id"] = tgt.session_id
        if tgt.session_key:
            body["session_key"] = tgt.session_key
    if args.ratio is not None:
        body["ratio"] = int(args.ratio)
    if args.delta is not None:
        body["delta"] = int(args.delta)
    if direction:
        body["direction"] = direction
        if step is not None:
            body["step"] = int(step)

    _, res = ctx.client.request("POST", "/api/kore/layout/op", body=body, check=True)
    if ctx.opts.as_json:
        emit_json(res if isinstance(res, dict) else {"ok": True})
    else:
        sys.stdout.write("resized pane.\n")
    return EXIT_OK
