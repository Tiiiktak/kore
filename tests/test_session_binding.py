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
    collect_descendant_processes,
    detect_live_agy_conversation,
    detect_live_codex_transcript,
    find_claude_transcript_for_session_id,
    read_claude_pid_session,
    resolve_pane_binding,
)
from kore.chat.registry import resolve_session


def _write_jsonl(path: Path, records: list[dict]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        for rec in records:
            fh.write(json.dumps(rec, ensure_ascii=False) + "\n")


def _write_claude_pid_session(claude_home: Path, pid: int, session_id: str, cwd: str) -> Path:
    p = claude_home / "sessions" / f"{pid}.json"
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(
        json.dumps({"pid": pid, "sessionId": session_id, "cwd": cwd}),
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
