"""Live tmux pane inspector for terminal-backed Chat View (pure stdlib).

Aligned with battle-tested patterns from `claude-code-control-room/server/chat.py`:
- Detects whether Claude/AGY/Codex is actually running in the foreground or exited to shell.
- Detects live working spinner (`· Swirling… (2m 33s · ↓ 10.4k tokens)`).
- Detects unsent text sitting in Claude's `❯` input box (ignoring dimmed suggestions),
  distinguishing Esc-returned / unsubmitted input from an active turn.
- Detects live permission / AskUserQuestion / first-run setup menus on screen so Chat View
  can render interactive option buttons and send exact keys back to tmux.
- Extracts Claude's footer context % and permission mode (`bypass` / `auto` / `plan` / `accept-edits`).
"""
from __future__ import annotations

import re
import subprocess
import time
from typing import Any

_SGR_RE = re.compile(r"\x1b\[[0-9;:?]*[A-Za-z]")
_SGR_COLOR_RE = re.compile(r"\x1b\[[0-9;:]*m")
_RULE_RE = re.compile(r"^[─━]{16,}\s*$")
_ART_RE = re.compile(r"[░▒▓█▄▀▐▌▛▜▝▘▗▖]")
_SPIN_RE = re.compile(r"^\s*[·✢✳✶✻✽*⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏]\s+([A-Z][^…]{1,48}…)\s*(?:\((.*)\))?\s*$")
_RE_WATCH = re.compile(
    r"❯\s*1\.|No, and tell Claude what to do|Do you want to proceed\?|Do you trust the files"
)
_OPT_RE = re.compile(r"^\s*(?:❯\s*)?(\d)\.\s+(.+?)\s*$")
_CURSOR_RE = re.compile(r"^(\s*)❯[\s\u00a0]+(?:(\d)\.\s+)?(.+?)\s*$")
_CTX_RE = re.compile(r"(?:^|·|\s)(\d{1,3})%(?:\s|·|$)")
_SHELL_RE = re.compile(r"^-?(bash|zsh|sh|fish|dash)$")

ALLOWED_TMUX_KEYS = frozenset({
    "1", "2", "3", "4", "5", "6", "7", "8", "9",
    "Escape", "Enter", "Up", "Down", "Left", "Right", "Tab", "BTab", "C-c",
})

TMUX_SEMANTIC_DECISION_KEYS: dict[str, str] = {
    "accept": "1",
    "acceptForSession": "2",
    "acceptAlways": "2",
    "decline": "Escape",
    "cancel": "Escape",
    "allow": "1",
    "approve": "1",
    "allow_once": "1",
    "allow_always": "2",
    "deny": "Escape",
    "reject": "Escape",
    "reject_once": "Escape",
    "reject_always": "Escape",
}


def _tmux_run(args: list[str], timeout: float = 5.0) -> subprocess.CompletedProcess[str] | None:
    try:
        return subprocess.run(["tmux", *args], capture_output=True, text=True, timeout=timeout)
    except Exception:  # noqa: BLE001
        return None


def _strip_ansi(text: str) -> str:
    return _SGR_RE.sub("", text)


def parse_spinner(plain_cap: str) -> dict[str, str] | None:
    """Detect Claude Code's animated working line near the bottom of the pane."""
    lines = [x for x in plain_cap.splitlines() if x.strip()][-16:]
    for ln in reversed(lines):
        m = _SPIN_RE.match(ln)
        if m:
            verb = m.group(1).strip()
            # "✻ Baked for 4m 18s · done ..." has no ellipsis and won't match _SPIN_RE,
            # but guard against completed summaries just in case.
            if "done" in verb.lower():
                continue
            return {"verb": verb, "meta": (m.group(2) or "").strip()[:120]}
    return None


def parse_draft(ansi_cap: str) -> str | None:
    """Extract unsent text inside Claude's `❯` prompt box.

    Returns:
        - `None` if no `❯` input box is visible on screen (e.g. inside a modal/setup/other UI)
        - `""` if the input box is visible and empty (or only holds a dimmed placeholder)
        - non-empty `str` if unsent text sits in the input box (e.g. typed in Term or returned by Esc)
    """
    if not ansi_cap:
        return None
    raw = ansi_cap.splitlines()
    plain = [_SGR_COLOR_RE.sub("", l) for l in raw]
    boxes = [
        i for i in range(1, len(plain))
        if _RULE_RE.match(plain[i - 1]) and re.match(r"^❯[\s\u00a0]", plain[i])
    ]
    if not boxes:
        return None
    i = boxes[-1]
    # Dimmed / gray placeholder text (SGR 2, 90, 38;5;23x/24x/8) is NOT user input.
    m = re.match(r"^(?:\x1b\[[0-9;:]*m)*❯[\s\u00a0]*((?:\x1b\[[0-9;:]*m)*)", raw[i])
    if m and re.search(r"\[(?:2|90|38;5;(?:2[3-4]\d|8))m", m.group(1)):
        return ""
    out = [plain[i][2:].rstrip()]
    for ln in plain[i + 1:]:
        if _RULE_RE.match(ln):
            break
        out.append(ln[2:].rstrip())
    return "\n".join(out).strip()


