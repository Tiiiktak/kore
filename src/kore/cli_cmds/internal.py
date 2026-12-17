"""Agent enablement, hooks, shell completions, and hidden `__internal` commands.

Commands:
- `skill`:      show | status | install, setup | uninstall, remove
- `hook`:       session-start | activity | install
- `completion`: bash | zsh | fish
- `__internal`: session-start | skill | hook | shell-init

Delegates to `kore.agent_integration` (with a safe inline fallback if not yet merged).
100% Python stdlib only. Never imports `kore.workbench.server`.
"""
from __future__ import annotations

import argparse
import os
import shutil
import sys
from typing import Any, Sequence

from kore.cli_runtime import (
    EXIT_ERR,
    EXIT_OK,
    CliContext,
    Style,
    UsageError,
    compact_path,
    emit_json,
    emit_table,
    extract_global_flags,
)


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


def _load_agent_integration() -> Any:
    try:
        from kore import agent_integration  # noqa: PLC0415
        return agent_integration
    except ImportError:
        return None


def _parse_optional_bool_flag(argv: Sequence[str], flag_name: str) -> tuple[bool | None, list[str]]:
    """Parse `--session-naming` / `--session-naming=false` / `--feature-session-naming=false`."""
    val: bool | None = None
    out: list[str] = []
    for tok in argv:
        if tok == flag_name:
            val = True
        elif tok.startswith(flag_name + "="):
            raw = tok.split("=", 1)[1].strip().lower()
            if raw in ("1", "true", "yes", "on"):
                val = True
            elif raw in ("0", "false", "no", "off"):
                val = False
            else:
                raise UsageError(f"invalid boolean value for {flag_name}: {raw!r}")
        else:
            out.append(tok)
    return val, out


# ----------------------------------------------------------------- fallback helpers (used only if agent_integration absent)


def _fallback_skill_guide(session_naming: bool = True) -> str:
    extra = (
        "\n## Session Naming\nName the session on the first request that identifies the work: "
        "`kore session rename <short-kebab-label>`.\n"
        if session_naming
        else ""
    )
    return (
        "# Kore Agent Skill\n\n"
        "Use `kore whoami --json` to verify your terminal IDs (`session_id`, `window_id`, `block_id`, cluster nodes).\n"
        "Common commands: `kore new`, `kore ls`, `kore run --wait`, `kore split`, `kore send`, `kore send-key`, "
        "`kore capture --trim`, `kore kill --undoable`, `kore open`, `kore cp -r`, `kore forward`, `kore do`.\n"
        "Layout: `kore focus`, `kore zoom`, `kore move`, `kore swap`, `kore resize`.\n"
        "Multi-host: `kore hosts`, `kore status --cluster --gpu`, `kore -S HOST <cmd>`.\n"
        "Automation: `kore events --follow --json`, `kore wait --state idle`, `kore api list|describe|call`, `kore prompt`.\n"
        + extra
    )


def _fallback_skill_stub(session_naming: bool = False) -> str:
    flag = "" if session_naming else " --feature-session-naming=false"
    return (
        "---\n"
        "name: kore\n"
        "description: Use the kore CLI to manage multi-host terminals, split workbench panes, run commands, "
        "inspect output, transfer files, forward ports, and monitor cluster agents and GPUs.\n"
        "metadata:\n"
        '  kore-stub: "2"\n'
        "---\n"
        '<!-- Installed by "kore skill install". Remove it with "kore skill uninstall". -->\n\n'
        f"Run `kore __internal skill{flag}` and follow the guide it prints.\n\n"
        "If that command fails, start with `kore whoami --json`, `kore --help`, and `kore api list`.\n"
    )


