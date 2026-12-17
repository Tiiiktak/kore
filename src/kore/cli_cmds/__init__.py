"""Unified `kore` multiplexer CLI command registry & grouped `--help` renderer.

100% Python stdlib only. Never imports `kore.workbench.server`.
"""
from __future__ import annotations

import platform
import sys
from typing import Callable, Sequence

from kore.cli_cmds import automation, cluster, common, internal, layout, resources
from kore.cli_runtime import (
    EXIT_OK,
    CliContext,
    Style,
    UsageError,
    emit_json,
    extract_global_flags,
    pad_right,
)

CommandHandler = Callable[[Sequence[str], CliContext], int]


def _cmd_version(argv: Sequence[str], ctx: CliContext) -> int:
    from kore.cli_runtime import extract_global_flags  # noqa: PLC0415

    opts, _ = extract_global_flags(argv, base=ctx.opts)
    try:
        from kore import __version__ as ver  # noqa: PLC0415
    except Exception:
        ver = "?"
    try:
        from kore.contracts.schema import API_REVISION, PROTOCOL_VERSION  # noqa: PLC0415
    except Exception:
        API_REVISION, PROTOCOL_VERSION = 43, 3

    info = {
        "ok": True,
        "version": ver,
        "protocol_version": PROTOCOL_VERSION,
        "api_revision": API_REVISION,
        "platform": f"{sys.platform}/{platform.machine()}",
        "python": platform.python_version(),
    }
    if opts.as_json:
        emit_json(info)
    else:
        sys.stdout.write(
            f"kore {ver} ({info['platform']}, protocol v{PROTOCOL_VERSION}, api_rev {API_REVISION})\n"
        )
    return EXIT_OK


def _cmd_help(argv: Sequence[str], ctx: CliContext) -> int:
    new_opts, rem = extract_global_flags(argv, base=ctx.opts, stop_at_positional=True)
    if new_opts != ctx.opts:
        ctx = CliContext(new_opts, env=ctx.env)
    if not rem or rem[0] in ("-h", "--help"):
        sys.stdout.write(render_root_help(style=Style.for_ctx(ctx)))
        return EXIT_OK
    target = rem[0]
    if target in LEGACY_ONLY_COMMANDS:
        from kore import cli as cli_mod  # noqa: PLC0415

        try:
            if target == "down":
                return cli_mod._down(["--help"])
            if target == "doctor":
                return cli_mod._doctor(["--help"])
            if target == "upgrade":
                return cli_mod._upgrade(["--help"])
            if target == "mcp":
                return cli_mod._mcp_help()
            if target == "ops":
                return cli_mod._run(cli_mod._SCRIPTS["ops"], ["--help"])
        except SystemExit as exc:
            return int(exc.code) if isinstance(exc.code, int) else EXIT_OK
    handler = COMMAND_HANDLERS.get(target)
    if handler is None:
        raise UsageError(f"unknown command {target!r}")
    try:
        return handler(["--help"], ctx)
    except SystemExit as exc:
        return int(exc.code) if isinstance(exc.code, int) else EXIT_OK


def _cmd_keymap_proxy(argv: Sequence[str], ctx: CliContext) -> int:
    fn = getattr(cluster, "cmd_keymap", None)
    if fn is None:
        raise UsageError("keymap command is not available")
    return fn(argv, ctx)