def _parse_menu(lines: list[str]) -> tuple[list[dict[str, str]], int, int] | None:
    ci = next((i for i in range(len(lines) - 1, -1, -1) if _CURSOR_RE.match(lines[i])), None)
    if ci is None:
        return None
    cm = _CURSOR_RE.match(lines[ci])
    assert cm is not None
    numbered = bool(cm.group(2))
    col = len(cm.group(1)) + 2

    def is_item(ln: str) -> bool:
        if numbered:
            return bool(_OPT_RE.match(ln))
        return bool(
            _CURSOR_RE.match(ln)
            or (len(ln) - len(ln.lstrip()) == col and not re.match(r"^\s*(Esc|Enter|Tab|Press)\b", ln))
        )

    a = ci
    while a > 0 and is_item(lines[a - 1]):
        a -= 1
    b = ci
    while b + 1 < len(lines) and is_item(lines[b + 1]):
        b += 1
    opts: list[dict[str, str]] = []
    for ln in lines[a:b + 1]:
        m = _CURSOR_RE.match(ln) or _OPT_RE.match(ln)
        if m and m.re is _CURSOR_RE:
            label = m.group(3)
        elif m:
            label = m.group(2)
        else:
            label = ln.strip()
        label = label.replace("✔", "").strip()[:120]
        opts.append({"n": str(len(opts) + 1), "label": label})
    return (opts, ci - a, a) if len(opts) >= 2 else None


def parse_prompt_screen(plain_cap: str) -> dict[str, Any] | None:
    """Detect a live permission box or AskUserQuestion numbered menu on screen."""
    if not plain_cap:
        return None
    lines = [l.replace("│", " ").rstrip() for l in plain_cap.splitlines() if l.strip()]
    if not lines:
        return None
    if not _RE_WATCH.search("\n".join(lines[-16:])):
        return None
    first = next(
        (i for i in range(len(lines) - 1, -1, -1)
         if (m := _OPT_RE.match(lines[i])) and m.group(1) == "1"),
        None,
    )
    if first is None:
        return None
    opts: list[dict[str, str]] = []
    for ln in lines[first:]:
        m = _OPT_RE.match(ln)
        if m:
            opts.append({"n": m.group(1), "label": m.group(2).strip()})
        elif opts and ln.startswith("   ") and not re.match(r"^\s*(Esc to|Enter to|Tab to)", ln):
            opts[-1]["label"] += " " + ln.strip()
        else:
            break
    if not opts:
        return None
    qi = first - 1
    q = lines[qi].strip() if qi >= 0 and lines[qi].strip().endswith(("?", ":", "？", "：")) else ""
    top = qi if q else first
    rule = next(
        (i for i in range(top - 1, -1, -1) if re.match(r"^\s*[─━-]{8,}\s*$", lines[i])),
        max(0, top - 14),
    )
    detail: list[str] = []
    tip = False
    for ln in lines[rule + 1:top]:
        if _ART_RE.search(ln):
            continue
        if ln.strip().startswith("Tip:"):
            tip = True
            continue
        if tip and ln.startswith(" ") and not ln.startswith("   "):
            continue
        tip = False
        detail.append(ln)
    for o in opts:
        o["label"] = o["label"][:120]
    return {"question": q[:200], "opts": opts[:9], "detail": "\n".join(detail)[:1500]}


def parse_footer_meta(plain_cap: str) -> tuple[str, int | None]:
    """Extract Claude permission mode and context percentage from the bottom status footer."""
    tail = "\n".join(plain_cap.splitlines()[-10:])
    mode = ""
    if "bypass permissions" in tail:
        mode = "bypass"
    elif "auto mode on" in tail:
        mode = "auto"
    elif "accept edits on" in tail:
        mode = "accept-edits"
    elif "plan mode on" in tail:
        mode = "plan"
    elif re.search(r"manual mode on|\? for shortcuts|esc to interrupt", tail):
        mode = "normal"

    ctx_pct: int | None = None
    # Only extract Claude's bottom status bar % when it's actually Claude's footer
    # (never grab stray percentages like pytest `[100%]` or progress bars from AGY output).
    for ln in reversed(tail.splitlines()):
        low = ln.lower()
        if "context" in low or (
            any(ch in ln for ch in ("━", "█", "▓"))
            and "│" not in ln
            and not re.search(r"\[\s*\d{1,3}%\s*\]", ln)
        ):
            m = _CTX_RE.search(ln)
            if m:
                val = int(m.group(1))
                if 0 <= val <= 100:
                    ctx_pct = val
                    break
    return mode, ctx_pct