def _fallback_shell_init(shell: str) -> str:
    sh = shell.strip().lower()
    if sh == "bash":
        return (
            '# Kore shell integration (bash) - OSC 7 + OSC 133\n'
            'if [ "${KORE_SHELL_INTEGRATION:-1}" != "0" ] && [[ $- == *i* ]]; then\n'
            '  __kore_prompt_cmd() {\n'
            '    local ec=$?\n'
            '    printf "\\033]133;D;%s\\007\\033]7;file://%s%s\\007\\033]133;A\\007" "$ec" "${HOSTNAME:-localhost}" "$PWD"\n'
            '  }\n'
            '  PROMPT_COMMAND="__kore_prompt_cmd${PROMPT_COMMAND:+;$PROMPT_COMMAND}"\n'
            'fi\n'
        )
    if sh == "zsh":
        return (
            '# Kore shell integration (zsh) - OSC 7 + OSC 133\n'
            'if [[ "${KORE_SHELL_INTEGRATION:-1}" != "0" && -o interactive ]]; then\n'
            '  __kore_precmd() {\n'
            '    local ec=$?\n'
            '    printf "\\033]133;D;%s\\007\\033]7;file://%s%s\\007\\033]133;A\\007" "$ec" "${HOST:-localhost}" "$PWD"\n'
            '  }\n'
            '  precmd_functions+=(__kore_precmd)\n'
            'fi\n'
        )
    if sh == "fish":
        return (
            '# Kore shell integration (fish) - OSC 7 + OSC 133\n'
            'if status is-interactive; and test "$KORE_SHELL_INTEGRATION" != "0"\n'
            '  function __kore_prompt --on-event fish_prompt\n'
            '    set -l ec $status\n'
            '    printf "\\033]133;D;%s\\007\\033]7;file://%s%s\\007\\033]133;A\\007" "$ec" (hostname) "$PWD"\n'
            '  end\n'
            'end\n'
        )
    raise UsageError(f"unsupported shell: {shell!r} (expected bash, zsh, or fish)")


# ----------------------------------------------------------------- skill


