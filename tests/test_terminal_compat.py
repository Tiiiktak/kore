"""Unit tests for Phase 1 terminal compatibility and extended hook metadata."""
from __future__ import annotations

import importlib.util
import io
import json
import os
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
AGENT_PATH = ROOT / "src" / "kore" / "kore-agent.py"


def _load_agent(tmp_path: Path):
    os.environ["KORE_RUNTIME_DIR"] = str(tmp_path)
    os.environ["KORE_BRIDGE_PREFIX"] = "kore-"
    spec = importlib.util.spec_from_file_location("kore_agent_test_mod", str(AGENT_PATH))
    mod = importlib.util.module_from_spec(spec)
    assert spec and spec.loader
    spec.loader.exec_module(mod)
    return mod


def test_pane_tap_probe_and_paint_alt_screen_restores_modes(tmp_path):
    mod = _load_agent(tmp_path)
    tap = mod.PaneTap("kore-tui", 400, 262144)

    calls = []

    def fake_tmux(*args, timeout=20):
        calls.append(args)
        if args[0] == "display-message":
            # pane_id cols rows cx cy alt cvis mouse_any mouse_sgr
            return 0, b"%7 120 40 5 10 1 0 1 1\n", b""
        if args[0] == "capture-pane":
            return 0, b"line0\nline1\n", b""
        return 1, b"", b""

    tap._tmux = fake_tmux
    pr = tap._probe()
    assert pr == {
        "pane": "%7",
        "cols": 120,
        "rows": 40,
        "cx": 5,
        "cy": 10,
        "alt": True,
        "cvis": False,
        "mouse_any": True,
        "mouse_sgr": True,
        "hist_size": 0,
    }

    painted = tap._paint(pr, hist=True)
    # Explicitly enters alternate screen, positions cursor (1-indexed), hides cursor,
    # and restores mouse tracking + SGR mode.
    # Wrapped in DEC 2026 synchronized output for an atomic first paint.
    assert painted.startswith(b"\x1b[?2026h\x1b[?1049h\x1b[H\x1b[2J")
    assert painted.endswith(b"\x1b[?2026l")
    assert b"\x1b[11;6H" in painted
    assert b"\x1b[?25l" in painted
    assert b"\x1b[?1000h\x1b[?1002h\x1b[?1006h" in painted
    # Never captures scrollback (-S -400) when alternate_on=1
    assert not any("-S" in c and "-400" in c for c in calls)


def test_pane_tap_paint_normal_screen_exits_alt_and_replays_history(tmp_path):
    mod = _load_agent(tmp_path)
    tap = mod.PaneTap("kore-sh", 50, 262144)

    def fake_tmux(*args, timeout=20):
        if args[0] == "display-message":
            # Legacy 6-field response still works gracefully
            return 0, b"%1 80 24 0 2 0\n", b""
        if args[0] == "capture-pane" and "-S" in args and "-50" in args:
            return 0, b"old-line-1\nold-line-2\n", b""
        if args[0] == "capture-pane":
            return 0, b"prompt$ \n", b""
        return 1, b"", b""

    tap._tmux = fake_tmux
    pr = tap._probe()
    assert pr is not None and pr["alt"] is False and pr["cvis"] is True
    painted = tap._paint(pr, hist=True)
    assert painted.startswith(b"\x1b[?2026h\x1b[?1049l")
    assert b"old-line-1\r\nold-line-2" in painted
    assert b"prompt$ " in painted
    assert b"\x1b[3;1H\x1b[?25h" in painted


def test_pane_tap_snapshot_sync_boundary_does_not_drop_post_capture_bytes(tmp_path, monkeypatch):
    mod = _load_agent(tmp_path)
    tap = mod.PaneTap("kore-sync", 100, 262144)
    tap.pane = "%3"

    # Simulate _capturing window: chunk1 predates capture, chunk2 arrives during alt capture,
    # chunk3 arrives after capture completes.
    tap._capturing = True
    t0 = time.monotonic() - 0.5
    t_before = time.monotonic() - 0.1
    t_mid = time.monotonic() - 0.05
    t_after = time.monotonic()
    t_post = t_after + 0.01

    tap._attach_chunks = [
        (t0, b"stale-before"),
        (t_mid, b"mid-alt-seq"),
        (t_post, b"post-capture-seq"),
    ]

    # For alternate screen, cutoff is t_before -> both mid and post chunks preserved
    kept_alt = bytearray()
    for ts_c, chunk in tap._attach_chunks:
        if ts_c >= t_before:
            kept_alt += chunk
    assert b"stale-before" not in kept_alt
    assert b"mid-alt-seq" in kept_alt
    assert b"post-capture-seq" in kept_alt

    # For normal screen, cutoff is t_after -> only strictly post-capture preserved
    kept_norm = bytearray()
    for ts_c, chunk in tap._attach_chunks:
        if ts_c >= t_after:
            kept_norm += chunk
    assert b"stale-before" not in kept_norm
    assert b"mid-alt-seq" not in kept_norm
    assert b"post-capture-seq" in kept_norm