# Visible command groups for `kore --help`
HELP_GROUPS: tuple[tuple[str, tuple[tuple[str, str], ...]], ...] = (
    (
        "Common Commands",
        (
            ("new", "Create a new session with a terminal block"),
            ("ls, list", "List sessions across local or cluster hosts"),
            ("run", "Run a command in a new block (--split, --wait, --provider)"),
            ("split", "Split a block (pane) beside the current/target block (defaults right)"),
            ("send", "Send exact literal bytes to a terminal (--submit, --raw)"),
            ("send-key", "Send structured key chords (enter, ctrl+c, shift+tab, [KeyQ])"),
            ("capture", "Capture terminal viewport & scrollback (--format, --trim, --unwrap)"),
            ("kill", "Atomically resolve & kill session(s) (--undoable [SECS])"),
            ("open", "Open URLs (auto-tunneling localhost) or local files on client"),
            ("cp", "Atomic file & recursive (-r) directory copy across hosts"),
            ("forward, fwd", "Manage -L/-R port forwards, auto-port open, and SSH agent"),
            ("do", "Execute a server, live browser client, or block action"),
            ("adopt", "Bring unmanaged tmux sessions under Kore management"),
        ),
    ),
    (
        "Layout Commands",
        (
            ("focus", "Focus a block, 1-based window, or direction (left|right|up|down|next|prev)"),
            ("zoom", "Toggle or set (--on|--off) zoom on a block"),
            ("move", "Move a block beside an anchor (right|left|above|below) without restarting"),
            ("swap", "Atomically swap two blocks in place"),
            ("resize", "Resize split ratio (--ratio/--delta/dir/--balance) or PTY (--cols/--rows)"),
        ),
    ),
    (
        "Resource Commands",
        (
            ("session", "Manage sessions (new|ls|inspect|rename|move|kill|undo-close)"),
            ("window", "Manage windows (tabs) (new|ls|inspect|focus|move|rename|close)"),
            ("block", "Manage blocks (panes) (new|ls|inspect|focus|types|call|stream|rename|close)"),
            ("client", "List/inspect connected clients (ls|inspect) or join as worker (--server)"),
        ),
    ),
    (
        "Automation & Introspection",
        (
            ("events", "Stream live unbuffered NDJSON events over WS (--follow, --types)"),
            ("wait", "Wait for child exit (exit code pass-through) or --state idle|done|blocked"),
            ("api", "Self-describing API client (list|describe|call with JSON/@file/-)"),
            ("actions", "List server actions, block methods, and client actions"),
            ("prompt", "Cross-client Human-in-the-Loop modal (input|pick|confirm)"),
        ),
    ),
    (
        "Cluster, Host & Server",
        (
            ("whoami", "Verify live terminal identity, server metadata & cluster hosts"),
            ("status", "Local daemon status, or multi-host fleet & GPU dashboard (--cluster --gpu)"),
            ("daemon", "Manage local PtyDaemon (status|reload|restart|stop)"),
            ("hosts", "Manage cluster & remote hosts (list|add|edit|remove|check|pause|resume)"),
            ("node", "Manage remote worker hosts (add|join|pause|resume|upgrade|restart)"),
            ("server", "Manage local Kore server (start|status|stop|restart|logs|install|uninstall)"),
            ("config", "Read, update, validate, or reload config (get|set|check|reload)"),
            ("keymap", "Show default and effective keybindings (--category, --json)"),
            ("down", "Stop local Kore server and worker client"),
            ("doctor", "Run environment, tmux, skill, and terminfo preflight checks"),
            ("upgrade", "Upgrade Kore in place to the latest or pinned release"),
            ("mcp", "Run the MCP-over-stdio server (kore-bridge.py)"),
            ("ops", "Run the koreops engine CLI (koreops.py)"),
        ),
    ),
    (
        "Agent Enablement & Tools",
        (
            ("skill", "Manage dynamic v2 agent skills & hooks (show|status|install|uninstall)"),
            ("hook", "Run or install coding-agent hooks (session-start|activity|install)"),
            ("terminfo", "Manage xterm-kore terminfo & OpenSSH guard (status|setup|remove|show|host)"),
            ("completion", "Generate shell completions (bash|zsh|fish)"),
            ("version", "Print Kore version, protocol version, and API revision"),
            ("help", "Show help for Kore or a specific command"),
        ),
    ),
)


COMMAND_HANDLERS: dict[str, CommandHandler] = {
    # Common
    "new": common.cmd_new,
    "ls": common.cmd_ls,
    "list": common.cmd_ls,
    "run": common.cmd_run,
    "split": common.cmd_split,
    "send": common.cmd_send,
    "send-key": common.cmd_send_key,
    "capture": common.cmd_capture,
    "kill": common.cmd_kill,
    "open": common.cmd_open,
    "cp": common.cmd_cp,
    "forward": common.cmd_forward,
    "fwd": common.cmd_forward,
    "do": common.cmd_do,
    "adopt": common.cmd_adopt,
    # Layout
    "focus": layout.cmd_focus,
    "zoom": layout.cmd_zoom,
    "move": layout.cmd_move,
    "swap": layout.cmd_swap,
    "resize": layout.cmd_resize,
    # Resources
    "session": resources.cmd_session,
    "window": resources.cmd_window,
    "block": resources.cmd_block,
    "client": resources.cmd_client,
    # Automation
    "events": automation.cmd_events,
    "wait": automation.cmd_wait,
    "api": automation.cmd_api,
    "actions": automation.cmd_actions,
    "prompt": automation.cmd_prompt,
    # Cluster & Server
    "whoami": cluster.cmd_whoami,
    "status": cluster.cmd_status,
    "daemon": cluster.cmd_daemon,
    "hosts": cluster.cmd_hosts,
    "node": cluster.cmd_node,
    "server": cluster.cmd_server,
    "config": cluster.cmd_config,
    "keymap": getattr(cluster, "cmd_keymap", _cmd_keymap_proxy),
    "terminfo": cluster.cmd_terminfo,
    # Agent Enablement & Internal
    "skill": internal.cmd_skill,
    "hook": internal.cmd_hook,
    "completion": internal.cmd_completion,
    "__internal": internal.cmd_internal,
    "version": _cmd_version,
    "help": _cmd_help,
}

# Legacy top-level commands dispatched directly by cli.py
LEGACY_ONLY_COMMANDS: frozenset[str] = frozenset({"down", "upgrade", "doctor", "mcp", "ops"})

ALL_COMMANDS: frozenset[str] = frozenset(COMMAND_HANDLERS.keys()) | LEGACY_ONLY_COMMANDS