def cmd_skill(argv: Sequence[str], ctx: CliContext) -> int:
    new_opts, rem = extract_global_flags(argv, base=ctx.opts, stop_at_positional=True)
    if new_opts != ctx.opts:
        ctx = CliContext(new_opts, env=ctx.env)
    if not rem or rem[0] in ("-h", "--help"):
        sys.stdout.write(
            "usage: kore skill <show|status|install|setup|uninstall|remove> [options]\n\n"
            "Subcommands:\n"
            "  show               Print the full Kore agent skill guide\n"
            "  status             Inspect installed skills & hooks across coding agents\n"
            "  install, setup     Install dynamic v2 Kore skill stub and SessionStart/activity hooks\n"
            "  uninstall, remove  Surgically remove Kore-installed skills and hooks\n"
        )
        return EXIT_OK

    sub = rem[0]
    rest = list(rem[1:])
    ai = _load_agent_integration()

    if sub == "show":
        sn_val, cleaned = _parse_optional_bool_flag(rest, "--session-naming")
        ap = _ArgParser(prog="kore skill show", description="Print the full Kore agent skill guide.")
        _, ctx = _parse_with_globals(ap, cleaned, ctx)
        session_naming = True if sn_val is None else sn_val
        text = ai.render_skill_guide(session_naming=session_naming) if ai else _fallback_skill_guide(session_naming)
        sys.stdout.write(text)
        return EXIT_OK

    if sub == "status":
        ap = _ArgParser(prog="kore skill status", description="Check Kore skill and hook status across agents.")
        ap.add_argument("--agent", dest="agents", action="append", default=[], help="filter by agent ID (repeatable)")
        ap.add_argument("--project", action="store_true", help="inspect project-local skill/hook files in cwd")
        args, ctx = _parse_with_globals(ap, rest, ctx)
        agent_list = list(args.agents) if args.agents else None
        proj = os.getcwd() if args.project else None
        if ai:
            try:
                res = ai.skill_status(agents=agent_list, project_dir=proj)
            except ValueError as exc:
                raise UsageError(str(exc)) from exc
        else:
            res = _fallback_skill_status(agent_list, proj)
        if ctx.opts.as_json:
            emit_json(res)
            return EXIT_OK
        st = Style.for_ctx(ctx)
        rows = []
        raw_agents = res.get("agents") or []
        entries = list(raw_agents.values()) if isinstance(raw_agents, dict) else list(raw_agents)
        for item in entries:
            if isinstance(item, dict):
                sk = item.get("skill") if isinstance(item.get("skill"), dict) else {}
                hk = item.get("hooks") if isinstance(item.get("hooks"), dict) else {}
                detected = bool(item.get("detected"))
                sk_state = str(sk.get("status") or item.get("skill_state") or item.get("status") or "-")
                hk_state = str(hk.get("status") or item.get("hook_state") or "-")
                sk_path = str(sk.get("path") or item.get("skill_path") or "-")
                rows.append([
                    st.cyan(item.get("id") or item.get("agent") or ""),
                    st.green("yes") if detected else st.dim("no"),
                    st.state(sk_state),
                    st.state(hk_state),
                    compact_path(sk_path, full=not ctx.opts.short),
                ])
        emit_table(["AGENT", "DETECTED", "SKILL", "HOOKS", "PATH"], rows, style=st)
        return EXIT_OK

    if sub in ("install", "setup"):
        sn_val, cleaned = _parse_optional_bool_flag(rest, "--session-naming")
        ap = _ArgParser(prog=f"kore skill {sub}", description="Install Kore skill stub & hooks for coding agents.")
        ap.add_argument("--agent", dest="agents", action="append", default=[],
                        help="target agent (claude|codex|ducx|agy|gemini|opencode|cursor|pi|all; repeatable)")
        ap.add_argument("--project", action="store_true", help="install into current repository instead of user HOME")
        ap.add_argument("--dry-run", action="store_true", help="preview changes without writing files")
        ap.add_argument("--force", action="store_true", help="overwrite foreign SKILL.md files")
        args, ctx = _parse_with_globals(ap, cleaned, ctx)

        agent_list = list(args.agents) if args.agents else None
        proj = os.getcwd() if args.project else None
        if ai:
            try:
                res = ai.skill_setup(
                    agents=agent_list,
                    project_dir=proj,
                    dry_run=bool(args.dry_run),
                    force=bool(args.force),
                    session_naming=sn_val,
                )
            except ValueError as exc:
                raise UsageError(str(exc)) from exc
        else:
            res = _fallback_skill_setup(agent_list, proj, dry_run=bool(args.dry_run), force=bool(args.force), session_naming=bool(sn_val))

        if ctx.opts.as_json:
            emit_json(res)
        else:
            raw_agents = res.get("agents") or []
            entries = list(raw_agents.values()) if isinstance(raw_agents, dict) else list(raw_agents)
            for r in entries:
                if isinstance(r, dict):
                    sk = r.get("skill") if isinstance(r.get("skill"), dict) else {}
                    hk = r.get("hooks") if isinstance(r.get("hooks"), dict) else {}
                    ag_id = str(r.get("id") or r.get("agent") or "")
                    sk_act = str(sk.get("action") or r.get("action") or ("dry-run" if args.dry_run else ("installed" if r.get("written") else "skipped")))
                    hk_act = str(hk.get("action") or "-")
                    sk_path = str(sk.get("path") or r.get("skill_path") or "")
                    sys.stdout.write(f"  {ag_id:10} skill={sk_act:14} hooks={hk_act:14} {sk_path}\n")
            for note in res.get("notes") or []:
                sys.stdout.write(f"  note: {note}\n")
        return EXIT_OK if res.get("ok", True) else EXIT_ERR

    if sub in ("uninstall", "remove"):
        ap = _ArgParser(prog=f"kore skill {sub}", description="Remove Kore-installed skills and hooks.")
        ap.add_argument("--agent", dest="agents", action="append", default=[], help="target agent (repeatable)")
        ap.add_argument("--project", action="store_true", help="remove from current repository")
        ap.add_argument("--dry-run", action="store_true", help="preview removals without deleting")
        args, ctx = _parse_with_globals(ap, rest, ctx)

        agent_list = list(args.agents) if args.agents else None
        proj = os.getcwd() if args.project else None
        if ai:
            try:
                res = ai.skill_remove(agents=agent_list, project_dir=proj, dry_run=bool(args.dry_run))
            except ValueError as exc:
                raise UsageError(str(exc)) from exc
        else:
            res = {"ok": True, "dry_run": bool(args.dry_run), "agents": {}}
        if ctx.opts.as_json:
            emit_json(res)
        else:
            raw_agents = res.get("agents") or []
            entries = list(raw_agents.values()) if isinstance(raw_agents, dict) else list(raw_agents)
            for r in entries:
                if isinstance(r, dict):
                    sk = r.get("skill") if isinstance(r.get("skill"), dict) else {}
                    hk = r.get("hooks") if isinstance(r.get("hooks"), dict) else {}
                    ag_id = str(r.get("id") or r.get("agent") or "")
                    sk_act = str(sk.get("action") or r.get("action") or "removed")
                    hk_act = str(hk.get("action") or "-")
                    sk_path = str(sk.get("path") or r.get("skill_path") or "")
                    sys.stdout.write(f"  {ag_id:10} skill={sk_act:14} hooks={hk_act:14} {sk_path}\n")
        return EXIT_OK if res.get("ok", True) else EXIT_ERR

    raise UsageError(f"unknown skill subcommand: {sub!r}")