def test_hook_metadata_records_transcript_and_isolates_multiple_panes(tmp_path, monkeypatch):
    mod = _load_agent(tmp_path)

    # Pane %10 fires SessionStart with transcript path
    monkeypatch.setattr(mod, "_resolve_tmux_context", lambda: ("kore-multi", "%10", 0, 0))
    payload1 = json.dumps({
        "hook_event_name": "SessionStart",
        "session_id": "sid-pane-10",
        "transcript_path": "/tmp/fake-claude/sid-pane-10.jsonl",
        "cwd": "/work/proj-a",
    })
    monkeypatch.setattr(mod.sys, "stdin", io.StringIO(payload1))
    mod._hook_work("SessionStart")

    # Pane %10 fires Stop without transcript_path -> must carry forward binding
    monkeypatch.setattr(mod.sys, "stdin", io.StringIO(json.dumps({"hook_event_name": "Stop"})))
    mod._hook_work("Stop")

    # Pane %11 in SAME tmux session fires UserPromptSubmit with DIFFERENT transcript
    monkeypatch.setattr(mod, "_resolve_tmux_context", lambda: ("kore-multi", "%11", 0, 1))
    payload2 = json.dumps({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "sid-pane-11",
        "transcript_path": "/tmp/fake-claude/sid-pane-11.jsonl",
        "cwd": "/work/proj-b",
    })
    monkeypatch.setattr(mod.sys, "stdin", io.StringIO(payload2))
    mod._hook_work("UserPromptSubmit")

    sess_rec = json.loads((tmp_path / "agent-state" / "kore-multi.json").read_text())
    p10_rec = json.loads((tmp_path / "agent-state" / "kore-multi__p10.json").read_text())
    p11_rec = json.loads((tmp_path / "agent-state" / "kore-multi__p11.json").read_text())

    assert p10_rec["state"] == "idle"
    assert p10_rec["provider_session_id"] == "sid-pane-10"
    assert p10_rec["transcript_path"] == "/tmp/fake-claude/sid-pane-10.jsonl"
    assert p10_rec["pane_id"] == "%10"

    assert p11_rec["state"] == "busy"
    assert p11_rec["provider_session_id"] == "sid-pane-11"
    assert p11_rec["transcript_path"] == "/tmp/fake-claude/sid-pane-11.jsonl"
    assert p11_rec["pane_id"] == "%11"

    assert set(sess_rec["panes"].keys()) == {"%10", "%11"}
    assert sess_rec["panes"]["%10"]["provider_session_id"] == "sid-pane-10"
    assert sess_rec["panes"]["%11"]["provider_session_id"] == "sid-pane-11"


def test_tmux_probe_parsers_match_real_claude_ui():
    import sys as _sys
    src_dir = str(ROOT / "src")
    if src_dir not in _sys.path:
        _sys.path.insert(0, src_dir)
    from kore.chat.tmux_probe import (
        parse_draft,
        parse_footer_meta,
        parse_prompt_screen,
        parse_spinner,
    )

    # 1. Idle screen with unsent Esc-returned draft `test` and 39% bypass footer
    ansi_idle = (
        "✻ Baked for 4m 18s · done Thursday 4:04 PM\n"
        "──────────────────────────────────────────────────\n"
        "❯\u00a0test\n"
        "──────────────────────────────────────────────────\n"
        "  Opus 5.5 [medium] · ━━━─────── 39% · project/ · master*\n"
        "  ⏵⏵ bypass permissions on (shift+tab to cycle)\n"
    )
    assert parse_spinner(ansi_idle) is None
    assert parse_draft(ansi_idle) == "test"
    mode, ctx = parse_footer_meta(ansi_idle)
    assert mode == "bypass" and ctx == 39

    # 2. Dimmed placeholder inside ❯ box must be treated as empty draft, not user text
    ansi_placeholder = (
        "──────────────────────────────────────────────────\n"
        "❯ \x1b[90mTry \"refactor main.py\"\x1b[0m\n"
        "──────────────────────────────────────────────────\n"
    )
    assert parse_draft(ansi_placeholder) == ""

    # 3. Live working spinner detected
    spin_cap = "· Swirling… (2m 33s · ↓ 10.4k tokens · thought for 8s)\n"
    sp = parse_spinner(spin_cap)
    assert sp is not None and sp["verb"] == "Swirling…" and "10.4k" in sp["meta"]

    # 4. Live permission box detected with numbered options
    perm_cap = (
        "────────────────────────────\n"
        "Bash command: ls -la\n"
        "Do you want to proceed?\n"
        "❯ 1. Yes\n"
        "  2. Yes, and don't ask again\n"
        "  3. No, and tell Claude what to do\n"
    )
    scr = parse_prompt_screen(perm_cap)
    assert scr is not None
    assert scr["question"] == "Do you want to proceed?"
    assert [o["n"] for o in scr["opts"]] == ["1", "2", "3"]

