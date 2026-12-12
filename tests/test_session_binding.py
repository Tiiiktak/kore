"""Unit tests for Kore's deterministic 3-tier terminal-to-chat session binding."""
from __future__ import annotations

import json
import os
import sys
import time
from pathlib import Path

import pytest

SRC_DIR = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src")
if SRC_DIR not in sys.path:
    sys.path.insert(0, SRC_DIR)

from kore.chat.binding import (
    PaneProcessSnapshot,
    SessionBinding,
    _is_agy_subagent_transcript,
    collect_descendant_processes,
    detect_live_agy_conversation,
    detect_live_codex_transcript,
    find_claude_transcript_for_session_id,
    is_noninteractive_claude_argv,
    is_subagent_transcript_path,
    read_claude_pid_session,
    resolve_pane_binding,
)
from kore.chat.registry import resolve_session
from kore.chat.subagents import (
    list_session_subagents,
    resolve_subagent_transcript,
)
from kore.chat.transcript import validate_transcript_path


def _write_jsonl(path: Path, records: list[dict]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        for rec in records:
            fh.write(json.dumps(rec, ensure_ascii=False) + "\n")


def _write_claude_pid_session(
    claude_home: Path,
    pid: int,
    session_id: str,
    cwd: str,
    **extra: object,
) -> Path:
    p = claude_home / "sessions" / f"{pid}.json"
    p.parent.mkdir(parents=True, exist_ok=True)
    payload = {"pid": pid, "sessionId": session_id, "cwd": cwd, **extra}
    p.write_text(
        json.dumps(payload),
        encoding="utf-8",
    )
    return p


def _make_fake_proc(proc_root: Path, pid: int, ppid: int, comm: str, argv: list[str], fds: list[Path] | None = None) -> None:
    pdir = proc_root / str(pid)
    pdir.mkdir(parents=True, exist_ok=True)
    # Include stat format with parenthesized comm (testing spaces/parens safety too)
    (pdir / "stat").write_text(f"{pid} ({comm}) S {ppid} 1 1 0 -1 0 0\n", encoding="utf-8")
    (pdir / "cmdline").write_bytes(b"\x00".join(a.encode("utf-8") for a in argv) + b"\x00")
    if fds is not None:
        fd_dir = pdir / "fd"
        fd_dir.mkdir(exist_ok=True)
        for idx, target in enumerate(fds, start=3):
            (fd_dir / str(idx)).symlink_to(target)


# ------------------------------------------------------------------ Tier 1: Claude PID sessions


def test_tier1_claude_pid_session_overrides_stale_hook(tmp_path: Path):
    claude_home = tmp_path / ".claude"
    work_cwd = "/work/billing-service"
    proj_dir = claude_home / "projects" / "-work-billing-service"

    old_sid = "11111111-1111-1111-1111-111111111111"
    new_sid = "22222222-2222-2222-2222-222222222222"
    old_file = proj_dir / f"{old_sid}.jsonl"
    new_file = proj_dir / f"{new_sid}.jsonl"
    _write_jsonl(old_file, [{"type": "user", "uuid": "u-old", "message": {"content": "old task"}}])
    _write_jsonl(new_file, [{"type": "user", "uuid": "u-new", "message": {"content": "after /clear"}}])

    claude_pid = 42001
    _write_claude_pid_session(claude_home, claude_pid, new_sid, work_cwd)

    # Verify direct helpers
    pid_info = read_claude_pid_session(claude_pid, claude_home=str(claude_home))
    assert pid_info is not None
    assert pid_info["sessionId"] == new_sid
    assert pid_info["cwd"] == work_cwd
    assert find_claude_transcript_for_session_id(
        new_sid, work_cwd, claude_home=str(claude_home)
    ) == os.path.realpath(str(new_file))

    snap = PaneProcessSnapshot(
        session="kore-worker",
        pane_id="%12",
        pane_pid=42000,
        command="claude",
        live_cwd=work_cwd,
        title="Claude Code",
        descendant_pids=(42000, claude_pid),
        descendant_commands={
            42000: ["bash"],
            claude_pid: ["/usr/local/bin/claude"],
        },
    )
    stale_hook = {
        "state": "idle",
        "agent": "claude",
        "pane_id": "%12",
        "provider_session_id": old_sid,
        "transcript_path": str(old_file),
        "cwd": work_cwd,
    }

    binding = resolve_pane_binding(
        "kore-worker",
        snapshot=snap,
        hook_meta=stale_hook,
        claude_home=str(claude_home),
    )
    assert isinstance(binding, SessionBinding)
    assert binding.provider == "claude"
    assert binding.provider_session_id == new_sid
    assert binding.transcript_path == os.path.realpath(str(new_file))
    assert binding.source == "proc_session_file"
    assert binding.verified is True

    # Even if /clear just started a fresh session whose JSONL is not yet flushed to disk,
    # Tier 1 MUST NOT fall through to the stale pre-/clear hook transcript!
    fresh_sid = "33333333-3333-3333-3333-333333333333"
    _write_claude_pid_session(claude_home, claude_pid, fresh_sid, work_cwd)
    fresh_binding = resolve_pane_binding(
        "kore-worker",
        snapshot=snap,
        hook_meta=stale_hook,
        claude_home=str(claude_home),
    )
    assert fresh_binding.provider == "claude"
    assert fresh_binding.provider_session_id == fresh_sid
    assert fresh_binding.transcript_path == ""
    assert fresh_binding.source == "proc_session_file"
    assert fresh_binding.verified is True


def test_two_panes_same_cwd_different_claude_pids_zero_collision(tmp_path: Path):
    claude_home = tmp_path / ".claude"
    shared_cwd = "/work/shared-repo"
    proj_dir = claude_home / "projects" / "-work-shared-repo"

    sid_a = "aaaa1111-1111-1111-1111-111111111111"
    sid_b = "bbbb2222-2222-2222-2222-222222222222"
    file_a = proj_dir / f"{sid_a}.jsonl"
    file_b = proj_dir / f"{sid_b}.jsonl"
    _write_jsonl(file_a, [{"type": "user", "uuid": "ua", "message": {"content": "pane A work"}}])
    _write_jsonl(file_b, [{"type": "user", "uuid": "ub", "message": {"content": "pane B work"}}])

    # Make file_b newer than file_a to prove mtime does NOT cause collision
    now = time.time()
    os.utime(str(file_a), (now - 100, now - 100))
    os.utime(str(file_b), (now, now))

    _write_claude_pid_session(claude_home, 51001, sid_a, shared_cwd)
    _write_claude_pid_session(claude_home, 52001, sid_b, shared_cwd)

    snap_a = PaneProcessSnapshot(
        session="kore-app1",
        pane_id="%1",
        pane_pid=51000,
        command="2.1.309",  # native Claude version comm string
        live_cwd=shared_cwd,
        title="app1",
        descendant_pids=(51000, 51001),
        descendant_commands={51000: ["bash"], 51001: ["2.1.309"]},
    )
    snap_b = PaneProcessSnapshot(
        session="kore-app2",
        pane_id="%2",
        pane_pid=52000,
        command="claude",
        live_cwd=shared_cwd,
        title="app2",
        descendant_pids=(52000, 52001),
        descendant_commands={52000: ["bash"], 52001: ["claude"]},
    )

    bind_a = resolve_pane_binding("kore-app1", snapshot=snap_a, claude_home=str(claude_home))
    bind_b = resolve_pane_binding("kore-app2", snapshot=snap_b, claude_home=str(claude_home))

    assert bind_a.provider == "claude"
    assert bind_a.provider_session_id == sid_a
    assert bind_a.transcript_path == os.path.realpath(str(file_a))
    assert bind_a.source == "proc_session_file"
    assert bind_a.verified is True

    assert bind_b.provider == "claude"
    assert bind_b.provider_session_id == sid_b
    assert bind_b.transcript_path == os.path.realpath(str(file_b))
    assert bind_b.source == "proc_session_file"
    assert bind_b.verified is True
    assert bind_a.transcript_path != bind_b.transcript_path


def test_tier1_claude_resume_cmdline_binds_exact_transcript(tmp_path: Path):
    claude_home = tmp_path / ".claude"
    work_cwd = "/work/resume-demo"
    proj_dir = claude_home / "projects" / "-work-resume-demo"
    target_sid = "cccc3333-3333-3333-3333-333333333333"
    target_file = proj_dir / f"{target_sid}.jsonl"
    _write_jsonl(target_file, [{"type": "user", "uuid": "u1", "message": {"content": "resumed"}}])

    snap = PaneProcessSnapshot(
        session="kore-res",
        pane_id="%5",
        pane_pid=61000,
        command="claude",
        live_cwd=work_cwd,
        title="Claude",
        descendant_pids=(61000, 61001),
        descendant_commands={
            61000: ["zsh"],
            61001: ["claude", "--resume", target_sid],
        },
    )
    binding = resolve_pane_binding("kore-res", snapshot=snap, claude_home=str(claude_home))
    assert binding.provider == "claude"
    assert binding.provider_session_id == target_sid
    assert binding.transcript_path == os.path.realpath(str(target_file))
    assert binding.source == "proc_cmdline"
    assert binding.verified is True


# ------------------------------------------------------------------ Exited to shell


def test_exited_claude_back_to_bash_returns_shell_ignoring_stale_hook(tmp_path: Path):
    claude_home = tmp_path / ".claude"
    work_cwd = "/work/exited-proj"
    proj_dir = claude_home / "projects" / "-work-exited-proj"
    stale_file = proj_dir / "deadbeef-0000-0000-0000-000000000000.jsonl"
    _write_jsonl(stale_file, [{"type": "user", "uuid": "u1", "message": {"content": "old"}}])

    snap = PaneProcessSnapshot(
        session="kore-sh",
        pane_id="%9",
        pane_pid=70000,
        command="bash",
        live_cwd=work_cwd,
        title="user@host:/work/exited-proj",
        descendant_pids=(70000,),
        descendant_commands={70000: ["-bash"]},
    )
    stale_hook = {
        "state": "idle",
        "agent": "claude",
        "pane_id": "%9",
        "provider_session_id": "deadbeef-0000-0000-0000-000000000000",
        "transcript_path": str(stale_file),
        "cwd": work_cwd,
    }

    binding = resolve_pane_binding(
        "kore-sh",
        snapshot=snap,
        hook_meta=stale_hook,
        claude_home=str(claude_home),
    )
    assert binding.provider == "shell"
    assert binding.provider_session_id == ""
    assert binding.transcript_path == ""
    assert binding.source == "proc_shell"
    assert binding.verified is True

    # Also verify registry.resolve_session delegates cleanly when snapshot is provided
    reg_res = resolve_session(
        "kore-sh",
        snapshot=snap,
        hook_meta=stale_hook,
        claude_home=str(claude_home),
    )
    assert reg_res["provider"] == "shell"
    assert reg_res["transcript_path"] == ""
    assert reg_res["provider_session_id"] == ""


# ------------------------------------------------------------------ Antigravity (agy)


def test_agy_pane_with_polluted_claude_session_id_extracts_real_conv_id(tmp_path: Path):
    agy_base = tmp_path / ".gemini" / "antigravity-cli"
    brain_root = agy_base / "brain"
    conv_dir = agy_base / "conversations"
    conv_dir.mkdir(parents=True)

    real_conv_id = "aaaa0000-1111-2222-3333-444455556666"
    subagent_conv_id = "99999999-aaaa-bbbb-cccc-dddddddddddd"
    polluted_claude_id = "d45bff51-0000-0000-0000-000000000000"

    # Real parent conversation files (both compact and full)
    parent_logs = brain_root / real_conv_id / ".system_generated" / "logs"
    short_t = parent_logs / "transcript.jsonl"
    full_t = parent_logs / "transcript_full.jsonl"
    _write_jsonl(short_t, [{"step_index": 0, "type": "USER_INPUT", "content": "<USER_REQUEST>Build kore</USER_REQUEST>"}])
    _write_jsonl(
        full_t,
        [{"step_index": 0, "type": "USER_INPUT", "content": "Active Workspaces: /work/kore\n<USER_REQUEST>Build kore</USER_REQUEST>"}],
    )

    # Subagent conversation (should be deprioritized vs parent)
    sub_logs = brain_root / subagent_conv_id / ".system_generated" / "logs"
    sub_full = sub_logs / "transcript_full.jsonl"
    _write_jsonl(
        sub_full,
        [{"step_index": 0, "type": "SYSTEM_MESSAGE", "content": "You are running as a subagent invoked by parent"}],
    )

    # 1. Hook metadata has AGY brain transcript_path, but polluted Claude agent & provider_session_id
    snap = PaneProcessSnapshot(
        session="kore-dd",
        pane_id="%3",
        pane_pid=80000,
        command="agy",
        live_cwd="/work/kore",
        title="Antigravity",
        descendant_pids=(80000, 80001),
        descendant_commands={80000: ["bash"], 80001: ["/usr/local/bin/agy"]},
    )
    polluted_hook = {
        "state": "idle",
        "agent": "claude",
        "pane_id": "%3",
        "provider_session_id": polluted_claude_id,
        "transcript_path": str(short_t),
    }

    b1 = resolve_pane_binding(
        "kore-dd",
        snapshot=snap,
        hook_meta=polluted_hook,
        extra_roots=[str(brain_root)],
    )
    assert b1.provider == "agy"
    assert b1.provider_session_id == real_conv_id
    assert b1.provider_session_id != polluted_claude_id
    assert b1.transcript_path == os.path.realpath(str(full_t))  # upgraded to transcript_full.jsonl
    assert b1.source in ("hook_pane", "proc_fd")
    assert b1.verified is True

    # 2. Polluted hook points to an unrelated CLAUDE transcript; /proc/<pid>/fd holds the live AGY DBs
    proc_root = tmp_path / "fakeproc"
    parent_db = conv_dir / f"{real_conv_id}.db"
    sub_db = conv_dir / f"{subagent_conv_id}.db"
    parent_db.write_bytes(b"sqlite")
    sub_db.write_bytes(b"sqlite")
    # Make subagent transcript newer to ensure root/non-subagent preference still picks parent!
    now = time.time()
    os.utime(str(full_t), (now - 30, now - 30))
    os.utime(str(sub_full), (now, now))

    _make_fake_proc(proc_root, 80000, 1, "bash", ["bash"])
    _make_fake_proc(proc_root, 80001, 80000, "agy", ["agy"], fds=[sub_db, parent_db])

    claude_hook = {
        "state": "idle",
        "agent": "claude",
        "pane_id": "%3",
        "provider_session_id": polluted_claude_id,
        "transcript_path": str(tmp_path / ".claude" / "projects" / "-work-kore" / f"{polluted_claude_id}.jsonl"),
    }
    b2 = resolve_pane_binding(
        "kore-dd",
        snapshot=snap,
        hook_meta=claude_hook,
        extra_roots=[str(brain_root)],
        proc_root=str(proc_root),
    )
    assert b2.provider == "agy"
    assert b2.provider_session_id == real_conv_id
    assert b2.transcript_path == os.path.realpath(str(full_t))
    assert b2.source == "proc_fd"
    assert b2.verified is True

    # Direct detect_live_agy_conversation helper check
    cid, tp = detect_live_agy_conversation(
        [80001],
        extra_roots=[str(brain_root)],
        proc_root=str(proc_root),
        live_cwd="/work/kore",
    )
    assert cid == real_conv_id
    assert tp == os.path.realpath(str(full_t))

    # 3. If no AGY fd and only a polluted Claude hook exists -> MUST NOT leak Claude ID
    b3 = resolve_pane_binding(
        "kore-dd",
        snapshot=snap,
        hook_meta=claude_hook,
        extra_roots=[str(brain_root)],
        proc_root=str(tmp_path / "emptyproc"),
    )
    assert b3.provider == "agy"
    assert b3.provider_session_id == ""
    assert b3.transcript_path == ""
    assert b3.source == "unbound"
    assert b3.verified is False


# ------------------------------------------------------------------ Codex (/proc/<pid>/fd)


def test_codex_pane_detects_open_rollout_transcript(tmp_path: Path):
    codex_root = tmp_path / ".codex" / "sessions"
    rollout = codex_root / "2026" / "12" / "06" / "rollout-2026-12-06T07-00-00-codex-live-77.jsonl"
    _write_jsonl(
        rollout,
        [{"type": "session_meta", "payload": {"id": "codex-live-77", "cwd": "/work/codex-app"}}],
    )

    proc_root = tmp_path / "fakeproc"
    _make_fake_proc(proc_root, 90000, 1, "bash", ["bash"])
    _make_fake_proc(proc_root, 90001, 90000, "codex", ["codex"], fds=[rollout])

    snap = PaneProcessSnapshot(
        session="kore-cx",
        pane_id="%7",
        pane_pid=90000,
        command="codex",
        live_cwd="/work/codex-app",
        title="Codex",
        descendant_pids=(90000, 90001),
        descendant_commands={90000: ["bash"], 90001: ["codex"]},
    )

    csid, cpath = detect_live_codex_transcript(
        [90001], extra_roots=[str(codex_root)], proc_root=str(proc_root)
    )
    assert csid == "codex-live-77"
    assert cpath == os.path.realpath(str(rollout))

    binding = resolve_pane_binding(
        "kore-cx",
        snapshot=snap,
        extra_roots=[str(codex_root)],
        proc_root=str(proc_root),
    )
    assert binding.provider == "codex"
    assert binding.provider_session_id == "codex-live-77"
    assert binding.transcript_path == os.path.realpath(str(rollout))
    assert binding.source == "proc_fd"
    assert binding.verified is True


# ------------------------------------------------------------------ Tier 2: Hook Consistency


def test_tier2_rejects_mismatched_pane_or_ended_hook(tmp_path: Path):
    claude_home = tmp_path / ".claude"
    work_cwd = "/work/pane-check"
    proj_dir = claude_home / "projects" / "-work-pane-check"
    t1 = proj_dir / "11111111-aaaa-aaaa-aaaa-aaaaaaaaaaaa.jsonl"
    t2 = proj_dir / "22222222-bbbb-bbbb-bbbb-bbbbbbbbbbbb.jsonl"
    _write_jsonl(t1, [{"type": "user", "uuid": "u1", "message": {"content": "pane one"}}])
    _write_jsonl(t2, [{"type": "user", "uuid": "u2", "message": {"content": "pane two"}}])

    snap = PaneProcessSnapshot(
        session="kore-split",
        pane_id="%22",
        pane_pid=91000,
        command="claude",
        live_cwd=work_cwd,
        title="Claude",
        descendant_pids=(91000, 91001),
        descendant_commands={91000: ["bash"], 91001: ["claude"]},
    )

    # Hook belongs to pane %11 -> rejected; two candidates + no screen -> unbound
    wrong_pane_hook = {
        "state": "idle",
        "agent": "claude",
        "pane_id": "%11",
        "provider_session_id": "11111111-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
        "transcript_path": str(t1),
        "cwd": work_cwd,
    }
    b_wrong = resolve_pane_binding(
        "kore-split",
        snapshot=snap,
        hook_meta=wrong_pane_hook,
        claude_home=str(claude_home),
    )
    assert b_wrong.transcript_path == ""
    assert b_wrong.source == "unbound"

    # Hook has state="ended" -> rejected
    ended_hook = {**wrong_pane_hook, "pane_id": "%22", "state": "ended"}
    b_ended = resolve_pane_binding(
        "kore-split",
        snapshot=snap,
        hook_meta=ended_hook,
        claude_home=str(claude_home),
    )
    assert b_ended.transcript_path == ""
    assert b_ended.source == "unbound"

    # Matching pane & live state -> accepted as Tier 2 hook_pane
    valid_hook = {**wrong_pane_hook, "pane_id": "%22", "state": "idle"}
    b_ok = resolve_pane_binding(
        "kore-split",
        snapshot=snap,
        hook_meta=valid_hook,
        claude_home=str(claude_home),
    )
    assert b_ok.transcript_path == os.path.realpath(str(t1))
    assert b_ok.source == "hook_pane"
    assert b_ok.verified is True


# ------------------------------------------------------------------ Tier 3: Screen-verified fallback


def test_tier3_multi_candidate_screen_verified_and_ambiguous_unbound(tmp_path: Path):
    claude_home = tmp_path / ".claude"
    work_cwd = "/work/ebill-cluster"
    proj_dir = claude_home / "projects" / "-work-ebill-cluster"

    sid_old = "aaaaaaaa-0000-0000-0000-000000000001"
    sid_new = "bbbbbbbb-0000-0000-0000-000000000002"
    file_old = proj_dir / f"{sid_old}.jsonl"
    file_new = proj_dir / f"{sid_new}.jsonl"

    _write_jsonl(
        file_old,
        [
            {"type": "user", "uuid": "u1", "message": {"content": "排查发票同步重试队列卡死的问题"}},
            {
                "type": "assistant",
                "uuid": "a1",
                "message": {
                    "content": [
                        {
                            "type": "text",
                            "text": "我已经定位到 invoice_retry_worker.py 的分布式锁没有续期，正在修复。",
                        }
                    ]
                },
            },
        ],
    )
    _write_jsonl(
        file_new,
        [
            {"type": "user", "uuid": "u2", "message": {"content": "优化前端账单导出 Excel 的列宽"}},
            {
                "type": "assistant",
                "uuid": "a2",
                "message": {"content": [{"type": "text", "text": "已调整 export_table.tsx 的列宽计算逻辑。"}]},
            },
        ],
    )

    now = time.time()
    os.utime(str(file_old), (now - 120, now - 120))
    os.utime(str(file_new), (now, now))

    snap = PaneProcessSnapshot(
        session="kore-ebill1",
        pane_id="%4",
        pane_pid=95000,
        command="claude",
        live_cwd=work_cwd,
        title="Claude Code",
        descendant_pids=(95000, 95001),
        descendant_commands={95000: ["bash"], 95001: ["claude"]},
    )

    # 1. Ambiguous (empty screen or only chrome) -> MUST return unbound, NEVER blind newest mtime!
    chrome_only_screen = (
        "────────────────────────────────────────\n"
        "❯ \n"
        "────────────────────────────────────────\n"
        "  Opus 4.8 [medium] · ━━━─────── 33% · ebill/\n"
        "  ⏵⏵ auto mode on (shift+tab to cycle)\n"
    )
    b_ambig = resolve_pane_binding(
        "kore-ebill1",
        snapshot=snap,
        screen_text=chrome_only_screen,
        claude_home=str(claude_home),
    )
    assert b_ambig.provider == "claude"
    assert b_ambig.transcript_path == ""
    assert b_ambig.provider_session_id == ""
    assert b_ambig.source == "unbound"
    assert b_ambig.verified is False

    # 2. Screen shows distinctive lines from file_old (even though file_new has newer mtime!) -> binds file_old!
    matching_screen = (
        "❯ 排查发票同步重试队列卡死的问题\n"
        "● 我已经定位到 invoice_retry_worker.py 的分布式锁没有续期，正在修复。\n"
        "✻ Churned for 1m 12s · done 3:00 PM\n"
        "────────────────────────────────────────\n"
        "❯ \n"
    )
    b_matched = resolve_pane_binding(
        "kore-ebill1",
        snapshot=snap,
        screen_text=matching_screen,
        claude_home=str(claude_home),
    )
    assert b_matched.provider == "claude"
    assert b_matched.provider_session_id == sid_old
    assert b_matched.transcript_path == os.path.realpath(str(file_old))
    assert b_matched.source == "screen_verified_cwd"
    assert b_matched.verified is True

    # 3. Single unclaimed candidate (other one claimed) -> binds as single_cwd_candidate
    b_single = resolve_pane_binding(
        "kore-ebill1",
        snapshot=snap,
        claimed_paths={str(file_new)},
        claude_home=str(claude_home),
    )
    assert b_single.provider == "claude"
    assert b_single.provider_session_id == sid_old
    assert b_single.transcript_path == os.path.realpath(str(file_old))
    assert b_single.source == "single_cwd_candidate"
    assert b_single.verified is False


def test_tier3_strictly_uses_live_cwd_not_stale_cwd_hint(tmp_path: Path):
    claude_home = tmp_path / ".claude"
    old_cwd = "/work/old-dir"
    live_cwd = "/work/new-dir"
    old_proj = claude_home / "projects" / "-work-old-dir"
    old_file = old_proj / "old-dir-sess.jsonl"
    _write_jsonl(old_file, [{"type": "user", "uuid": "u1", "message": {"content": "old dir"}}])

    snap = PaneProcessSnapshot(
        session="kore-cd",
        pane_id="%8",
        pane_pid=96000,
        command="claude",
        live_cwd=live_cwd,
        title="Claude",
        descendant_pids=(96000, 96001),
        descendant_commands={96000: ["bash"], 96001: ["claude"]},
    )
    binding = resolve_pane_binding(
        "kore-cd",
        snapshot=snap,
        cwd_hint=old_cwd,
        claude_home=str(claude_home),
    )
    assert binding.provider == "claude"
    assert binding.transcript_path == ""
    assert binding.source == "unbound"


# ------------------------------------------------------------------ Process tree & remote probe


def test_collect_descendant_processes_handles_proc_tree_and_weird_comm(tmp_path: Path):
    proc_root = tmp_path / "proc"
    _make_fake_proc(proc_root, 100, 1, "bash", ["-bash"])
    _make_fake_proc(proc_root, 200, 100, "claude (v2)", ["/usr/local/bin/claude", "--model", "opus"])
    _make_fake_proc(proc_root, 300, 200, "node helper", ["node", "worker.js"])
    _make_fake_proc(proc_root, 999, 1, "unrelated", ["claude", "--resume", "other"])

    pids, cmds = collect_descendant_processes(100, proc_root=str(proc_root))
    assert pids == (100, 200, 300)
    assert set(cmds.keys()) == {100, 200, 300}
    assert cmds[200] == ["/usr/local/bin/claude", "--model", "opus"]
    assert 999 not in pids


def test_remote_chat_probe_script_compiles_cleanly():
    from kore import koreops

    compile(koreops._REMOTE_CHAT_PROBE_SCRIPT, "<_REMOTE_CHAT_PROBE_SCRIPT>", "exec")


# ------------------------------------------------------------------ Main vs Subagent isolation


def test_tier1_claude_main_interactive_beats_child_headless_subagent(tmp_path: Path):
    assert is_noninteractive_claude_argv(["claude", "-p", "summarize"]) is True
    assert is_noninteractive_claude_argv(["claude", "--print", "hi"]) is True
    assert is_noninteractive_claude_argv(["claude", "--agent-id", "sub-1"]) is True
    assert is_noninteractive_claude_argv(["claude", "--agent-id=sub-1"]) is True
    assert is_noninteractive_claude_argv(["claude", "--output-format", "stream-json"]) is True
    assert is_noninteractive_claude_argv(["claude", "--output-format=stream-json"]) is True
    assert is_noninteractive_claude_argv(["claude", "--model", "opus"]) is False
    assert is_noninteractive_claude_argv(["claude", "--", "-p"]) is False

    claude_home = tmp_path / ".claude"
    work_cwd = "/work/bench-exp"
    proj_dir = claude_home / "projects" / "-work-bench-exp"

    main_sid = "1111aaaa-1111-1111-1111-111111111111"
    child_sid = "2222bbbb-2222-2222-2222-222222222222"
    main_file = proj_dir / f"{main_sid}.jsonl"
    child_file = proj_dir / f"{child_sid}.jsonl"
    _write_jsonl(main_file, [{"type": "user", "uuid": "u-main", "message": {"content": "main"}}])
    _write_jsonl(child_file, [{"type": "user", "uuid": "u-sub", "message": {"content": "subagent"}}])

    # Make child transcript and session file newer than main to ensure ranking ignores mtime.
    now = time.time()
    os.utime(str(main_file), (now - 120, now - 120))
    os.utime(str(child_file), (now, now))

    main_pid = 77001
    child_pid = 77002
    main_sf = _write_claude_pid_session(
        claude_home,
        main_pid,
        main_sid,
        work_cwd,
        kind="interactive",
        entrypoint="cli",
        tmux="kore-wqf2:@23.%23",
        name="design-spec-bench-experiment",
        status="idle",
    )
    child_sf = _write_claude_pid_session(
        claude_home,
        child_pid,
        child_sid,
        work_cwd,
        kind="print",
        entrypoint="cli",
        tmux="kore-wqf2:@23.%23",
    )
    os.utime(str(main_sf), (now - 120, now - 120))
    os.utime(str(child_sf), (now, now))

    # Even if child appears earlier in descendant_pids, main interactive PID with matching tmux wins!
    snap = PaneProcessSnapshot(
        session="kore-wqf2",
        pane_id="%23",
        pane_pid=77000,
        command="claude",
        live_cwd=work_cwd,
        title="Claude Code",
        descendant_pids=(77000, child_pid, main_pid),
        descendant_commands={
            77000: ["bash"],
            child_pid: ["claude", "-p", "run sub-task", "--output-format", "stream-json"],
            main_pid: ["claude"],
        },
    )

    binding = resolve_pane_binding("kore-wqf2", snapshot=snap, claude_home=str(claude_home))
    assert binding.provider == "claude"
    assert binding.provider_session_id == main_sid
    assert binding.transcript_path == os.path.realpath(str(main_file))
    assert binding.session_title == "design-spec-bench-experiment"
    assert binding.source == "proc_session_file"
    assert binding.verified is True

    # Also test exact tmux pane match beating another interactive process from a different pane.
    other_pid = 77003
    _write_claude_pid_session(
        claude_home,
        other_pid,
        child_sid,
        work_cwd,
        kind="interactive",
        tmux="kore-wqf2:@23.%99",
    )
    snap2 = PaneProcessSnapshot(
        session="kore-wqf2",
        pane_id="%23",
        pane_pid=77000,
        command="claude",
        live_cwd=work_cwd,
        title="Claude Code",
        descendant_pids=(77000, other_pid, main_pid),
        descendant_commands={
            77000: ["bash"],
            other_pid: ["claude"],
            main_pid: ["claude"],
        },
    )
    binding2 = resolve_pane_binding("kore-wqf2", snapshot=snap2, claude_home=str(claude_home))
    assert binding2.provider_session_id == main_sid
    assert binding2.session_title == "design-spec-bench-experiment"


def test_subagent_transcript_paths_rejected_in_tier1_tier2_and_tier3(tmp_path: Path):
    assert is_subagent_transcript_path("/a/.claude/projects/-w/sid/subagents/agent-1.jsonl") is True
    assert is_subagent_transcript_path("/a/.claude/projects/-w/sid/subagents/custom.jsonl") is True
    assert is_subagent_transcript_path("/a/.claude/projects/-w/agent-abc.jsonl") is True
    assert is_subagent_transcript_path("/a/.claude/projects/-work-subagents-repo/1111.jsonl") is False
    assert is_subagent_transcript_path("/a/.claude/projects/-w/11111111-2222.jsonl") is False

    claude_home = tmp_path / ".claude"
    work_cwd = "/work/iso-proj"
    proj_dir = claude_home / "projects" / "-work-iso-proj"
    main_sid = "aaaa0000-0000-0000-0000-000000000001"
    sub_file = proj_dir / main_sid / "subagents" / "agent-sub123.jsonl"
    top_agent_file = proj_dir / "agent-sub999.jsonl"
    _write_jsonl(sub_file, [{"type": "user", "uuid": "us1", "message": {"content": "sub"}}])
    _write_jsonl(top_agent_file, [{"type": "user", "uuid": "us2", "message": {"content": "top-agent"}}])

    snap = PaneProcessSnapshot(
        session="kore-iso",
        pane_id="%15",
        pane_pid=82000,
        command="claude",
        live_cwd=work_cwd,
        title="Claude",
        descendant_pids=(82000, 82001),
        descendant_commands={82000: ["bash"], 82001: ["claude"]},
    )

    # Tier 2 hook pointing to `/subagents/agent-*.jsonl` MUST be rejected (never bound!)
    subagent_hook = {
        "state": "idle",
        "agent": "claude",
        "pane_id": "%15",
        "provider_session_id": main_sid,
        "transcript_path": str(sub_file),
        "cwd": work_cwd,
    }
    b_t2 = resolve_pane_binding(
        "kore-iso",
        snapshot=snap,
        hook_meta=subagent_hook,
        claude_home=str(claude_home),
    )
    assert b_t2.transcript_path == ""
    assert b_t2.source == "unbound"

    # Tier 3 also ignores `agent-*.jsonl` in project dir -> stays unbound
    b_t3 = resolve_pane_binding(
        "kore-iso",
        snapshot=snap,
        claude_home=str(claude_home),
    )
    assert b_t3.transcript_path == ""
    assert b_t3.source == "unbound"


def test_agy_detect_never_returns_subagent_as_main_session(tmp_path: Path):
    agy_base = tmp_path / ".gemini" / "antigravity-cli"
    brain_root = agy_base / "brain"
    conv_dir = agy_base / "conversations"
    conv_dir.mkdir(parents=True)

    sub_a = "sub-aaaa-1111-2222-3333"
    sub_b = "sub-bbbb-1111-2222-3333"
    sub_c = "sub-cccc-1111-2222-3333"
    sub_d = "sub-dddd-1111-2222-3333"

    fa = brain_root / sub_a / ".system_generated" / "logs" / "transcript_full.jsonl"
    fb = brain_root / sub_b / ".system_generated" / "logs" / "transcript_full.jsonl"
    fc = brain_root / sub_c / ".system_generated" / "logs" / "transcript_full.jsonl"
    fd = brain_root / sub_d / ".system_generated" / "logs" / "transcript_full.jsonl"

    _write_jsonl(fa, [{"step_index": 0, "type": "SYSTEM_MESSAGE", "content": "You are running as a subagent"}])
    _write_jsonl(fb, [{"step_index": 0, "type": "USER_INPUT", "is_subagent": True, "content": "task"}])
    _write_jsonl(fc, [{"step_index": 0, "type": "USER_INPUT", "parent_conversation_id": "root-1", "content": "task"}])
    _write_jsonl(
        fd,
        [
            {
                "step_index": 0,
                "source": "SYSTEM",
                "type": "SYSTEM_MESSAGE",
                "content": "<SYSTEM_MESSAGE>\n[Message] timestamp=2026-12-06T08:00:00Z sender=root-1 content=work",
            }
        ],
    )

    for f in (fa, fb, fc, fd):
        assert _is_agy_subagent_transcript(str(f)) is True

    proc_root = tmp_path / "fakeproc"
    dbs = []
    for cid in (sub_a, sub_b, sub_c, sub_d):
        db = conv_dir / f"{cid}.db"
        db.write_bytes(b"sqlite")
        dbs.append(db)

    _make_fake_proc(proc_root, 88000, 1, "bash", ["bash"])
    _make_fake_proc(proc_root, 88001, 88000, "agy", ["agy"], fds=dbs)

    # Even with all 4 subagent DBs open and hook pointing at a subagent -> MUST return ("", "")!
    cid, tp = detect_live_agy_conversation(
        [88001],
        hook_transcript_path=str(fa),
        extra_roots=[str(brain_root)],
        proc_root=str(proc_root),
        live_cwd="/work/kore",
    )
    assert cid == ""
    assert tp == ""

    # End-to-end resolve_pane_binding also rejects subagent hook in Tier 1 and Tier 2.
    snap = PaneProcessSnapshot(
        session="kore-agy-sub",
        pane_id="%31",
        pane_pid=88000,
        command="agy",
        live_cwd="/work/kore",
        title="Antigravity",
        descendant_pids=(88000, 88001),
        descendant_commands={88000: ["bash"], 88001: ["agy"]},
    )
    sub_hook = {
        "state": "idle",
        "agent": "agy",
        "pane_id": "%31",
        "provider_session_id": sub_a,
        "transcript_path": str(fa),
    }
    b = resolve_pane_binding(
        "kore-agy-sub",
        snapshot=snap,
        hook_meta=sub_hook,
        extra_roots=[str(brain_root)],
        proc_root=str(proc_root),
    )
    assert b.provider == "agy"
    assert b.provider_session_id == ""
    assert b.transcript_path == ""
    assert b.source == "unbound"
    assert b.verified is False


# ------------------------------------------------------------------ Subagent discovery & resolution


def test_claude_subagents_list_and_resolve_with_meta_and_security(tmp_path: Path):
    proj_root = tmp_path / ".claude" / "projects"
    proj_dir = proj_root / "-work-subdemo"
    main_sid = "12345678-1234-1234-1234-1234567890ab"
    main_file = proj_dir / f"{main_sid}.jsonl"
    _write_jsonl(main_file, [{"type": "user", "uuid": "u0", "message": {"content": "start"}}])

    sub_dir = proj_dir / main_sid / "subagents"
    sub_dir.mkdir(parents=True)

    # 1. Working subagent (recent mtime, last record is tool_use)
    s1_jsonl = sub_dir / "agent-a1b2c3.jsonl"
    _write_jsonl(
        s1_jsonl,
        [
            {"type": "user", "uuid": "u1", "message": {"content": "audit"}},
            {
                "type": "assistant",
                "uuid": "a1",
                "message": {
                    "stop_reason": "tool_use",
                    "content": [{"type": "tool_use", "id": "t1", "name": "Read", "input": {"file_path": "a.py"}}],
                },
            },
        ],
    )
    (sub_dir / "agent-a1b2c3.meta.json").write_text(
        json.dumps({
            "agentType": "Explore",
            "description": "Audit binding isolation",
            "name": "binding-auditor",
            "model": "claude-opus-4-6",
            "color": "cyan",
            "teamName": "kore-core",
        }),
        encoding="utf-8",
    )

    # 2. Completed subagent (final assistant text turn)
    s2_jsonl = sub_dir / "agent-d4e5f6.jsonl"
    _write_jsonl(
        s2_jsonl,
        [
            {"type": "user", "uuid": "u2", "message": {"content": "summarize"}},
            {
                "type": "assistant",
                "uuid": "a2",
                "message": {
                    "stop_reason": "end_turn",
                    "content": [{"type": "text", "text": "All checks passed."}],
                },
            },
        ],
    )
    (sub_dir / "agent-d4e5f6.meta.json").write_text(
        json.dumps({
            "spawnedAgentType": "general-purpose",
            "description": "Write summary report",
        }),
        encoding="utf-8",
    )

    # 3. Idle subagent (old mtime, non-final last line, no meta.json)
    s3_jsonl = sub_dir / "agent-old999.jsonl"
    _write_jsonl(s3_jsonl, [{"type": "user", "uuid": "u3", "message": {"content": "waiting"}}])

    # 4. Symlink escaping allowed root (MUST be ignored & rejected)
    outside = tmp_path / "outside"
    outside.mkdir()
    secret = outside / "secret.jsonl"
    secret.write_text('{"secret": true}\n', encoding="utf-8")
    escape_link = sub_dir / "agent-escape.jsonl"
    escape_link.symlink_to(secret)

    now = time.time()
    os.utime(str(s1_jsonl), (now, now))
    os.utime(str(s2_jsonl), (now - 30, now - 30))
    os.utime(str(s3_jsonl), (now - 120, now - 120))

    # validate_transcript_path admits real subagent transcript, rejects symlink escape
    assert validate_transcript_path(
        str(s1_jsonl), provider="claude", extra_roots=[str(proj_root)]
    ) == os.path.realpath(str(s1_jsonl))
    with pytest.raises(ValueError):
        validate_transcript_path(str(escape_link), provider="claude", extra_roots=[str(proj_root)])

    items = list_session_subagents("claude", str(main_file), extra_roots=[str(proj_root)])
    assert [it["agent_id"] for it in items] == ["a1b2c3", "d4e5f6", "old999"]

    first = items[0]
    assert first["name"] == "binding-auditor"
    assert first["label"] == "binding-auditor"
    assert first["agent_type"] == "Explore"
    assert first["description"] == "Audit binding isolation"
    assert first["model"] == "claude-opus-4-6"
    assert first["color"] == "cyan"
    assert first["team_name"] == "kore-core"
    assert first["has_transcript"] is True
    assert first["state"] == "working"

    second = items[1]
    assert second["label"] == "Write summary report"
    assert second["agent_type"] == "general-purpose"
    assert second["state"] == "completed"

    third = items[2]
    assert third["label"] == "old999"
    assert third["state"] == "idle"

    # resolve_subagent_transcript accepts bare ID or `agent-` prefixed ID
    assert resolve_subagent_transcript(
        "claude", str(main_file), "a1b2c3", extra_roots=[str(proj_root)]
    ) == os.path.realpath(str(s1_jsonl))
    assert resolve_subagent_transcript(
        "claude", str(main_file), "agent-a1b2c3", extra_roots=[str(proj_root)]
    ) == os.path.realpath(str(s1_jsonl))

    # Path traversal, control chars, symlink escape, and unknown IDs are rejected
    for bad_id in ("../secret", "a/b", "a\\b", "bad\x00id", "..", ".", "escape", "nonexistent"):
        assert resolve_subagent_transcript(
            "claude", str(main_file), bad_id, extra_roots=[str(proj_root)]
        ) == ""

    # Codex and shell always return empty
    assert list_session_subagents("codex", str(main_file), extra_roots=[str(proj_root)]) == []
    assert list_session_subagents("shell", str(main_file), extra_roots=[str(proj_root)]) == []
    assert resolve_subagent_transcript("codex", str(main_file), "a1b2c3") == ""


def test_agy_subagents_list_and_resolve(tmp_path: Path):
    brain_root = tmp_path / ".gemini" / "antigravity-cli" / "brain"
    main_cid = "main-0000-1111-2222-3333"
    sub1_cid = "sub1-aaaa-bbbb-cccc-dddd"
    sub2_cid = "sub2-eeee-ffff-0000-1111"

    main_file = brain_root / main_cid / ".system_generated" / "logs" / "transcript_full.jsonl"
    _write_jsonl(
        main_file,
        [
            {"step_index": 0, "type": "USER_INPUT", "content": "<USER_REQUEST>Build feature</USER_REQUEST>"},
            {
                "step_index": 1,
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-12-06T08:00:01Z",
                "tool_calls": [
                    {
                        "name": "invoke_subagent",
                        "args": {
                            "Role": '"Binding Architect"',
                            "TypeName": '"self"',
                            "Model": '"inherit"',
                            "Prompt": '"Harden binding.py"',
                        },
                    },
                    {
                        "name": "invoke_subagent",
                        "args": {
                            "Role": '"Codebase Researcher"',
                            "TypeName": '"research"',
                            "Prompt": '"Inspect docs"',
                        },
                    },
                ],
            },
            {
                "step_index": 2,
                "type": "GENERIC",
                "created_at": "2026-12-06T08:00:02Z",
                "content": (
                    "Created At: 2026-12-06T16:00:02+08:00\n"
                    "Created the following subagent:\n"
                    f'{{"conversationId": "{sub1_cid}"}}'
                ),
            },
            {
                "step_index": 3,
                "type": "GENERIC",
                "created_at": "2026-12-06T08:00:03Z",
                "content": (
                    "Created At: 2026-12-06T16:00:03+08:00\n"
                    "Created the following subagent:\n"
                    f'{{"conversationId": "{sub2_cid}"}}'
                ),
            },
        ],
    )

    # Create sub1 transcript (both compact and full -> resolves transcript_full.jsonl, completed)
    sub1_logs = brain_root / sub1_cid / ".system_generated" / "logs"
    sub1_short = sub1_logs / "transcript.jsonl"
    sub1_full = sub1_logs / "transcript_full.jsonl"
    _write_jsonl(sub1_short, [{"step_index": 0, "type": "SYSTEM_MESSAGE", "content": "You are running as a subagent"}])
    _write_jsonl(
        sub1_full,
        [
            {"step_index": 0, "type": "SYSTEM_MESSAGE", "content": "You are running as a subagent"},
            {"step_index": 1, "type": "PLANNER_RESPONSE", "content": "Done."},
        ],
    )
    now = time.time()
    os.utime(str(sub1_full), (now - 5, now - 5))

    items = list_session_subagents("agy", str(main_file), extra_roots=[str(brain_root)])
    assert len(items) == 2
    by_id = {it["agent_id"]: it for it in items}
    assert set(by_id.keys()) == {sub1_cid, sub2_cid}

    assert by_id[sub1_cid]["label"] == "Binding Architect"
    assert by_id[sub1_cid]["agent_type"] == "self"
    assert by_id[sub1_cid]["has_transcript"] is True
    assert by_id[sub1_cid]["state"] == "completed"

    assert by_id[sub2_cid]["label"] == "Codebase Researcher"
    assert by_id[sub2_cid]["agent_type"] == "research"
    assert by_id[sub2_cid]["has_transcript"] is False
    assert by_id[sub2_cid]["state"] == "idle"

    assert resolve_subagent_transcript(
        "agy", str(main_file), sub1_cid, extra_roots=[str(brain_root)]
    ) == os.path.realpath(str(sub1_full))
    assert resolve_subagent_transcript(
        "agy", str(main_file), sub2_cid, extra_roots=[str(brain_root)]
    ) == ""
    assert resolve_subagent_transcript(
        "agy", str(main_file), "../escape", extra_roots=[str(brain_root)]
    ) == ""


def test_ducx_custom_codex_home_proc_fd_binding(tmp_path: Path):
    """DUCX / custom CODEX_HOME rollout JSONLs bind via /proc/<pid>/environ + /proc/<pid>/fd."""
    from kore.chat.binding import _classify_argv

    assert _classify_argv(["/opt/tools/bin/ducx"]) == "codex"
    assert _classify_argv(["/opt/tools/.ducx/bin/ducxMax-linux-x86_64_v5"]) == "codex"
    assert _classify_argv(["/var/cache/codex-du/abc/bin/codex"]) == "codex"

    ducx_home = tmp_path / "custom-ducx-home"
    rollout = (
        ducx_home
        / "sessions"
        / "2026"
        / "12"
        / "12"
        / "rollout-2026-12-12T22-31-54-01a26aaa-e412-7ef3-ab36-99320a182a3e.jsonl"
    )
    _write_jsonl(
        rollout,
        [
            {
                "type": "session_meta",
                "payload": {"id": "01a26aaa-e412-7ef3-ab36-99320a182a3e", "cwd": "/work/danmi-aio"},
            }
        ],
    )

    proc_root = tmp_path / "fakeproc"
    _make_fake_proc(proc_root, 91000, 1, "bash", ["bash"])
    _make_fake_proc(proc_root, 91001, 91000, "codex", ["codex"], fds=[rollout])
    (proc_root / "91001" / "environ").write_bytes(
        f"HOME={tmp_path}\x00CODEX_HOME={ducx_home}\x00".encode("utf-8")
    )

    snap = PaneProcessSnapshot(
        session="kore-ducx",
        pane_id="%1246",
        pane_pid=91000,
        command="codex",
        live_cwd="/work/danmi-aio",
        title="danmi-aio",
        descendant_pids=(91000, 91001),
        descendant_commands={91000: ["bash"], 91001: ["codex"]},
    )
    b = resolve_pane_binding("kore-ducx", snapshot=snap, proc_root=str(proc_root))
    assert b.provider == "codex"
    assert b.provider_session_id == "01a26aaa-e412-7ef3-ab36-99320a182a3e"
    assert b.transcript_path == os.path.realpath(str(rollout))
    assert b.source == "proc_fd"
    assert b.verified is True


def _write_fake_proc_stat_with_start(
    proc_root: Path,
    pid: int,
    ppid: int,
    comm: str,
    argv: list[str],
    start_ticks: int,
    fds: list[Path] | None = None,
) -> None:
    _make_fake_proc(proc_root, pid, ppid, comm, argv, fds=fds)
    # 20 fields after ')' so index 19 (field 22) is starttime in clock ticks.
    fields = ["S", str(ppid)] + ["0"] * 17 + [str(start_ticks), "0"]
    (proc_root / str(pid) / "stat").write_text(
        f"{pid} ({comm}) {' '.join(fields)}\n",
        encoding="utf-8",
    )


def test_stale_hook_older_than_restarted_agent_is_ignored(tmp_path: Path):
    """Exiting an agent and starting a new one in the same pane must never bind the old hook."""
    btime = 1700000000
    clk_tck = int(os.sysconf("SC_CLK_TCK"))
    proc_root = tmp_path / "fakeproc"
    proc_root.mkdir(parents=True, exist_ok=True)
    (proc_root / "stat").write_text(f"cpu  0 0 0 0\nbtime {btime}\n", encoding="utf-8")

    # 1) AGY restarted at t=btime+2000 while stale hook is from t=btime+1000
    brain_root = tmp_path / ".gemini" / "antigravity-cli" / "brain"
    old_agy_cid = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa"
    old_agy_log = brain_root / old_agy_cid / ".system_generated" / "logs" / "transcript_full.jsonl"
    _write_jsonl(old_agy_log, [{"type": "USER_INPUT", "content": "old agy session"}])

    _write_fake_proc_stat_with_start(proc_root, 80000, 1, "bash", ["bash"], 100 * clk_tck)
    _write_fake_proc_stat_with_start(proc_root, 80001, 80000, "agy", ["agy"], 2000 * clk_tck, fds=[])

    snap_agy = PaneProcessSnapshot(
        session="kore-rebind",
        pane_id="%77",
        pane_pid=80000,
        command="agy",
        live_cwd="/work/demo",
        title="demo",
        descendant_pids=(80000, 80001),
        descendant_commands={80000: ["bash"], 80001: ["agy"]},
    )
    stale_agy_hook = {
        "state": "idle",
        "agent": "agy",
        "pane_id": "%77",
        "ts": float(btime + 1000),
        "transcript_path": str(old_agy_log),
        "cwd": "/work/demo",
    }
    b_stale_agy = resolve_pane_binding(
        "kore-rebind",
        snapshot=snap_agy,
        hook_meta=stale_agy_hook,
        extra_roots=[str(brain_root)],
        proc_root=str(proc_root),
    )
    assert b_stale_agy.provider == "agy"
    assert b_stale_agy.transcript_path == ""
    assert b_stale_agy.source == "unbound"

    # Fresh hook written AFTER new AGY started (plus a child helper started even later) IS accepted.
    new_agy_cid = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb"
    new_agy_log = brain_root / new_agy_cid / ".system_generated" / "logs" / "transcript_full.jsonl"
    _write_jsonl(new_agy_log, [{"type": "USER_INPUT", "content": "new agy session"}])
    _write_fake_proc_stat_with_start(proc_root, 80002, 80001, "agy", ["agy", "--helper"], 2100 * clk_tck)
    snap_agy_child = PaneProcessSnapshot(
        session="kore-rebind",
        pane_id="%77",
        pane_pid=80000,
        command="agy",
        live_cwd="/work/demo",
        title="demo",
        descendant_pids=(80000, 80001, 80002),
        descendant_commands={80000: ["bash"], 80001: ["agy"], 80002: ["agy", "--helper"]},
    )
    fresh_agy_hook = {
        "state": "idle",
        "agent": "agy",
        "pane_id": "%77",
        "ts": float(btime + 2050),
        "transcript_path": str(new_agy_log),
        "cwd": "/work/demo",
    }
    b_fresh_agy = resolve_pane_binding(
        "kore-rebind",
        snapshot=snap_agy_child,
        hook_meta=fresh_agy_hook,
        extra_roots=[str(brain_root)],
        proc_root=str(proc_root),
    )
    assert b_fresh_agy.provider == "agy"
    assert b_fresh_agy.provider_session_id == new_agy_cid
    assert b_fresh_agy.transcript_path == os.path.realpath(str(new_agy_log))
    assert b_fresh_agy.source == "hook_pane"

    # 2) Codex/DUCX restarted before opening a new rollout file must ignore stale Codex hook.
    codex_root = tmp_path / ".codex" / "sessions"
    old_rollout = codex_root / "2026" / "12" / "12" / "rollout-old-01a26aaa.jsonl"
    _write_jsonl(old_rollout, [{"type": "session_meta", "payload": {"id": "01a26aaa"}}])
    _write_fake_proc_stat_with_start(proc_root, 80010, 80000, "codex", ["ducx"], 2500 * clk_tck, fds=[])
    snap_codex = PaneProcessSnapshot(
        session="kore-rebind",
        pane_id="%77",
        pane_pid=80000,
        command="codex",
        live_cwd="/work/demo",
        title="demo",
        descendant_pids=(80000, 80010),
        descendant_commands={80000: ["bash"], 80010: ["ducx"]},
    )
    stale_codex_hook = {
        "state": "idle",
        "agent": "codex",
        "pane_id": "%77",
        "ts": float(btime + 1500),
        "provider_session_id": "01a26aaa",
        "transcript_path": str(old_rollout),
        "cwd": "/work/demo",
    }
    b_stale_codex = resolve_pane_binding(
        "kore-rebind",
        snapshot=snap_codex,
        hook_meta=stale_codex_hook,
        extra_roots=[str(codex_root)],
        proc_root=str(proc_root),
    )
    assert b_stale_codex.provider == "codex"
    assert b_stale_codex.transcript_path == ""
    assert b_stale_codex.source == "unbound"


def test_chat_delta_unbound_resets_cursor_and_sets_compacted(monkeypatch, tmp_path: Path):
    """When a previously bound chat session becomes unbound/shell, chat_delta resets cursor to 0."""
    from kore import node_runtime

    monkeypatch.setattr(node_runtime, "_find_structured", lambda s: None)
    monkeypatch.setattr(node_runtime, "pty_has", lambda s: False)
    monkeypatch.setattr(
        node_runtime,
        "_resolve_transcript_binding",
        lambda session, **kw: {
            "provider": "shell",
            "provider_session_id": "",
            "transcript_path": "",
            "cwd": "/work/demo",
            "state": "idle",
            "pane_id": "%77",
            "source": "proc_shell",
            "verified": True,
            "session_title": "",
        },
    )
    monkeypatch.setattr(
        node_runtime,
        "inspect_tmux_pane",
        lambda session, **kw: {
            "status": "idle",
            "spinner": None,
            "terminal_draft": "",
            "prompt_screen": None,
            "permission_mode": "",
            "context_pct": None,
            "away": {"cmd": "bash", "shell": True},
        },
    )

    res = node_runtime.chat_delta({"session": "kore-demo", "offset": 4096, "inode": 999})
    assert res["ok"] is True
    assert res["transcript_bound"] is False
    assert res["provider"] == "shell"
    assert res["offset"] == 0
    assert res["inode"] == 0
    assert res["compacted"] is True
    assert res["events"] == []
    assert res["subagents"] == []


def test_hook_write_state_clears_stale_identity_across_switches(tmp_path: Path):
    """kore-agent write_state must not leak old session_id/transcript across agent or session switches."""
    import importlib.util

    agent_path = os.path.join(SRC_DIR, "kore", "kore-agent.py")
    spec = importlib.util.spec_from_file_location("kore_agent_test_mod", agent_path)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)

    state_dir = tmp_path / "agent-state"
    mod.AGENT_STATE_DIR = str(state_dir)

    # 1. Claude session writes state
    mod.write_state(
        "kore-switch",
        "idle",
        "Stop",
        "stop",
        pane_id="%9",
        provider_session_id="claude-sid-old",
        transcript_path="/opt/data/.claude/projects/-work-x/claude-sid-old.jsonl",
        cwd="/work/x",
        agent="claude",
    )

    # 2. AGY fires hook in same pane without provider_session_id -> must NOT inherit claude-sid-old
    agy_tp = "/opt/data/.gemini/antigravity-cli/brain/agy-cid-new/.system_generated/logs/transcript_full.jsonl"
    inferred = mod._infer_hook_agent({}, agy_tp)
    assert inferred == "agy"
    mod.write_state(
        "kore-switch",
        "idle",
        "Stop",
        "stop",
        pane_id="%9",
        provider_session_id="",
        transcript_path=agy_tp,
        cwd="/work/y",
        agent=inferred,
    )
    pane_rec = json.loads((state_dir / "kore-switch__p9.json").read_text(encoding="utf-8"))
    assert pane_rec["agent"] == "agy"
    assert pane_rec["transcript_path"] == agy_tp
    assert "provider_session_id" not in pane_rec

    # 3. SessionEnd followed by SessionStart without transcript_path -> must NOT inherit old agy_tp
    mod.write_state("kore-switch", "ended", "SessionEnd", "exit", pane_id="%9", agent="agy")
    mod.write_state("kore-switch", "idle", "SessionStart", "start", pane_id="%9", agent="claude")
    pane_rec2 = json.loads((state_dir / "kore-switch__p9.json").read_text(encoding="utf-8"))
    assert pane_rec2["agent"] == "claude"
    assert "transcript_path" not in pane_rec2
    assert "provider_session_id" not in pane_rec2