def _fallback_skill_status(agents: list[str] | None, project_dir: str | None) -> dict[str, Any]:
    base = project_dir or os.path.expanduser("~")
    defs = {
        "claude": os.path.join(base, ".claude", "skills", "kore", "SKILL.md"),
        "codex": os.path.join(base, ".agents", "skills", "kore", "SKILL.md"),
        "opencode": os.path.join(base, ".agents", "skills", "kore", "SKILL.md"),
        "pi": os.path.join(base, ".agents", "skills", "kore", "SKILL.md"),
        "agy": os.path.join(base, ".gemini", "config", "skills", "kore", "SKILL.md"),
    }
    selected = list(defs.keys()) if (not agents or "all" in agents) else [a for a in agents if a in defs]
    out = []
    for ag in selected:
        p = defs[ag]
        state = "missing"
        if os.path.isfile(p):
            txt = open(p, encoding="utf-8", errors="replace").read()
            state = "current" if 'kore-stub: "2"' in txt else "outdated"
        out.append({"agent": ag, "detected": bool(shutil.which(ag)), "skill_state": state, "skill_path": p})
    return {"ok": True, "agents": out}


def _fallback_skill_setup(
    agents: list[str] | None,
    project_dir: str | None,
    *,
    dry_run: bool,
    force: bool,
    session_naming: bool,
) -> dict[str, Any]:
    base = project_dir or os.path.expanduser("~")
    defs = {
        "claude": os.path.join(base, ".claude", "skills", "kore", "SKILL.md"),
        "codex": os.path.join(base, ".agents", "skills", "kore", "SKILL.md"),
        "opencode": os.path.join(base, ".agents", "skills", "kore", "SKILL.md"),
        "pi": os.path.join(base, ".agents", "skills", "kore", "SKILL.md"),
        "agy": os.path.join(base, ".gemini", "config", "skills", "kore", "SKILL.md"),
    }
    selected = list(defs.keys()) if (not agents or "all" in agents) else [a for a in agents if a in defs]
    stub = _fallback_skill_stub(session_naming)
    results = []
    for ag in selected:
        p = defs[ag]
        detected = bool(shutil.which(ag) or os.path.isdir(os.path.dirname(os.path.dirname(p))))
        written = False
        if not dry_run and (agents is not None or detected):
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "w", encoding="utf-8") as fh:
                fh.write(stub)
            written = True
        results.append({
            "agent": ag,
            "detected": detected,
            "skill_path": p,
            "session_naming": session_naming,
            "written": written,
        })
    return {"ok": True, "dry_run": dry_run, "session_naming": session_naming, "agents": results}


# ----------------------------------------------------------------- hook & __internal