def inspect_tmux_pane(session: str, pane_id: str = "", hook_state: str = "idle") -> dict[str, Any]:
    """Inspect a live local tmux pane to reconcile real status, spinner, draft, and prompts."""
    tgt = pane_id if (pane_id and re.match(r"^%[0-9]{1,8}$", pane_id)) else f"={session}:"
    rc_cmd = _tmux_run(["display-message", "-p", "-t", tgt, "#{pane_current_command}"], timeout=3.0)
    cmd = rc_cmd.stdout.strip() if rc_cmd and rc_cmd.returncode == 0 else ""
    if not cmd:
        return {
            "live": False,
            "cmd": "",
            "away": None,
            "status": hook_state or "idle",
            "spinner": None,
            "terminal_draft": "",
            "prompt_screen": None,
            "permission_mode": "",
            "context_pct": None,
        }

    if _SHELL_RE.match(cmd):
        return {
            "live": True,
            "cmd": cmd,
            "away": {"cmd": cmd, "shell": True},
            "status": "idle",
            "spinner": None,
            "terminal_draft": "",
            "prompt_screen": None,
            "permission_mode": "",
            "context_pct": None,
        }

    rc_cap = _tmux_run(["capture-pane", "-p", "-e", "-t", tgt, "-S", "-60"], timeout=4.0)
    ansi_cap = rc_cap.stdout if rc_cap and rc_cap.returncode == 0 else ""
    plain_cap = _strip_ansi(ansi_cap)

    spin = parse_spinner(plain_cap)
    scr = parse_prompt_screen(plain_cap)
    dr = parse_draft(ansi_cap)
    mode, ctx_pct = parse_footer_meta(plain_cap)

    # Reconcile true status: live screen evidence overrides stale hooks!
    # In particular, if a user pressed Esc on a queued/started prompt, Claude's hook
    # can remain stuck on `UserPromptSubmit -> busy` even though the `❯` prompt box is
    # back on screen with no spinner.
    if scr is not None:
        status = "waiting"
    elif spin is not None:
        status = "busy"
    elif dr is not None:
        # Prompt box is visibly waiting for input and no spinner is active -> truly idle!
        status = "idle"
    elif "esc to interrupt" in plain_cap.splitlines()[-6:] if plain_cap else False:
        status = "busy"
    else:
        status = hook_state if hook_state in ("busy", "waiting", "idle") else "idle"

    return {
        "live": True,
        "cmd": cmd,
        "away": None,
        "status": status,
        "spinner": spin,
        "terminal_draft": dr or "",
        "prompt_screen": scr,
        "permission_mode": mode,
        "context_pct": ctx_pct,
    }


def exit_copy_mode_if_needed(tgt: str) -> None:
    """Exit tmux copy-mode before sending chat input so scrolled-up panes don't swallow text."""
    r = _tmux_run(["display-message", "-p", "-t", tgt, "#{pane_in_mode}"], timeout=3.0)
    if r and r.returncode == 0 and r.stdout.strip() == "1":
        _tmux_run(["copy-mode", "-q", "-t", tgt], timeout=3.0)


def clear_tmux_draft(session: str, pane_id: str = "") -> bool:
    """Clear unsent text from Claude's input box via Escape-Escape (only when draft is non-empty and idle)."""
    tgt = pane_id if (pane_id and re.match(r"^%[0-9]{1,8}$", pane_id)) else f"={session}:"
    exit_copy_mode_if_needed(tgt)
    info = inspect_tmux_pane(session, pane_id)
    if not info.get("terminal_draft") or info.get("spinner"):
        return False
    _tmux_run(["send-keys", "-t", tgt, "Escape"], timeout=3.0)
    time.sleep(0.25)
    _tmux_run(["send-keys", "-t", tgt, "Escape"], timeout=3.0)
    time.sleep(0.25)
    return not inspect_tmux_pane(session, pane_id).get("terminal_draft")


def send_tmux_screen_action(session: str, option_id: str, pane_id: str = "") -> dict[str, Any]:
    """Handle interactive tmux menu picks, keys, and draft send/clear actions from Chat View."""
    tgt = pane_id if (pane_id and re.match(r"^%[0-9]{1,8}$", pane_id)) else f"={session}:"
    exit_copy_mode_if_needed(tgt)
    act = (option_id or "").strip()
    if act == "send-draft":
        r = _tmux_run(["send-keys", "-t", tgt, "Enter"], timeout=3.0)
        return {"ok": bool(r and r.returncode == 0), "action": "send-draft"}
    if act == "clear-draft":
        ok = clear_tmux_draft(session, pane_id)
        return {"ok": ok, "action": "clear-draft"}
    key = TMUX_SEMANTIC_DECISION_KEYS.get(act, act)
    if key in ALLOWED_TMUX_KEYS:
        r = _tmux_run(["send-keys", "-t", tgt, key], timeout=3.0)
        return {"ok": bool(r and r.returncode == 0), "key": key, "action": act}
    return {"ok": False, "error": f"unsupported tmux screen action {act!r}"}