def test_ended_structured_record_does_not_shadow_live_tmux_session(monkeypatch):
    """An ended structured session must not shadow a live tmux session of the same name."""
    from kore import node_runtime

    class _FakeMgr:
        def get_session(self, name: str):
            if name == "kore-test":
                return {"name": "kore-test", "provider": "antigravity", "state": "ended"}
            return None

    monkeypatch.setattr(node_runtime, "get_structured_manager", lambda: _FakeMgr())
    monkeypatch.setattr(node_runtime, "pty_has", lambda s: False)

    # When a live tmux session named kore-test exists, the ended structured record is ignored.
    monkeypatch.setattr(node_runtime, "_live_tmux_sessions", lambda: {"kore-test"})
    assert node_runtime._find_structured("kore-test") is None

    # When no live tmux/pty session exists, the ended structured record remains viewable.
    monkeypatch.setattr(node_runtime, "_live_tmux_sessions", lambda: set())
    rec = node_runtime._find_structured("kore-test")
    assert rec is not None and rec["state"] == "ended"


def test_read_chat_delta_compacted_large_file_fast_forwards_to_tail(tmp_path: Path):
    """Rebinding onto a large transcript via chat_delta fast-forwards to tail without NameError."""
    from kore.chat.registry import read_chat_delta

    codex_root = tmp_path / ".codex" / "sessions"
    rollout = codex_root / "2026" / "12" / "12" / "rollout-big.jsonl"
    recs = [{"type": "session_meta", "payload": {"id": "big-sid"}}]
    for i in range(40):
        recs.append(
            {
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": f"turn-{i} " + ("x" * 120)}],
                },
            }
        )
    _write_jsonl(rollout, recs)
    size = rollout.stat().st_size
    assert size > 4000

    # Stale inode triggers compacted=True with max_bytes < size -> must jump to tail (end_offset == size).
    res = read_chat_delta(
        "codex",
        str(rollout),
        session_id="kore-big",
        offset=100,
        inode=999999,
        max_bytes=512,
        extra_roots=[str(codex_root)],
    )
    assert res["ok"] is True
    assert res["compacted"] is True
    assert res["offset"] == size
    assert any("turn-39" in str(ev.get("text", "")) for ev in res["events"])