def _run_session_start_cmd(argv: Sequence[str], ctx: CliContext) -> int:
    sn_val, cleaned = _parse_optional_bool_flag(argv, "--feature-session-naming")
    ap = _ArgParser(prog="kore __internal session-start")
    ap.add_argument("--agent", default="")
    args, _ = _parse_with_globals(ap, cleaned, ctx)
    session_naming = True if sn_val is None else sn_val

    stdin_data = ""
    try:
        if not sys.stdin.isatty():
            stdin_data = sys.stdin.read()
    except Exception:
        pass

    ai = _load_agent_integration()
    if ai:
        rc, out = ai.run_session_start(agent=args.agent, session_naming=session_naming, stdin_data=stdin_data)
        if out:
            sys.stdout.write(out)
            sys.stdout.flush()
        return int(rc)

    # Zero-noise outside Kore fallback
    if not (os.environ.get("KORE_BLOCK") or os.environ.get("KORE_SESSION") or os.environ.get("OSC7577_TOKEN")):
        return EXIT_OK
    sys.stdout.write(
        "You're running in a Kore terminal.\n\n"
        f"```text\nKORE_SERVER={os.environ.get('KORE_SERVER_URL') or os.environ.get('KORE_SERVER', '')}\n"
        f"KORE_NODE={os.environ.get('KORE_NODE_IP') or os.environ.get('KORE_NODE', '')}\n"
        f"KORE_SESSION={os.environ.get('KORE_SESSION', '')}\n"
        f"KORE_BLOCK={os.environ.get('KORE_BLOCK', '')}\n```\n"
    )
    return EXIT_OK


def _run_activity_hook_cmd(argv: Sequence[str], ctx: CliContext) -> int:
    ap = _ArgParser(prog="kore hook activity")
    ap.add_argument("event", help="lifecycle hook event (e.g. Stop, Notification, UserPromptSubmit)")
    ap.add_argument("--agent", default="")
    args, _ = _parse_with_globals(ap, argv, ctx)
    stdin_data = ""
    try:
        if not sys.stdin.isatty():
            stdin_data = sys.stdin.read()
    except Exception:
        pass
    ai = _load_agent_integration()
    if ai:
        return int(ai.run_activity_hook(args.event, agent=args.agent, stdin_data=stdin_data))
    return EXIT_OK


def cmd_hook(argv: Sequence[str], ctx: CliContext) -> int:
    new_opts, rem = extract_global_flags(argv, base=ctx.opts, stop_at_positional=True)
    if new_opts != ctx.opts:
        ctx = CliContext(new_opts, env=ctx.env)
    if not rem or rem[0] in ("-h", "--help"):
        sys.stdout.write(
            "usage: kore hook <session-start|activity|install> [options]\n\n"
            "Subcommands:\n"
            "  session-start  Emit Kore terminal context + record activity + relay OSC 7577\n"
            "  activity       Record agent activity hook event (Stop, Notification, ...)\n"
            "  install        Install agent hooks and skill stubs\n"
        )
        return EXIT_OK

    sub = rem[0]
    rest = list(rem[1:])
    if sub == "session-start":
        return _run_session_start_cmd(rest, ctx)
    if sub == "activity":
        return _run_activity_hook_cmd(rest, ctx)
    if sub == "install":
        return cmd_skill(["install", *rest], ctx)
    raise UsageError(f"unknown hook subcommand: {sub!r}")


def cmd_internal(argv: Sequence[str], ctx: CliContext) -> int:
    new_opts, rem = extract_global_flags(argv, base=ctx.opts, stop_at_positional=True)
    if new_opts != ctx.opts:
        ctx = CliContext(new_opts, env=ctx.env)
    if not rem or rem[0] in ("-h", "--help"):
        sys.stdout.write("usage: kore __internal <session-start|skill|hook|shell-init> ...\n")
        return EXIT_OK

    sub = rem[0]
    rest = list(rem[1:])
    ai = _load_agent_integration()

    if sub == "session-start":
        return _run_session_start_cmd(rest, ctx)
    if sub == "skill":
        sn_val, cleaned = _parse_optional_bool_flag(rest, "--feature-session-naming")
        ap = _ArgParser(prog="kore __internal skill")
        _parse_with_globals(ap, cleaned, ctx)
        session_naming = True if sn_val is None else sn_val
        text = ai.render_skill_guide(session_naming=session_naming) if ai else _fallback_skill_guide(session_naming)
        sys.stdout.write(text)
        return EXIT_OK
    if sub == "hook":
        return _run_activity_hook_cmd(rest, ctx)
    if sub == "shell-init":
        ap = _ArgParser(prog="kore __internal shell-init")
        ap.add_argument("shell", choices=["bash", "zsh", "fish"])
        args, _ = _parse_with_globals(ap, rest, ctx)
        if ai and hasattr(ai, "render_shell_init"):
            sys.stdout.write(ai.render_shell_init(args.shell))
        else:
            sys.stdout.write(_fallback_shell_init(args.shell))
        return EXIT_OK
    raise UsageError(f"unknown __internal subcommand: {sub!r}")