_GLOBAL_HELP_FLAGS: tuple[tuple[str, str], ...] = (
    ("-S, --host TARGET", "Target cluster host label/IP or server URL; clears inherited context"),
    ("-s, --session TARGET", "Target session by ID, name, or suffix"),
    ("-b, --block TARGET", "Target block (pane); defaults to $KORE_BLOCK"),
    ("-w, --window TARGET", "Target window (tab) by ID, 1-based index, or label"),
    ("-C, --client TARGET", "Target connected browser or CLI client"),
    ("--json", "Machine-readable JSON output (compact when piped)"),
    ("-q, --quiet", "Print IDs only, one per line"),
    ("--short, --no-short", "Truncate (default) or show full immutable IDs"),
    ("--timeout DUR", "RPC timeout (e.g. 10s, 2m; default 15s)"),
    ("--color WHEN", "Color output: auto | always | never (respects NO_COLOR)"),
    ("-v, --verbose", "Diagnostic traces on stderr (repeatable)"),
    ("-V, --version", "Show version and exit"),
    ("-h, --help", "Show this help message"),
)

_CLUSTER_IDENTITY_FLAGS: tuple[tuple[str, str], ...] = (
    ("--agents-file PATH", "Agent registry path (node_ip -> url)"),
    ("--agent-token TOK", "Server<->client agent shared secret"),
    ("--prefix PREFIX", "Tmux session name prefix (default: kore-)"),
    ("--node-ip IP", "Override this node's advertised IP"),
)


def render_root_help(version: str = "", *, style: Style | None = None) -> str:
    if not version:
        try:
            from kore import __version__ as version  # noqa: PLC0415
        except Exception:
            version = "?"
    st = Style(enabled=False) if style is None else style
    lines = [
        f"kore {version} — Multiplexer for All Work (multi-node terminals, live workbench & AI agents)",
        "",
        st.bold("Usage:"),
        "  kore [flags] <command> [args...]",
        "  kore                       Start local server (same as `kore server`)",
        "",
    ]
    for group_name, entries in HELP_GROUPS:
        lines.append(st.bold(f"{group_name}:"))
        for name, desc in entries:
            lines.append(f"  {pad_right(st.cyan(name), 16)} {desc}")
        lines.append("")
    lines.append(st.bold("Global Flags:"))
    for flag_spec, desc in _GLOBAL_HELP_FLAGS:
        lines.append(f"  {pad_right(st.cyan(flag_spec), 22)} {desc}")
    lines.append("")
    lines.append(st.bold("Cluster Identity Flags:"))
    for flag_spec, desc in _CLUSTER_IDENTITY_FLAGS:
        lines.append(f"  {pad_right(st.cyan(flag_spec), 22)} {desc}")
    lines.append("")
    lines.append(st.dim("Exit Codes: 0=ok  1=error  2=usage  3=not-found  4=unreachable/auth"))
    lines.append(st.dim("Run `kore <command> --help` for command-specific flags and examples."))
    return "\n".join(lines) + "\n"


_GROUP_COMMANDS: frozenset[str] = frozenset({
    "session", "window", "block", "forward", "fwd",
    "hosts", "node", "server", "config", "daemon", "terminfo",
    "skill", "hook", "__internal",
})


def _prepare_send_argv(rest: Sequence[str], ctx: CliContext) -> tuple[list[str], CliContext]:
    """Keep literal `-q` passed to `kore send` from being stolen as `--quiet`."""
    if "--" in rest or "-q" not in rest:
        return list(rest), ctx
    new_opts, cleaned = extract_global_flags(rest, base=ctx.opts, skip_flags=frozenset({"-q"}))
    if new_opts != ctx.opts:
        ctx = CliContext(new_opts, env=ctx.env)
    out: list[str] = []
    i = 0
    saw_literal_q = False
    while i < len(cleaned):
        tok = cleaned[i]
        if tok == "--node" and i + 1 < len(cleaned):
            out.extend([tok, cleaned[i + 1]])
            i += 2
            continue
        if tok == "-q" and not saw_literal_q:
            saw_literal_q = True
            out.extend(["--", tok])
            i += 1
            out.extend(cleaned[i:])
            break
        out.append(tok)
        i += 1
    return out, ctx


def dispatch_command(command: str, rest: Sequence[str], ctx: CliContext) -> int:
    handler = COMMAND_HANDLERS.get(command)
    if handler is None:
        raise UsageError(f"unknown command: {command!r}")

    if command in _GROUP_COMMANDS or (
        command == "client"
        and not any(
            a == "--server" or a.startswith("--server=") or a == "--token" or a.startswith("--token=")
            for a in rest
        )
    ):
        new_opts, rem = extract_global_flags(rest, base=ctx.opts, stop_at_positional=True)
        if new_opts != ctx.opts:
            ctx = CliContext(new_opts, env=ctx.env)
        rest = rem
    elif command == "send":
        rest, ctx = _prepare_send_argv(rest, ctx)

    return handler(rest, ctx)