# ----------------------------------------------------------------- completion


_TOP_LEVEL_COMPLETIONS = (
    "new ls list run split send send-key capture kill open cp forward fwd do adopt "
    "focus zoom move swap resize "
    "session window block client "
    "events wait api actions prompt "
    "whoami status hosts node server config keymap down doctor upgrade mcp ops "
    "skill hook terminfo completion version help"
)

_GLOBAL_FLAGS_COMPLETIONS = (
    "-S --host --server -s --session -b --block -w --window -C --client "
    "--json -q --quiet --short --no-short --timeout --color -v --verbose -h --help -V --version"
)


def cmd_completion(argv: Sequence[str], ctx: CliContext) -> int:
    ap = _ArgParser(prog="kore completion", description="Generate shell completion scripts (bash|zsh|fish).")
    ap.add_argument("shell", choices=["bash", "zsh", "fish"], help="target shell")
    args, _ = _parse_with_globals(ap, argv, ctx)

    if args.shell == "bash":
        sys.stdout.write(
            "# bash completion for kore\n"
            "_kore_completions() {\n"
            "  local cur prev\n"
            '  cur="${COMP_WORDS[COMP_CWORD]}"\n'
            '  prev="${COMP_WORDS[COMP_CWORD-1]}"\n'
            f'  local cmds="{_TOP_LEVEL_COMPLETIONS}"\n'
            f'  local gflags="{_GLOBAL_FLAGS_COMPLETIONS}"\n'
            '  if [[ "$cur" == -* ]]; then\n'
            '    COMPREPLY=( $(compgen -W "$gflags" -- "$cur") )\n'
            '    return 0\n'
            '  fi\n'
            '  if [[ $COMP_CWORD -eq 1 ]]; then\n'
            '    COMPREPLY=( $(compgen -W "$cmds" -- "$cur") )\n'
            '    return 0\n'
            '  fi\n'
            '  case "${COMP_WORDS[1]}" in\n'
            '    session) COMPREPLY=( $(compgen -W "new ls list inspect rename move kill undo-close" -- "$cur") ) ;;\n'
            '    window)  COMPREPLY=( $(compgen -W "new ls list inspect focus move rename close" -- "$cur") ) ;;\n'
            '    block)   COMPREPLY=( $(compgen -W "new ls list inspect focus types send send-key capture zoom move swap stream call rename close" -- "$cur") ) ;;\n'
            '    client)  COMPREPLY=( $(compgen -W "ls list inspect --server --token --foreground" -- "$cur") ) ;;\n'
            '    forward|fwd) COMPREPLY=( $(compgen -W "new open share ssh-agent ls list close" -- "$cur") ) ;;\n'
            '    hosts)   COMPREPLY=( $(compgen -W "list add edit remove check pause resume" -- "$cur") ) ;;\n'
            '    node)    COMPREPLY=( $(compgen -W "add join pause suspend resume upgrade restart" -- "$cur") ) ;;\n'
            '    server)  COMPREPLY=( $(compgen -W "start status stop restart logs install uninstall" -- "$cur") ) ;;\n'
            '    config)  COMPREPLY=( $(compgen -W "get set check reload" -- "$cur") ) ;;\n'
            '    keymap)  COMPREPLY=( $(compgen -W "--category --platform --json" -- "$cur") ) ;;\n'
            '    terminfo) COMPREPLY=( $(compgen -W "status setup remove show host" -- "$cur") ) ;;\n'
            '    skill)   COMPREPLY=( $(compgen -W "show status install setup uninstall remove" -- "$cur") ) ;;\n'
            '    hook)    COMPREPLY=( $(compgen -W "session-start activity install" -- "$cur") ) ;;\n'
            '    api)     COMPREPLY=( $(compgen -W "list ls describe call" -- "$cur") ) ;;\n'
            '    prompt)  COMPREPLY=( $(compgen -W "input pick confirm" -- "$cur") ) ;;\n'
            '    completion) COMPREPLY=( $(compgen -W "bash zsh fish" -- "$cur") ) ;;\n'
            '  esac\n'
            "}\n"
            "complete -F _kore_completions kore\n"
        )
        return EXIT_OK

    if args.shell == "zsh":
        sys.stdout.write(
            "#compdef kore\n"
            "_kore() {\n"
            "  local -a commands\n"
            "  commands=(\n"
            "    'new:Create a new session/workspace'\n"
            "    'ls:List sessions'\n"
            "    'run:Run a command in a new block'\n"
            "    'split:Split a pane with a shell or command'\n"
            "    'send:Send literal bytes to a terminal'\n"
            "    'send-key:Send structured key chords'\n"
            "    'capture:Capture terminal output'\n"
            "    'kill:Kill one or more sessions'\n"
            "    'open:Open URL or file on client'\n"
            "    'cp:Copy files/directories across nodes'\n"
            "    'forward:Manage port and SSH agent forwards'\n"
            "    'do:Execute a server, client, or block action'\n"
            "    'adopt:Adopt unmanaged tmux sessions'\n"
            "    'focus:Focus a pane, window, or direction'\n"
            "    'zoom:Toggle or set pane zoom'\n"
            "    'move:Move a pane beside an anchor'\n"
            "    'swap:Swap two panes'\n"
            "    'resize:Resize a pane split or PTY'\n"
            "    'session:Manage sessions'\n"
            "    'window:Manage windows/workspaces'\n"
            "    'block:Manage blocks/panes'\n"
            "    'client:List clients or join as worker node'\n"
            "    'events:Stream live NDJSON events'\n"
            "    'wait:Wait for exit or agent state'\n"
            "    'api:Self-describing API client'\n"
            "    'actions:List server/client/block actions'\n"
            "    'prompt:Show cross-client modal prompt'\n"
            "    'whoami:Verify live terminal identity'\n"
            "    'status:Local or cluster fleet/GPU status'\n"
            "    'hosts:Manage cluster and remote hosts'\n"
            "    'node:Manage remote worker nodes'\n"
            "    'server:Manage local kore server daemon'\n"
            "    'config:Read, set, check, or reload config'\n"
            "    'keymap:Show default and effective keybindings'\n"
            "    'terminfo:Manage xterm-kore terminfo and SSH guard'\n"
            "    'skill:Install or inspect coding-agent skills'\n"
            "    'hook:Run or install agent hooks'\n"
            "    'completion:Generate shell completions'\n"
            "    'doctor:Run environment preflight checks'\n"
            "    'down:Stop local kore server and client'\n"
            "    'upgrade:Upgrade kore in place'\n"
            "    'mcp:Run MCP stdio server'\n"
            "    'ops:Run koreops engine CLI'\n"
            "  )\n"
            "  _describe -t commands 'kore command' commands\n"
            "}\n"
            "compdef _kore kore\n"
        )
        return EXIT_OK

    # fish
    sys.stdout.write("# fish completion for kore\n")
    for cmd_name in _TOP_LEVEL_COMPLETIONS.split():
        sys.stdout.write(f"complete -c kore -n '__fish_use_subcommand' -a '{cmd_name}'\n")
    for flag in ("host", "session", "block", "window", "client", "json", "quiet", "short", "no-short", "timeout", "color", "verbose"):
        sys.stdout.write(f"complete -c kore -l '{flag}'\n")
    return EXIT_OK
