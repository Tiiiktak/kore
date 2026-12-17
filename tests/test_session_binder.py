"""Comprehensive stdlib unit tests for Kore's universal SessionBinder, provider drivers,
collision-free same-CWD binding, first_prompt + TitleGenerator, and native-pty support.

Pure Python 3.10+ stdlib (`unittest.TestCase`) — runs cleanly via:
    PYTHONPATH=src python3 -m unittest tests/test_session_binder.py -v
"""
from __future__ import annotations

import base64
import importlib.util
import io
import json
import os
import sqlite3
import sys
import tempfile
import time
import unittest
from pathlib import Path
from typing import Any
from unittest import mock

ROOT = Path(__file__).resolve().parent.parent
SRC = ROOT / "src"
if str(SRC) not in sys.path:
    sys.path.insert(0, str(SRC))

from kore import node_runtime
from kore.chat.binding import (
    PaneProcessSnapshot,
    detect_live_agy_conversation,
    detect_live_codex_transcript,
    extract_claude_resume_id,
    read_claude_pid_session,
    resolve_pane_binding,
)
from kore.chat.registry import detect_provider, get_adapter, read_chat_history
from kore.providers.base import TerminalProcessSnapshot, read_pid_start_ticks
from kore.providers.drivers import (
    _agy_home_dirs,
    _codex_home_dirs,
    _open_sqlite_ro,
    _proc_homes,
    build_sqlite_ro_uri,
    clear_mounts_cache,
    create_default_registry,
    is_network_filesystem,
)
from kore.providers.session_binder import (
    ClaimEntry,
    ExclusiveClaimTable,
    SessionBinder,
    clear_prompt_cache,
    extract_first_prompt,
    extract_prompt_and_title,
    register_title_generator,
    resolve_display_title,
)


def _write_jsonl(path: Path, records: list[dict[str, Any]]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        for rec in records:
            fh.write(json.dumps(rec, ensure_ascii=False) + "\n")


def _make_fake_proc(
    proc_root: Path,
    pid: int,
    ppid: int,
    comm: str,
    argv: list[str],
    *,
    start_ticks: int = 123456,
    fds: list[Path] | None = None,
    env: dict[str, str] | None = None,
    cwd: Path | None = None,
) -> None:
    pdir = proc_root / str(pid)
    pdir.mkdir(parents=True, exist_ok=True)
    # Linux /proc/<pid>/stat: pid (comm) state ppid ... field22(starttime = index 19 after ')')
    fields_after_paren = ["S", str(ppid)] + ["0"] * 17 + [str(start_ticks), "0"]
    (pdir / "stat").write_text(f"{pid} ({comm}) {' '.join(fields_after_paren)}\n", encoding="utf-8")
    (pdir / "cmdline").write_bytes(b"\x00".join(a.encode("utf-8") for a in argv) + b"\x00")
    if fds is not None:
        fd_dir = pdir / "fd"
        fd_dir.mkdir(exist_ok=True)
        for idx, target in enumerate(fds, start=3):
            link = fd_dir / str(idx)
            if link.is_symlink() or link.exists():
                link.unlink()
            link.symlink_to(target)
    if env is not None:
        raw_env = b"\x00".join(f"{k}={v}".encode("utf-8") for k, v in env.items()) + b"\x00"
        (pdir / "environ").write_bytes(raw_env)
    if cwd is not None:
        cwd.mkdir(parents=True, exist_ok=True)
        link = pdir / "cwd"
        if link.is_symlink() or link.exists():
            link.unlink()
        link.symlink_to(cwd)


def _write_proc_btime(proc_root: Path, btime: int = 1700000000) -> None:
    proc_root.mkdir(parents=True, exist_ok=True)
    (proc_root / "stat").write_text(f"cpu 0 0 0 0\nbtime {btime}\n", encoding="utf-8")


def _load_module(name: str, rel_path: str) -> Any:
    path = SRC / "kore" / rel_path
    spec = importlib.util.spec_from_file_location(name, str(path))
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class TestProviderRegistryAndCapabilities(unittest.TestCase):
    def test_all_ai_drivers_support_native_pty_and_unified_detection(self) -> None:
        reg = create_default_registry()
        for pid in ("claude", "codex", "agy", "acp", "shell"):
            cap = reg.capabilities_for(pid)
            self.assertTrue(cap.supports_native_pty, f"{pid} must set supports_native_pty=True")

        # Unified alias resolution including ducx/ducxmax and ACP CLIs
        self.assertEqual(reg.resolve_id("ducx"), "codex")
        self.assertEqual(reg.resolve_id("ducxmax"), "codex")
        self.assertEqual(reg.resolve_id("ducxMax-current"), "codex")
        self.assertEqual(reg.resolve_id("opencode"), "acp")
        self.assertEqual(reg.resolve_id("kiro"), "acp")
        self.assertEqual(reg.resolve_id("pi"), "acp")
        self.assertEqual(reg.resolve_id("muse"), "acp")
        self.assertEqual(reg.resolve_id("aider"), "acp")

        # Unified argv classification
        self.assertEqual(reg.detect_from_argv(["/usr/bin/env", "node", "/opt/claude"]), "claude")
        self.assertEqual(reg.detect_from_argv(["/opt/bin/ducxMax-current", "--model", "o3"]), "codex")
        self.assertEqual(reg.detect_from_argv(["sh", "/opt/bin/ducx"]), "codex")
        self.assertEqual(reg.detect_from_argv(["/opt/antigravity-cli/agy"]), "agy")
        self.assertEqual(reg.detect_from_argv(["opencode", "acp"]), "acp")
        self.assertEqual(reg.detect_from_argv(["kiro-cli"]), "acp")
        self.assertEqual(reg.detect_from_argv(["pi"]), "acp")
        self.assertEqual(reg.detect_from_argv(["muse"]), "acp")
        self.assertEqual(reg.detect_from_argv(["aider"]), "acp")
        self.assertEqual(reg.detect_from_argv(["bash"]), "")

        # Custom agent_profiles registration
        reg.register_profiles([
            {"id": "my-custom-agent", "driver": "acp", "binary": "/opt/bin/custom-cli"}
        ])
        self.assertEqual(reg.detect_from_argv(["/opt/bin/custom-cli", "--chat"]), "acp")
        self.assertEqual(reg.resolve_id("my-custom-agent"), "acp")

        # chat/registry.py supports ducx & ducxmax without raising ValueError
        self.assertEqual(get_adapter("ducx").provider, "codex")
        self.assertEqual(get_adapter("ducxmax").provider, "codex")
        self.assertEqual(detect_provider(command="ducx"), "codex")
        self.assertEqual(detect_provider(command="opencode"), "acp")


class TestClaudeProcStartAndCmdline(unittest.TestCase):
    def setUp(self) -> None:
        self.td = tempfile.TemporaryDirectory()
        self.tmp = Path(self.td.name)

    def tearDown(self) -> None:
        self.td.cleanup()

    def test_claude_procstart_mismatch_rejects_pid_reuse(self) -> None:
        proc_root = self.tmp / "proc"
        _write_proc_btime(proc_root)
        claude_home = self.tmp / ".claude"
        pid = 54321
        work_cwd = "/work/demo-repo"
        sid = "11111111-2222-3333-4444-555555555555"

        _make_fake_proc(proc_root, pid, 54300, "claude", ["claude"], start_ticks=999999)
        sess_file = claude_home / "sessions" / f"{pid}.json"
        sess_file.parent.mkdir(parents=True, exist_ok=True)
        # Plant stale session file with mismatched procStart from an earlier process!
        sess_file.write_text(
            json.dumps({"pid": pid, "sessionId": sid, "cwd": work_cwd, "procStart": "111111"}),
            encoding="utf-8",
        )
        self.assertEqual(read_pid_start_ticks(pid, proc_root=str(proc_root)), 999999)
        self.assertIsNone(
            read_claude_pid_session(pid, claude_home=str(claude_home), proc_root=str(proc_root)),
            "Stale PID session with mismatched procStart MUST be rejected",
        )

        # Now write matching procStart -> accepted!
        sess_file.write_text(
            json.dumps({"pid": pid, "sessionId": sid, "cwd": work_cwd, "procStart": "999999"}),
            encoding="utf-8",
        )
        rec = read_claude_pid_session(pid, claude_home=str(claude_home), proc_root=str(proc_root))
        self.assertIsNotNone(rec)
        assert rec is not None
        self.assertEqual(rec["sessionId"], sid)

    def test_claude_session_id_and_resume_cmdline_flags(self) -> None:
        sid = "aaaa1111-2222-3333-4444-555566667777"
        self.assertEqual(extract_claude_resume_id(["claude", "--session-id", sid]), sid)
        self.assertEqual(extract_claude_resume_id(["claude", f"--session-id={sid}"]), sid)
        self.assertEqual(extract_claude_resume_id(["claude", "--resume", sid]), sid)
        self.assertEqual(extract_claude_resume_id(["claude", "-r", sid]), sid)
        # Non-interactive print/subagent invocation must not bind interactive terminal
        self.assertEqual(extract_claude_resume_id(["claude", "-p", "hi", "--session-id", sid]), "")


class TestSameCwdZeroCollision(unittest.TestCase):
    def setUp(self) -> None:
        self.td = tempfile.TemporaryDirectory()
        self.tmp = Path(self.td.name)
        clear_prompt_cache()

    def tearDown(self) -> None:
        self.td.cleanup()
        clear_prompt_cache()

    def test_two_terminals_same_cwd_pass1_and_pass2_zero_cross_bind(self) -> None:
        proc_root = self.tmp / "proc"
        _write_proc_btime(proc_root)
        claude_home = self.tmp / ".claude"
        shared_cwd = str(self.tmp / "shared-proj")
        Path(shared_cwd).mkdir(parents=True, exist_ok=True)

        # Derive exact project slug matching _claude_project_slugs
        slug = os.path.realpath(shared_cwd).replace("/", "-")
        proj_dir = claude_home / "projects" / slug
        sid_a = "aaaa0001-0000-0000-0000-000000000001"
        sid_b = "bbbb0002-0000-0000-0000-000000000002"
        file_a = proj_dir / f"{sid_a}.jsonl"
        file_b = proj_dir / f"{sid_b}.jsonl"
        _write_jsonl(
            file_a,
            [
                {"type": "user", "message": {"content": "Fix payment webhook retry logic alpha"}},
                {"type": "assistant", "message": {"content": [{"type": "text", "text": "Inspecting webhook_retry_alpha_token now"}]}},
            ],
        )
        _write_jsonl(
            file_b,
            [
                {"type": "user", "message": {"content": "Build telemetry dashboard chart beta"}},
                {"type": "assistant", "message": {"content": [{"type": "text", "text": "Rendering telemetry_chart_beta_token now"}]}},
            ],
        )

        # Case 1: Term A has Pass-1 PID session file; Term B has NO PID file (hits Pass-2).
        # Pass-1 claims file_a first, so Pass-2 sees ONLY unclaimed file_b -> zero cross-binding!
        _make_fake_proc(proc_root, 1001, 1000, "claude", ["claude"], start_ticks=5001)
        _make_fake_proc(proc_root, 2001, 2000, "claude", ["claude"], start_ticks=5002)
        (claude_home / "sessions").mkdir(parents=True, exist_ok=True)
        (claude_home / "sessions" / "1001.json").write_text(
            json.dumps({"pid": 1001, "sessionId": sid_a, "cwd": shared_cwd, "procStart": "5001"}),
            encoding="utf-8",
        )

        snap_a = TerminalProcessSnapshot(
            session="kore-t-aaa11111",
            runtime="native-pty",
            entity_id="ent-a",
            root_pid=1000,
            fg_pid=1001,
            fg_process="claude",
            live_cwd=shared_cwd,
            descendant_pids=(1000, 1001),
            descendant_commands={1000: ["bash"], 1001: ["claude"]},
            descendant_start_ticks={1001: 5001},
        )
        snap_b = TerminalProcessSnapshot(
            session="kore-t-bbb22222",
            runtime="native-pty",
            entity_id="ent-b",
            root_pid=2000,
            fg_pid=2001,
            fg_process="claude",
            live_cwd=shared_cwd,
            descendant_pids=(2000, 2001),
            descendant_commands={2000: ["bash"], 2001: ["claude"]},
            descendant_start_ticks={2001: 5002},
        )

        binder = SessionBinder()
        res = binder.resolve_batch(
            [snap_a, snap_b],
            claude_home=str(claude_home),
            proc_root=str(proc_root),
        )
        self.assertEqual(res["ent-a"].bound_session_id, sid_a)
        self.assertEqual(res["ent-a"].binding_confidence, "fd")
        self.assertEqual(res["ent-b"].bound_session_id, sid_b)
        self.assertEqual(res["ent-b"].binding_confidence, "correlated")
        self.assertNotEqual(res["ent-a"].bound_transcript_path, res["ent-b"].bound_transcript_path)

        # Case 2: BOTH Term A and Term B are unhooked with NO PID session files in same cwd.
        # Without screen text -> NEITHER guesses or cross-binds (both stay cleanly unbound)!
        (claude_home / "sessions" / "1001.json").unlink()
        binder2 = SessionBinder()
        res_ambig = binder2.resolve_batch(
            [snap_a, snap_b],
            claude_home=str(claude_home),
            proc_root=str(proc_root),
        )
        self.assertEqual(res_ambig["ent-a"].bound_session_id, "")
        self.assertEqual(res_ambig["ent-b"].bound_session_id, "")
        self.assertEqual(res_ambig["ent-a"].binding_confidence, "none")
        self.assertEqual(res_ambig["ent-b"].binding_confidence, "none")

        # With distinctive screen text -> each binds 1-to-1 with ZERO cross-binding!
        res_screen = binder2.resolve_batch(
            [snap_a, snap_b],
            screen_texts={
                "ent-a": "Inspecting webhook_retry_alpha_token now\nFix payment webhook retry logic alpha",
                "ent-b": "Rendering telemetry_chart_beta_token now\nBuild telemetry dashboard chart beta",
            },
            claude_home=str(claude_home),
            proc_root=str(proc_root),
        )
        self.assertEqual(res_screen["ent-a"].bound_session_id, sid_a)
        self.assertEqual(res_screen["ent-b"].bound_session_id, sid_b)
        self.assertEqual(res_screen["ent-a"].binding_source, "screen_verified_cwd")
        self.assertEqual(res_screen["ent-b"].binding_source, "screen_verified_cwd")

    def test_exclusive_claim_table_rank_preemption_and_eviction(self) -> None:
        table = ExclusiveClaimTable()
        c_low = ClaimEntry("claude:s1", "ent-1", "s-1", 101, 500, "correlated", 10, time.time(), "/tmp/a.jsonl")
        c_high = ClaimEntry("claude:s1", "ent-2", "s-2", 102, 501, "fd", 40, time.time(), "/tmp/a.jsonl")
        c_equal = ClaimEntry("claude:s1", "ent-3", "s-3", 103, 502, "fd", 40, time.time(), "/tmp/a.jsonl")

        self.assertTrue(table.claim(c_low))
        self.assertEqual(table.owner_of("claude:s1").entity_id, "ent-1")  # type: ignore[union-attr]
        # Higher rank preempts lower rank
        self.assertTrue(table.claim(c_high))
        self.assertEqual(table.owner_of("claude:s1").entity_id, "ent-2")  # type: ignore[union-attr]
        # Equal rank keeps existing live owner
        self.assertFalse(table.claim(c_equal))
        self.assertEqual(table.owner_of("claude:s1").entity_id, "ent-2")  # type: ignore[union-attr]
        # Evicting ent-2 releases claim
        self.assertEqual(table.evict_stale({"ent-1", "ent-3"}, proc_root=""), 1)
        self.assertIsNone(table.owner_of("claude:s1"))


class TestAgyPresenceLockAndSummaries(unittest.TestCase):
    def setUp(self) -> None:
        self.td = tempfile.TemporaryDirectory()
        self.tmp = Path(self.td.name)
        clear_prompt_cache()

    def tearDown(self) -> None:
        self.td.cleanup()
        clear_prompt_cache()

    def _create_agy_home(self, base: Path, main_cid: str, sub_cid: str, work_cwd: str) -> tuple[Path, Path, Path]:
        agy_home = base / ".gemini" / "antigravity-cli"
        presence_lock = agy_home / "presence" / f"{main_cid}.lock"
        presence_lock.parent.mkdir(parents=True, exist_ok=True)
        presence_lock.write_text("", encoding="utf-8")

        sub_db = agy_home / "conversations" / f"{sub_cid}.db"
        sub_db.parent.mkdir(parents=True, exist_ok=True)
        sub_db.write_bytes(b"")

        main_compact = agy_home / "brain" / main_cid / ".system_generated" / "logs" / "transcript.jsonl"
        main_full = agy_home / "brain" / main_cid / ".system_generated" / "logs" / "transcript_full.jsonl"
        _write_jsonl(
            main_compact,
            [
                {
                    "type": "USER_INPUT",
                    "source": "USER_EXPLICIT",
                    "content": "<ADDITIONAL_METADATA>cwd=/work</ADDITIONAL_METADATA>\n<USER_REQUEST>Audit session binding across all providers</USER_REQUEST>",
                }
            ],
        )
        _write_jsonl(
            main_full,
            [
                {
                    "type": "USER_INPUT",
                    "source": "USER_EXPLICIT",
                    "content": "<USER_REQUEST>Audit session binding across all providers</USER_REQUEST>",
                }
            ],
        )

        sub_log = agy_home / "brain" / sub_cid / ".system_generated" / "logs" / "transcript_full.jsonl"
        _write_jsonl(
            sub_log,
            [
                {"type": "SYSTEM_MESSAGE", "content": f"[Message] sender={main_cid} You are running as a subagent"},
            ],
        )

        db_path = agy_home / "conversation_summaries.db"
        conn = sqlite3.connect(str(db_path))
        conn.execute(
            """CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT,
                preview TEXT,
                parent_conversation_id TEXT,
                nesting_depth INTEGER,
                workspace_uris TEXT,
                killed INTEGER
            )"""
        )
        conn.execute(
            "INSERT INTO conversation_summaries VALUES (?, ?, ?, ?, ?, ?, ?)",
            (main_cid, "Session Binding Audit", "Audit session binding", "", 0, json.dumps([f"file://{work_cwd}"]), 0),
        )
        conn.execute(
            "INSERT INTO conversation_summaries VALUES (?, ?, ?, ?, ?, ?, ?)",
            (sub_cid, "Subagent Worker", "sub work", main_cid, 1, json.dumps([f"file://{work_cwd}"]), 0),
        )
        conn.commit()
        conn.close()
        return agy_home, presence_lock, sub_db

    def test_agy_presence_lock_binds_main_conv_even_when_only_subagent_db_open(self) -> None:
        proc_root = self.tmp / "proc"
        _write_proc_btime(proc_root)
        work_cwd = str(self.tmp / "proj")
        Path(work_cwd).mkdir(parents=True, exist_ok=True)

        # Simulate GPFS/alternate HOME differing from current server HOME!
        alt_home = self.tmp / "alt_storage_home"
        cid_a = "11111111-aaaa-4000-8000-000000000001"
        sub_a = "11111111-aaaa-4000-8000-000000000091"
        cid_b = "22222222-bbbb-4000-8000-000000000002"
        sub_b = "22222222-bbbb-4000-8000-000000000092"

        agy_home, lock_a, sub_db_a = self._create_agy_home(alt_home, cid_a, sub_a, work_cwd)
        # Create second conversation in same agy_home & SAME cwd
        lock_b = agy_home / "presence" / f"{cid_b}.lock"
        lock_b.write_text("", encoding="utf-8")
        sub_db_b = agy_home / "conversations" / f"{sub_b}.db"
        sub_db_b.write_bytes(b"")
        _write_jsonl(
            agy_home / "brain" / cid_b / ".system_generated" / "logs" / "transcript_full.jsonl",
            [{"type": "USER_INPUT", "source": "USER_EXPLICIT", "content": "<USER_REQUEST>Build terminal VT engine</USER_REQUEST>"}],
        )

        # Live PIDs hold ONLY presence/<main>.lock + subagent .db (NO main .db open!)
        _make_fake_proc(
            proc_root, 31001, 31000, "agy", ["/opt/antigravity-cli/agy"],
            start_ticks=7001, fds=[lock_a, sub_db_a], env={"HOME": str(alt_home)},
        )
        _make_fake_proc(
            proc_root, 32001, 32000, "agy", ["/opt/antigravity-cli/agy"],
            start_ticks=7002, fds=[lock_b, sub_db_b], env={"HOME": str(alt_home)},
        )

        # Direct helper check
        got_cid, got_path = detect_live_agy_conversation([31001], proc_root=str(proc_root), live_cwd=work_cwd)
        self.assertEqual(got_cid, cid_a)
        self.assertTrue(got_path.endswith("transcript_full.jsonl"))

        # Batch SessionBinder check: 2 sibling AGY terminals in IDENTICAL cwd -> ZERO collision!
        snap_a = TerminalProcessSnapshot(
            session="kore-agy-a", runtime="native-pty", entity_id="agy-a",
            root_pid=31000, fg_pid=31001, fg_process="agy", live_cwd=work_cwd,
            descendant_pids=(31000, 31001),
            descendant_commands={31000: ["bash"], 31001: ["/opt/antigravity-cli/agy"]},
            descendant_start_ticks={31001: 7001},
        )
        snap_b = TerminalProcessSnapshot(
            session="kore-agy-b", runtime="native-pty", entity_id="agy-b",
            root_pid=32000, fg_pid=32001, fg_process="agy", live_cwd=work_cwd,
            descendant_pids=(32000, 32001),
            descendant_commands={32000: ["bash"], 32001: ["/opt/antigravity-cli/agy"]},
            descendant_start_ticks={32001: 7002},
        )
        binder = SessionBinder()
        res = binder.resolve_batch([snap_a, snap_b], proc_root=str(proc_root))
        self.assertEqual(res["agy-a"].detected_provider, "agy")
        self.assertEqual(res["agy-a"].bound_session_id, cid_a)
        self.assertEqual(res["agy-a"].binding_confidence, "fd")
        self.assertEqual(res["agy-a"].first_prompt, "Audit session binding across all providers")
        self.assertEqual(res["agy-a"].generated_title, "Session Binding Audit")
        self.assertEqual(res["agy-a"].title_source, "llm")

        self.assertEqual(res["agy-b"].detected_provider, "agy")
        self.assertEqual(res["agy-b"].bound_session_id, cid_b)
        self.assertEqual(res["agy-b"].first_prompt, "Build terminal VT engine")
        self.assertNotEqual(res["agy-a"].bound_transcript_path, res["agy-b"].bound_transcript_path)

        # Cross-tier HOME normalization in read_chat_history via DSHOK_GPFS_HOME env!
        with mock.patch.dict(os.environ, {"DSHOK_GPFS_HOME": str(alt_home)}):
            hist = read_chat_history("agy", res["agy-a"].bound_transcript_path, session_id="kore-agy-a")
            self.assertTrue(hist["ok"])


class TestCodexDucxLockAndSqlite(unittest.TestCase):
    def setUp(self) -> None:
        self.td = tempfile.TemporaryDirectory()
        self.tmp = Path(self.td.name)
        clear_prompt_cache()

    def tearDown(self) -> None:
        self.td.cleanup()
        clear_prompt_cache()

    def test_ducx_thread_writer_lock_and_state5_sqlite_and_resume(self) -> None:
        proc_root = self.tmp / "proc"
        _write_proc_btime(proc_root)
        ducx_home = self.tmp / "dshok_home" / ".ducx"
        work_cwd = str(self.tmp / "repo")
        Path(work_cwd).mkdir(parents=True, exist_ok=True)

        tid_a = "019d0000-1111-7000-8000-aaaaaaaaaaaa"
        tid_b = "019d0000-2222-7000-8000-bbbbbbbbbbbb"
        tid_sub = "019d0000-3333-7000-8000-cccccccccccc"

        roll_a = ducx_home / "sessions" / "2026" / "12" / "16" / f"rollout-2026-12-16T10-00-00-{tid_a}.jsonl"
        roll_b = ducx_home / "sessions" / "2026" / "12" / "16" / f"rollout-2026-12-16T10-05-00-{tid_b}.jsonl"
        _write_jsonl(
            roll_a,
            [
                {"type": "session_meta", "payload": {"id": tid_a, "cwd": work_cwd}},
                {"type": "response_item", "payload": {"role": "user", "content": [{"type": "input_text", "text": "# AGENTS.md instructions\nIgnore me"}]}},
                {"type": "event_msg", "payload": {"type": "user_message", "message": "Implement lock-based codex binder"}},
            ],
        )
        _write_jsonl(
            roll_b,
            [
                {"type": "session_meta", "payload": {"id": tid_b, "cwd": work_cwd}},
                {"type": "event_msg", "payload": {"type": "user_message", "message": "Optimize websocket outbox queue"}},
            ],
        )

        lock_a = ducx_home / "thread-writer-locks" / f"{tid_a}.lock"
        lock_b = ducx_home / "thread-writer-locks" / f"{tid_b}.lock"
        lock_sub = ducx_home / "thread-writer-locks" / f"{tid_sub}.lock"
        lock_a.parent.mkdir(parents=True, exist_ok=True)
        lock_a.write_text("", encoding="utf-8")
        lock_b.write_text("", encoding="utf-8")
        lock_sub.write_text("", encoding="utf-8")

        db_path = ducx_home / "state_5.sqlite"
        conn = sqlite3.connect(str(db_path))
        conn.execute(
            """CREATE TABLE threads (
                id TEXT PRIMARY KEY,
                rollout_path TEXT,
                cwd TEXT,
                title TEXT,
                first_user_message TEXT,
                attached_thread_parent_id TEXT,
                created_at REAL,
                updated_at REAL,
                archived INTEGER
            )"""
        )
        now = time.time()
        conn.execute(
            "INSERT INTO threads VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            (tid_a, str(roll_a), work_cwd, "Codex Binder Lock Fix", "Implement lock-based codex binder", "", now, now, 0),
        )
        conn.execute(
            "INSERT INTO threads VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            (tid_b, str(roll_b), work_cwd, "", "Optimize websocket outbox queue", "", now, now, 0),
        )
        conn.execute(
            "INSERT INTO threads VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            (tid_sub, "", work_cwd, "Sub thread", "sub prompt", tid_a, now, now, 0),
        )
        conn.commit()
        conn.close()

        # Process A holds subagent lock + main lock_a (rollout JSONL NOT open!)
        _make_fake_proc(
            proc_root, 41001, 41000, "ducxMax-current", ["/opt/bin/ducxMax-current"],
            start_ticks=8001, fds=[lock_sub, lock_a], env={"CODEX_HOME": str(ducx_home)},
        )
        # Process B holds lock_b in SAME cwd
        _make_fake_proc(
            proc_root, 42001, 42000, "ducxMax-current", ["/opt/bin/ducxMax-current"],
            start_ticks=8002, fds=[lock_b], env={"CODEX_HOME": str(ducx_home)},
        )

        sid, path = detect_live_codex_transcript([41001], proc_root=str(proc_root))
        self.assertEqual(sid, tid_a)
        self.assertEqual(path, os.path.realpath(str(roll_a)))

        snap_a = TerminalProcessSnapshot(
            session="kore-ducx-a", runtime="native-pty", entity_id="ducx-a",
            root_pid=41000, fg_pid=41001, fg_process="ducx", live_cwd=work_cwd,
            descendant_pids=(41000, 41001),
            descendant_commands={41000: ["bash"], 41001: ["/opt/bin/ducxMax-current"]},
            descendant_start_ticks={41001: 8001},
        )
        snap_b = TerminalProcessSnapshot(
            session="kore-ducx-b", runtime="native-pty", entity_id="ducx-b",
            root_pid=42000, fg_pid=42001, fg_process="ducx", live_cwd=work_cwd,
            descendant_pids=(42000, 42001),
            descendant_commands={42000: ["bash"], 42001: ["/opt/bin/ducxMax-current"]},
            descendant_start_ticks={42001: 8002},
        )
        binder = SessionBinder()
        res = binder.resolve_batch([snap_a, snap_b], proc_root=str(proc_root))
        self.assertEqual(res["ducx-a"].detected_provider, "codex")
        self.assertEqual(res["ducx-a"].bound_session_id, tid_a)
        self.assertEqual(res["ducx-a"].first_prompt, "Implement lock-based codex binder")
        self.assertEqual(res["ducx-a"].generated_title, "Codex Binder Lock Fix")
        self.assertEqual(res["ducx-a"].title_source, "llm")

        self.assertEqual(res["ducx-b"].bound_session_id, tid_b)
        self.assertEqual(res["ducx-b"].first_prompt, "Optimize websocket outbox queue")
        self.assertEqual(res["ducx-b"].title_source, "first_prompt")

        # Also test `ducx resume <tid_b>` cmdline binding with no open FDs
        snap_resume = PaneProcessSnapshot(
            session="kore-ducx-res", pane_id="%9", pane_pid=43000, command="ducx",
            live_cwd=work_cwd, title="ducx",
            descendant_pids=(43000, 43001),
            descendant_commands={43000: ["bash"], 43001: ["ducx", "resume", tid_b]},
        )
        with mock.patch.dict(os.environ, {"CODEX_HOME": str(ducx_home)}):
            b_res = resolve_pane_binding("kore-ducx-res", snapshot=snap_resume, proc_root=str(proc_root))
        self.assertEqual(b_res.provider, "codex")
        self.assertEqual(b_res.provider_session_id, tid_b)
        self.assertEqual(b_res.source, "proc_cmdline")
        self.assertEqual(b_res.transcript_path, os.path.realpath(str(roll_b)))


class TestFirstPromptAndTitleGenerator(unittest.TestCase):
    def setUp(self) -> None:
        self.td = tempfile.TemporaryDirectory()
        self.tmp = Path(self.td.name)
        clear_prompt_cache()
        register_title_generator(None)

    def tearDown(self) -> None:
        register_title_generator(None)
        clear_prompt_cache()
        self.td.cleanup()

    def test_first_prompt_extraction_all_four_providers_and_structured(self) -> None:
        # 1. Claude: skips isMeta, tool_result, XML wrappers
        claude_p = self.tmp / "claude.jsonl"
        _write_jsonl(
            claude_p,
            [
                {"type": "user", "isMeta": True, "message": {"content": "Meta wrapper"}},
                {"type": "user", "message": {"content": [{"type": "tool_result", "content": "ok"}]}},
                {
                    "type": "user",
                    "message": {
                        "content": "<system-reminder>Secret rules</system-reminder>\nRefactor auth middleware safely"
                    },
                },
            ],
        )
        self.assertEqual(extract_first_prompt("claude", str(claude_p)), "Refactor auth middleware safely")

        # Claude queue-operation fallback
        claude_q = self.tmp / "claude_q.jsonl"
        _write_jsonl(
            claude_q,
            [{"type": "queue-operation", "operation": "enqueue", "content": "Queued prompt hello"}],
        )
        self.assertEqual(extract_first_prompt("claude", str(claude_q)), "Queued prompt hello")

        # 2. Codex JSONL: skips AGENTS.md in response_item, picks event_msg.user_message
        codex_p = self.tmp / "rollout-2026-12-16T00-00-00-abc.jsonl"
        _write_jsonl(
            codex_p,
            [
                {"type": "response_item", "payload": {"role": "user", "content": "# AGENTS.md instructions\nRules"}},
                {"type": "event_msg", "payload": {"type": "user_message", "message": "Add unit tests for parser"}},
            ],
        )
        self.assertEqual(extract_first_prompt("codex", str(codex_p)), "Add unit tests for parser")
        self.assertEqual(extract_first_prompt("ducx", str(codex_p)), "Add unit tests for parser")

        # 3. AGY: unwraps <USER_REQUEST>, strips <ADDITIONAL_METADATA>
        agy_p = self.tmp / "transcript.jsonl"
        _write_jsonl(
            agy_p,
            [
                {
                    "type": "USER_INPUT",
                    "source": "USER_EXPLICIT",
                    "content": "<ADDITIONAL_METADATA>os=linux</ADDITIONAL_METADATA><USER_REQUEST>Investigate latency spike</USER_REQUEST>",
                }
            ],
        )
        self.assertEqual(extract_first_prompt("agy", str(agy_p)), "Investigate latency spike")

        # 4. ACP generic + Structured meta.json
        acp_p = self.tmp / "acp.jsonl"
        _write_jsonl(acp_p, [{"role": "user", "content": "Generate OpenAPI client"}])
        self.assertEqual(extract_first_prompt("acp", str(acp_p)), "Generate OpenAPI client")

        struct_meta = self.tmp / "meta.json"
        struct_meta.write_text(
            json.dumps({"first_prompt": "Design multi-host relay", "title": "Relay Design"}),
            encoding="utf-8",
        )
        fp, nt = extract_prompt_and_title("structured", str(struct_meta))
        self.assertEqual(fp, "Design multi-host relay")
        self.assertEqual(nt, "Relay Design")

    def test_title_generator_priority_user_gt_llm_gt_first_prompt_gt_cwd(self) -> None:
        # Priority 1: user beats everything
        title, src = resolve_display_title(
            user_title="My Custom Tab",
            llm_title="LLM Summary",
            native_title="Native Title",
            first_prompt="First prompt text",
            cwd="/work/project-alpha",
        )
        self.assertEqual((title, src), ("My Custom Tab", "user"))

        # Priority 2: llm beats native_title, first_prompt, cwd
        title, src = resolve_display_title(
            llm_title="LLM Summary",
            native_title="Native Title",
            first_prompt="First prompt text",
            cwd="/work/project-alpha",
        )
        self.assertEqual((title, src), ("LLM Summary", "llm"))

        # Priority 2b: native_title maps to llm tier
        title, src = resolve_display_title(
            native_title="Native Title",
            first_prompt="First prompt text",
            cwd="/work/project-alpha",
        )
        self.assertEqual((title, src), ("Native Title", "llm"))

        # Priority 3: first_prompt beats cwd
        title, src = resolve_display_title(
            first_prompt="Fix flaky database pool",
            cwd="/work/project-alpha",
        )
        self.assertEqual((title, src), ("Fix flaky database pool", "first_prompt"))

        # Priority 4: cwd basename fallback
        title, src = resolve_display_title(cwd="/work/project-alpha")
        self.assertEqual((title, src), ("project-alpha", "cwd"))

        # Pluggable TitleGenerator invoked by SessionBinder when enabled
        called: list[dict[str, str]] = []

        def fake_llm_gen(*, provider: str, first_prompt: str, cwd: str, session_id: str = "") -> str:
            called.append({"provider": provider, "first_prompt": first_prompt, "cwd": cwd})
            return "Auth Middleware Refactor"

        register_title_generator(fake_llm_gen)
        claude_home = self.tmp / ".claude"
        work_cwd = str(self.tmp / "svc")
        Path(work_cwd).mkdir(parents=True, exist_ok=True)
        slug = os.path.realpath(work_cwd).replace("/", "-")
        sid = "99990000-0000-0000-0000-000000000001"
        _write_jsonl(
            claude_home / "projects" / slug / f"{sid}.jsonl",
            [{"type": "user", "message": {"content": "Refactor auth middleware"}}],
        )
        (claude_home / "sessions").mkdir(parents=True, exist_ok=True)
        (claude_home / "sessions" / "7701.json").write_text(
            json.dumps({"pid": 7701, "sessionId": sid, "cwd": work_cwd}),
            encoding="utf-8",
        )
        snap = TerminalProcessSnapshot(
            session="kore-t-gen1", runtime="native-pty", entity_id="ent-gen1",
            root_pid=7700, fg_pid=7701, fg_process="claude", live_cwd=work_cwd,
            descendant_pids=(7700, 7701),
            descendant_commands={7700: ["bash"], 7701: ["claude"]},
        )
        res = SessionBinder().resolve_batch(
            [snap], claude_home=str(claude_home), proc_root="", use_title_generator=True
        )
        self.assertEqual(res["ent-gen1"].generated_title, "Auth Middleware Refactor")
        self.assertEqual(res["ent-gen1"].title_source, "llm")
        self.assertEqual(len(called), 1)


class TestNativePtyHooksAndPaneTap(unittest.TestCase):
    def setUp(self) -> None:
        self.td = tempfile.TemporaryDirectory()
        self.tmp = Path(self.td.name)

    def tearDown(self) -> None:
        self.td.cleanup()

    def test_native_pty_hook_without_tmux_writes_state_with_hook_pid(self) -> None:
        rdir = self.tmp / "runtime"
        with mock.patch.dict(
            os.environ,
            {
                "KORE_RUNTIME_DIR": str(rdir),
                "KORE_BACKEND": "native-pty",
                "KORE_PTY_NAME": "kore-t-11223344",
                "KORE_ENTITY_ID": "ent-pty-1",
                "TMUX": "",
                "TMUX_PANE": "",
            },
            clear=False,
        ):
            agent_mod = _load_module("test_kore_agent_hook", "kore-agent.py")
            payload = {
                "hook_event_name": "UserPromptSubmit",
                "session_id": "sid-pty-77",
                "transcript_path": "/tmp/fake/.claude/projects/-work/sid-pty-77.jsonl",
                "cwd": "/work",
            }
            with mock.patch.object(sys, "stdin", io.StringIO(json.dumps(payload))):
                agent_mod._hook_work("UserPromptSubmit")

        state_file = rdir / "agent-state" / "kore-t-11223344.json"
        self.assertTrue(state_file.is_file(), "native-pty hook must write agent-state without TMUX")
        rec = json.loads(state_file.read_text(encoding="utf-8"))
        self.assertEqual(rec["state"], "busy")
        self.assertEqual(rec["backend"], "native-pty")
        self.assertEqual(rec["entity_id"], "ent-pty-1")
        self.assertEqual(rec["provider_session_id"], "sid-pty-77")
        expected_pid, expected_ticks = agent_mod._resolve_hook_ancestor_pid()
        self.assertEqual(rec["hook_pid"], expected_pid)
        self.assertEqual(rec.get("hook_pid_start_ticks", 0), expected_ticks)
        self.assertGreater(rec.get("hook_pid_start_ticks", 0), 0)

    def test_panetap_preserves_alt0_ink_redraw_during_initial_attach(self) -> None:
        agent_mod = _load_module("test_kore_agent_tap", "kore-agent.py")
        tap = agent_mod.PaneTap("kore-ink", 200, 1024 * 1024)

        def fake_tmux(*args: str, timeout: int = 20):
            if ";" in args:
                # Atomic chained capture-pane ; display-message
                fmt = args[-1]
                sentinel = fmt.split()[0]
                out = b"line1\nline2\n" + f"{sentinel} %1 80 24 0 2 0 1 0 0 0\n".encode("ascii")
                return 0, out, b""
            return 0, b"%1 80 24 0 2 0 1 0 0 0\n", b""

        tap._tmux = fake_tmux  # type: ignore[method-assign]
        paint, pr = tap._paint_with_probe(hist=True)
        self.assertIsNotNone(pr)
        self.assertTrue(paint.startswith(b"\x1b[?2026h"))
        self.assertTrue(paint.endswith(b"\x1b[?2026l"))

        # Verify start() keeps live alt=0 Ink CSI redraw chunks arriving during capture
        class DummyProc:
            pid = 99999
            stdout = None

            def terminate(self) -> None:
                pass

        with mock.patch("subprocess.Popen", return_value=DummyProc()), mock.patch(
            "threading.Thread.start", return_value=None
        ):
            orig_paint_with_probe = tap._paint_with_probe

            def paint_and_inject(pr_in=None, hist=False):
                res = orig_paint_with_probe(pr_in, hist=hist)
                # Inject a live alt=0 Ink redraw chunk mid-capture
                tap._attach_chunks.append((time.monotonic(), b"\x1b[2A\x1b[2KUpdated Ink status"))
                return res

            tap._paint_with_probe = paint_and_inject  # type: ignore[method-assign]
            started = tap.start()
            self.assertTrue(started["ok"])
            self.assertIn(b"Updated Ink status", bytes(tap.buf))


class TestNodeRuntimeAndBridgeNativePtyIntegration(unittest.TestCase):
    def setUp(self) -> None:
        self.td = tempfile.TemporaryDirectory()
        self.tmp = Path(self.td.name)
        clear_prompt_cache()

    def tearDown(self) -> None:
        clear_prompt_cache()
        self.td.cleanup()

    def test_node_runtime_chat_history_and_permission_on_native_pty(self) -> None:
        claude_home = self.tmp / ".claude"
        work_cwd = str(self.tmp / "pty-work")
        Path(work_cwd).mkdir(parents=True, exist_ok=True)
        slug = os.path.realpath(work_cwd).replace("/", "-")
        sid = "dddd4444-5555-6666-7777-888888888888"
        tpath = claude_home / "projects" / slug / f"{sid}.jsonl"
        _write_jsonl(
            tpath,
            [
                {"type": "user", "uuid": "u1", "message": {"content": "Run native-pty chat check"}},
                {"type": "assistant", "uuid": "a1", "message": {"content": [{"type": "text", "text": "All green!"}]}},
            ],
        )

        fake_snap = TerminalProcessSnapshot(
            session="kore-t-pty1",
            runtime="native-pty",
            entity_id="ent-pty-99",
            root_pid=61000,
            fg_pid=61001,
            fg_process="claude",
            live_cwd=work_cwd,
            descendant_pids=(61000, 61001),
            descendant_commands={61000: ["bash"], 61001: ["claude"]},
        )
        (claude_home / "sessions").mkdir(parents=True, exist_ok=True)
        (claude_home / "sessions" / "61001.json").write_text(
            json.dumps({"pid": 61001, "sessionId": sid, "cwd": work_cwd}),
            encoding="utf-8",
        )

        written_payloads: list[bytes] = []

        def fake_pty_write(params: dict[str, Any]) -> dict[str, Any]:
            written_payloads.append(base64.b64decode(params["data_b64"]))
            return {"ok": True, "sent_bytes": len(written_payloads[-1])}

        with mock.patch.dict(os.environ, {"CLAUDE_CONFIG_DIR": str(claude_home), "KORE_RUNTIME_DIR": str(self.tmp / "rt")}), \
             mock.patch.object(node_runtime, "pty_has", return_value=True), \
             mock.patch.object(node_runtime, "inspect_pty_session", return_value=fake_snap), \
             mock.patch.object(node_runtime, "_find_structured", return_value=None), \
             mock.patch.object(
                 node_runtime,
                 "pty_read",
                 return_value={"ok": True, "text": "· Thinking… (3s)\nDo you want to proceed?\n❯ 1. Yes\n  2. No\n"},
             ), \
             mock.patch.object(node_runtime, "pty_write", side_effect=fake_pty_write):
            hist = node_runtime.chat_history({"session": "kore-t-pty1", "limit": 20})
            self.assertTrue(hist["ok"], hist)
            self.assertEqual(hist["runtime"], "native-pty")
            self.assertTrue(hist["transcript_bound"])
            self.assertEqual(hist["provider"], "claude")
            self.assertEqual(hist["bound_session_id"], sid)
            self.assertEqual(hist["binding_confidence"], "fd")
            self.assertEqual(hist["first_prompt"], "Run native-pty chat check")
            self.assertEqual(hist["status"], "waiting")
            self.assertIsNotNone(hist["prompt_screen"])
            self.assertGreaterEqual(len(hist["events"]), 2)

            # Permission action on native-pty writes directly to PTY (not tmux!)
            perm_res = node_runtime.chat_permission({
                "session": "kore-t-pty1",
                "request_id": "pty-screen",
                "option_id": "1",
            })
            self.assertTrue(perm_res["ok"])
            self.assertEqual(written_payloads, [b"1"])

    def test_kore_bridge_list_surfaces_unified_binder_fields_on_native_pty(self) -> None:
        bridge = _load_module("test_kore_bridge_binder", "kore-bridge.py")
        fake_extra = {
            "ok": True,
            "structured": [],
            "native_pty": [
                {
                    "name": "kore-t-deadbeef",
                    "status": "running",
                    "provider": "claude",
                    "detected_provider": "claude",
                    "fg_process": "claude",
                    "fg_pid": 9101,
                    "cwd": "/work/app",
                    "live_cwd": "/work/app/sub",
                    "bound_session_id": "sid-live-1",
                    "bound_transcript_path": "/tmp/fake/.claude/projects/-work/sid-live-1.jsonl",
                    "binding_confidence": "fd",
                    "binding_source": "proc_session_file",
                    "binding_verified": True,
                    "first_prompt": "Fix build pipeline",
                    "generated_title": "Fix build pipeline",
                    "title_source": "first_prompt",
                    "has_transcript": True,
                    "chat_capable": True,
                    "state": "busy",
                    "entity_id": "ent-pty-live",
                }
            ],
        }
        with mock.patch.object(bridge, "sh", return_value={"stdout": "NONE\n", "stderr": "", "rc": 0}), \
             mock.patch.object(bridge, "node_runtime_call", return_value=fake_extra), \
             mock.patch.object(bridge, "load_registry", return_value={}), \
             mock.patch.object(bridge, "job_map", return_value={"127.0.0.1": {"job_name": "", "gpus": 0}}):
            res = bridge.kore_list(node_ip="127.0.0.1", with_summary=False)
        self.assertTrue(res["ok"])
        self.assertEqual(res["session_count"], 1)
        row = res["sessions"][0]
        self.assertEqual(row["runtime"], "native-pty")
        self.assertEqual(row["detected_provider"], "claude")
        self.assertEqual(row["fg_process"], "claude")
        self.assertEqual(row["fg_pid"], 9101)
        self.assertEqual(row["live_cwd"], "/work/app/sub")
        self.assertEqual(row["bound_session_id"], "sid-live-1")
        self.assertEqual(row["binding_confidence"], "fd")
        self.assertEqual(row["first_prompt"], "Fix build pipeline")
        self.assertEqual(row["generated_title"], "Fix build pipeline")
        self.assertEqual(row["title_source"], "first_prompt")
        self.assertTrue(row["has_transcript"])
        self.assertEqual(row["state"], "busy")
        self.assertEqual(row["command"], "claude")


class TestNetworkSqliteAndLocalSsdPreference(unittest.TestCase):
    def setUp(self) -> None:
        self.td = tempfile.TemporaryDirectory()
        self.tmp = Path(self.td.name)
        clear_mounts_cache()

    def tearDown(self) -> None:
        clear_mounts_cache()
        self.td.cleanup()

    def test_network_mount_detection_and_immutable_sqlite_uri(self) -> None:
        local_root = self.tmp / "local_ssd"
        net_root = self.tmp / "shared_net"
        local_sub = net_root / "fast_local_sub"
        local_root.mkdir(parents=True)
        net_root.mkdir(parents=True)
        local_sub.mkdir(parents=True)

        fake_mounts = self.tmp / "mounts"
        fake_mounts.write_text(
            "\n".join([
                f"/dev/nvme0n1 {os.path.realpath(str(local_root))} ext4 rw,relatime 0 0",
                f"filer:/vol {os.path.realpath(str(net_root))} nfs rw,vers=3,nolock 0 0",
                f"tmpfs {os.path.realpath(str(local_sub))} tmpfs rw 0 0",
            ]) + "\n",
            encoding="utf-8",
        )

        # Longest-prefix mount matching
        self.assertFalse(is_network_filesystem(str(local_root / "a.db"), mounts_path=str(fake_mounts)))
        self.assertTrue(is_network_filesystem(str(net_root / "a.db"), mounts_path=str(fake_mounts)))
        self.assertFalse(is_network_filesystem(str(local_sub / "a.db"), mounts_path=str(fake_mounts)))

        # URL quoting + immutable=1 on network mount, plain mode=ro on local mount
        net_db_special = net_root / "dir with #hash" / "state_5.sqlite"
        net_db_special.parent.mkdir(parents=True)
        uri_net = build_sqlite_ro_uri(str(net_db_special), mounts_path=str(fake_mounts))
        self.assertTrue(uri_net.startswith("file:"))
        self.assertIn("%23hash", uri_net)
        self.assertIn("%20", uri_net)
        self.assertTrue(uri_net.endswith("?mode=ro&immutable=1"), uri_net)

        local_db = local_root / "state_5.sqlite"
        uri_local = build_sqlite_ro_uri(str(local_db), mounts_path=str(fake_mounts))
        self.assertTrue(uri_local.endswith("?mode=ro"), uri_local)
        self.assertNotIn("immutable=1", uri_local)

        # Verify _open_sqlite_ro actually reads a real WAL-mode DB via immutable=1 without error
        conn = sqlite3.connect(str(net_db_special))
        conn.execute("PRAGMA journal_mode=WAL")
        conn.execute("CREATE TABLE threads (id TEXT PRIMARY KEY, title TEXT)")
        conn.execute("INSERT INTO threads VALUES ('t1', 'Safe Network Read')")
        conn.commit()
        conn.close()

        ro_conn = _open_sqlite_ro(str(net_db_special), mounts_path=str(fake_mounts))
        self.assertIsNotNone(ro_conn)
        assert ro_conn is not None
        try:
            row = ro_conn.execute("SELECT title FROM threads WHERE id = 't1'").fetchone()
            self.assertEqual(row["title"], "Safe Network Read")
        finally:
            ro_conn.close()

    def test_local_ssd_homes_preferred_and_skip_gpfs_sqlite_when_local_exists(self) -> None:
        local_home = self.tmp / "hot_ssd" / "home"
        gpfs_home = self.tmp / "cluster_shared" / "home"
        (local_home / ".codex").mkdir(parents=True)
        (local_home / ".gemini" / "antigravity-cli").mkdir(parents=True)
        (gpfs_home / ".codex").mkdir(parents=True)
        (gpfs_home / ".gemini" / "antigravity-cli").mkdir(parents=True)

        # Create SQLite DBs in BOTH local SSD and simulated GPFS/NFS mount
        (local_home / ".codex" / "state_5.sqlite").write_bytes(b"")
        (gpfs_home / ".codex" / "state_5.sqlite").write_bytes(b"")
        (local_home / ".gemini" / "antigravity-cli" / "conversation_summaries.db").write_bytes(b"")
        (gpfs_home / ".gemini" / "antigravity-cli" / "conversation_summaries.db").write_bytes(b"")

        fake_mounts = self.tmp / "mounts"
        fake_mounts.write_text(
            "\n".join([
                f"/dev/nvme0n1 {os.path.realpath(str(self.tmp / 'hot_ssd'))} ext4 rw 0 0",
                f"filer:/shared {os.path.realpath(str(self.tmp / 'cluster_shared'))} gpfs rw 0 0",
            ]) + "\n",
            encoding="utf-8",
        )

        env_patch = {
            "HOME": str(local_home),
            "DSHOK_HOT_ROOT": str(self.tmp / "hot_ssd"),
            "DSHOK_HOME": str(gpfs_home),
            "DSHOK_GPFS_HOME": str(gpfs_home),
            "CODEX_HOME": str(local_home / ".codex"),
        }
        real_local_codex = os.path.realpath(str(local_home / ".codex"))
        real_gpfs_codex = os.path.realpath(str(gpfs_home / ".codex"))
        real_local_agy = os.path.realpath(str(local_home / ".gemini" / "antigravity-cli"))
        real_gpfs_agy = os.path.realpath(str(gpfs_home / ".gemini" / "antigravity-cli"))

        with mock.patch.dict(os.environ, env_patch, clear=False):
            # 1. _proc_homes places local SSD strictly before GPFS
            homes = _proc_homes((), mounts_path=str(fake_mounts))
            self.assertLess(
                homes.index(os.path.realpath(str(local_home))),
                homes.index(os.path.realpath(str(gpfs_home))),
            )

            # 2. When local SSD DB exists, for_sqlite=True SKIPS GPFS DBs completely!
            codex_sql_dirs = _codex_home_dirs(for_sqlite=True, mounts_path=str(fake_mounts))
            self.assertIn(real_local_codex, codex_sql_dirs)
            self.assertNotIn(real_gpfs_codex, codex_sql_dirs)

            agy_sql_dirs = _agy_home_dirs(for_sqlite=True, mounts_path=str(fake_mounts))
            self.assertIn(real_local_agy, agy_sql_dirs)
            self.assertNotIn(real_gpfs_agy, agy_sql_dirs)

            # 3. When target transcript explicitly lives on GPFS, its GPFS home IS prioritized!
            gpfs_tp = str(gpfs_home / ".gemini" / "antigravity-cli" / "brain" / "c1" / "transcript.jsonl")
            agy_gpfs_dirs = _agy_home_dirs(
                transcript_path=gpfs_tp,
                for_sqlite=True,
                mounts_path=str(fake_mounts),
            )
            self.assertEqual(agy_gpfs_dirs[0], real_gpfs_agy)


class TestAuditDefectRegressions(unittest.TestCase):
    """Targeted regression tests for P0/P1/P2 SessionBinder, Driver, node_runtime, and bridge fixes."""

    def setUp(self) -> None:
        self.td = tempfile.TemporaryDirectory()
        self.tmp = Path(self.td.name)
        clear_prompt_cache()
        clear_mounts_cache()

    def tearDown(self) -> None:
        clear_prompt_cache()
        clear_mounts_cache()
        self.td.cleanup()

    def test_p0_2_partial_resolve_batch_preserves_other_live_claims_and_evicts_dead_pids(self) -> None:
        proc_root = self.tmp / "proc"
        _write_proc_btime(proc_root)
        claude_home = self.tmp / ".claude"
        cwd_a = str(self.tmp / "proj_a")
        cwd_b = str(self.tmp / "proj_b")
        Path(cwd_a).mkdir(parents=True)
        Path(cwd_b).mkdir(parents=True)
        sid_a = "aaaa0010-0000-0000-0000-000000000001"
        sid_b = "bbbb0020-0000-0000-0000-000000000002"
        slug_a = os.path.realpath(cwd_a).replace("/", "-")
        slug_b = os.path.realpath(cwd_b).replace("/", "-")
        _write_jsonl(claude_home / "projects" / slug_a / f"{sid_a}.jsonl", [{"type": "user", "message": {"content": "A"}}])
        _write_jsonl(claude_home / "projects" / slug_b / f"{sid_b}.jsonl", [{"type": "user", "message": {"content": "B"}}])
        (claude_home / "sessions").mkdir(parents=True, exist_ok=True)
        _make_fake_proc(proc_root, 11001, 11000, "claude", ["claude"], start_ticks=1001)
        _make_fake_proc(proc_root, 12001, 12000, "claude", ["claude"], start_ticks=1002)
        (claude_home / "sessions" / "11001.json").write_text(
            json.dumps({"pid": 11001, "sessionId": sid_a, "cwd": cwd_a, "procStart": "1001"}), encoding="utf-8"
        )
        (claude_home / "sessions" / "12001.json").write_text(
            json.dumps({"pid": 12001, "sessionId": sid_b, "cwd": cwd_b, "procStart": "1002"}), encoding="utf-8"
        )
        snap_a = TerminalProcessSnapshot(
            session="kore-a", runtime="tmux", entity_id="tmux:kore-a",
            root_pid=11000, fg_pid=11001, fg_process="claude", live_cwd=cwd_a,
            descendant_pids=(11000, 11001), descendant_commands={11000: ["bash"], 11001: ["claude"]},
            descendant_start_ticks={11001: 1001},
        )
        snap_b = TerminalProcessSnapshot(
            session="kore-b", runtime="native-pty", entity_id="ent-pty-b",
            root_pid=12000, fg_pid=12001, fg_process="claude", live_cwd=cwd_b,
            descendant_pids=(12000, 12001), descendant_commands={12000: ["bash"], 12001: ["claude"]},
            descendant_start_ticks={12001: 1002},
        )
        binder = SessionBinder()
        binder.resolve_batch([snap_a, snap_b], claude_home=str(claude_home), proc_root=str(proc_root))
        self.assertIsNotNone(binder.claims.owner_of(f"claude:{sid_a}"))
        self.assertIsNotNone(binder.claims.owner_of(f"claude:{sid_b}"))

        # Partial batch with full_universe=False must NOT evict live ent-pty-b!
        binder.resolve_batch(
            [snap_a], claude_home=str(claude_home), proc_root=str(proc_root), full_universe=False
        )
        self.assertIsNotNone(binder.claims.owner_of(f"claude:{sid_b}"))

        # Once PID 12001 dies, even full_universe=False evicts its dead PID claim!
        (proc_root / "12001" / "stat").unlink()
        binder.resolve_batch(
            [snap_a], claude_home=str(claude_home), proc_root=str(proc_root), full_universe=False
        )
        self.assertIsNone(binder.claims.owner_of(f"claude:{sid_b}"))

        # Verify list_bound_terminals passes full_universe=False for partial runtime queries
        seen_full: list[bool] = []

        class _FakeBinder:
            def resolve_batch(self, snaps, **kwargs):
                seen_full.append(bool(kwargs.get("full_universe", True)))
                return {}

        with mock.patch.object(node_runtime, "get_node_session_binder", return_value=_FakeBinder()), \
             mock.patch.object(node_runtime, "_collect_local_tmux_snapshots", return_value=[]), \
             mock.patch.object(node_runtime, "pty_list", return_value={"ok": True, "sessions": []}), \
             mock.patch.object(node_runtime, "_read_all_hook_bindings", return_value={}):
            node_runtime.list_bound_terminals({"include_tmux": True, "include_pty": False})
            node_runtime.list_bound_terminals({"include_tmux": False, "include_pty": True})
            node_runtime.list_bound_terminals({"include_tmux": True, "include_pty": True})
        self.assertEqual(seen_full, [False, False, True])

    def test_p0_7_p1_8_node_runtime_pty_ops_auto_start_false_dispatch_and_errors(self) -> None:
        # 1. pty_kill without running daemon never auto-starts and returns ok=False, killed=False
        with mock.patch.object(node_runtime, "_pty_sock_exists", return_value=False), \
             mock.patch.object(node_runtime, "NativePtyClient") as mock_cli:
            res = node_runtime.pty_kill({"session": "kore-missing"})
            self.assertFalse(res["ok"])
            self.assertFalse(res["killed"])
            mock_cli.assert_not_called()

        # 2. All non-create ops pass auto_start=False; pty_kill honors False from client.kill
        init_kwargs: list[dict[str, Any]] = []
        rpc_calls: list[dict[str, Any]] = []

        class _RecordingClient:
            def __init__(self, runtime_dir: str = "", **kw: Any) -> None:
                init_kwargs.append({"runtime_dir": runtime_dir, **kw})

            def kill(self, name: str) -> bool:
                return name == "kore-exists"

            def kill_many(self, names: list[str], *, remove: bool = True) -> dict[str, bool]:
                return {n: (n == "kore-exists") for n in names}

            def info(self, name: str) -> dict[str, Any] | None:
                return {"name": name, "status": "running"} if name == "kore-exists" else None

            def recovery_snapshot(self, name: str, *, compress: bool = True, fmt: str = "wire") -> dict[str, Any]:
                return {"ok": True, "session": name, "recovery": True, "compress": compress, "format": fmt}

            def snapshot(self, name: str, *, compress: bool = True, fmt: str = "wire") -> dict[str, Any]:
                return {"ok": True, "session": name, "scrollback": "full"}

            def _rpc(self, req: dict[str, Any], timeout: float = 5.0) -> dict[str, Any]:
                rpc_calls.append(req)
                return {"ok": True, "req": req}

            def list_sessions(self) -> list[dict[str, Any]]:
                raise RuntimeError("daemon busy")

        with mock.patch.object(node_runtime, "_pty_sock_exists", return_value=True), \
             mock.patch.object(node_runtime, "NativePtyClient", _RecordingClient):
            k_miss = node_runtime.dispatch("pty_kill", {"session": "kore-nope"})
            self.assertFalse(k_miss["ok"])
            self.assertFalse(k_miss["killed"])

            k_hit = node_runtime.dispatch("pty_kill", {"session": "kore-exists"})
            self.assertTrue(k_hit["ok"])
            self.assertTrue(k_hit["killed"])

            km = node_runtime.dispatch("pty_kill_many", {"sessions": ["kore-exists", "kore-nope"]})
            self.assertTrue(km["ok"])
            self.assertEqual(km["results"], {"kore-exists": True, "kore-nope": False})

            inf_ok = node_runtime.dispatch("pty_info", {"session": "kore-exists"})
            self.assertTrue(inf_ok["ok"])
            self.assertEqual(inf_ok["session"]["name"], "kore-exists")
            self.assertFalse(node_runtime.dispatch("pty_info", {"session": "kore-nope"})["ok"])

            rec = node_runtime.dispatch("pty_recovery_snapshot", {"session": "kore-exists"})
            self.assertTrue(rec["ok"])
            self.assertTrue(rec["recovery"])

            # pty_snapshot with include_scrollback=False forwards include_scrollback=False via RPC
            snap_no_sb = node_runtime.dispatch(
                "pty_snapshot", {"session": "kore-exists", "include_scrollback": False}
            )
            self.assertTrue(snap_no_sb["ok"])
            self.assertTrue(any(r.get("op") == "pty_snapshot" and r.get("include_scrollback") is False for r in rpc_calls))

            # pty_list returns ok=False on RPC/busy error (never ok=True empty list!)
            lst = node_runtime.dispatch("pty_list", {})
            self.assertFalse(lst["ok"])
            self.assertEqual(lst["sessions"], [])
            self.assertIn("daemon busy", lst["error"])

        self.assertTrue(init_kwargs)
        for kw in init_kwargs:
            self.assertIs(kw.get("auto_start"), False, f"expected auto_start=False, got {kw}")

    def test_p1_2_claim_eviction_zero_ticks_cmdline_ticks_and_unbound_or_provider_switch_release(self) -> None:
        proc_root = self.tmp / "proc"
        _write_proc_btime(proc_root)

        # 1. evict_stale evicts dead PID even when agent_start_ticks == 0
        table = ExclusiveClaimTable()
        table.claim(ClaimEntry("claude:s-dead", "ent-1", "s1", 77777, 0, "cmdline", 35, time.time(), "/tmp/x.jsonl"))
        self.assertEqual(table.evict_stale({"ent-1"}, proc_root=str(proc_root)), 1)
        self.assertIsNone(table.owner_of("claude:s-dead"))

        # 2. bind_from_cmdline falls back to read_pid_start_ticks(pid, proc_root=proc_root)
        claude_home = self.tmp / ".claude"
        work_cwd = str(self.tmp / "work_cmd")
        Path(work_cwd).mkdir(parents=True)
        sid = "cccc0001-0000-0000-0000-000000000001"
        slug = os.path.realpath(work_cwd).replace("/", "-")
        _write_jsonl(claude_home / "projects" / slug / f"{sid}.jsonl", [{"type": "user", "message": {"content": "Hi"}}])
        _make_fake_proc(proc_root, 22001, 22000, "claude", ["claude", "--resume", sid], start_ticks=445566)
        snap = TerminalProcessSnapshot(
            session="kore-c1", runtime="native-pty", entity_id="ent-c1",
            root_pid=22000, fg_pid=22001, fg_process="claude", live_cwd=work_cwd,
            descendant_pids=(22000, 22001),
            descendant_commands={22000: ["bash"], 22001: ["claude", "--resume", sid]},
            descendant_start_ticks={},  # intentionally empty -> must read from proc_root!
        )
        binder = SessionBinder()
        res = binder.resolve_batch([snap], claude_home=str(claude_home), proc_root=str(proc_root))
        self.assertEqual(res["ent-c1"].bound_session_id, sid)
        self.assertEqual(res["ent-c1"].agent_start_ticks, 445566)
        self.assertEqual(binder.claims.owner_of(f"claude:{sid}").agent_start_ticks, 445566)  # type: ignore[union-attr]

        # 3. Switching provider on same entity releases old provider's claim
        _make_fake_proc(proc_root, 22002, 22000, "codex", ["codex"], start_ticks=445577)
        snap_switched = TerminalProcessSnapshot(
            session="kore-c1", runtime="native-pty", entity_id="ent-c1",
            root_pid=22000, fg_pid=22002, fg_process="codex", live_cwd=work_cwd,
            descendant_pids=(22000, 22002),
            descendant_commands={22000: ["bash"], 22002: ["codex"]},
        )
        res2 = binder.resolve_batch([snap_switched], claude_home=str(claude_home), proc_root=str(proc_root))
        self.assertEqual(res2["ent-c1"].detected_provider, "codex")
        self.assertEqual(res2["ent-c1"].bound_session_id, "")
        self.assertIsNone(binder.claims.owner_of(f"claude:{sid}"))

    def test_p1_3_historical_transcript_requires_screen_verification_when_older_than_agent_start(self) -> None:
        proc_root = self.tmp / "proc"
        now = time.time()
        btime = int(now - 1000)
        _write_proc_btime(proc_root, btime=btime)
        claude_home = self.tmp / ".claude"
        work_cwd = str(self.tmp / "hist_proj")
        Path(work_cwd).mkdir(parents=True)
        slug = os.path.realpath(work_cwd).replace("/", "-")
        sid = "eeee0001-0000-0000-0000-000000000001"
        old_file = claude_home / "projects" / slug / f"{sid}.jsonl"
        _write_jsonl(
            old_file,
            [
                {"type": "user", "message": {"content": "Investigate historical billing regression token_hist_99"}},
                {"type": "assistant", "message": {"content": [{"type": "text", "text": "Checking token_hist_99 details"}]}},
            ],
        )
        # Set file mtime to 500s ago; agent started 10s ago (mtime << agent_start_epoch - 5.0)
        old_ts = now - 500.0
        os.utime(old_file, (old_ts, old_ts))
        clk = float(os.sysconf("SC_CLK_TCK"))
        start_ticks = int((now - 10.0 - btime) * clk)
        _make_fake_proc(proc_root, 33001, 33000, "claude", ["claude"], start_ticks=start_ticks)

        snap = TerminalProcessSnapshot(
            session="kore-hist", runtime="native-pty", entity_id="ent-hist",
            root_pid=33000, fg_pid=33001, fg_process="claude", live_cwd=work_cwd,
            descendant_pids=(33000, 33001),
            descendant_commands={33000: ["bash"], 33001: ["claude"]},
            descendant_start_ticks={33001: start_ticks},
        )
        # Without screen text -> MUST NOT blindly bind pre-existing historical transcript!
        binder = SessionBinder()
        res_blind = binder.resolve_batch([snap], claude_home=str(claude_home), proc_root=str(proc_root))
        self.assertEqual(res_blind["ent-hist"].bound_session_id, "")
        self.assertEqual(res_blind["ent-hist"].binding_source, "unbound")

        # With matching screen text -> binds cleanly via screen_verified_cwd!
        res_screen = binder.resolve_batch(
            [snap],
            screen_texts={"ent-hist": "Checking token_hist_99 details\nInvestigate historical billing regression token_hist_99"},
            claude_home=str(claude_home),
            proc_root=str(proc_root),
        )
        self.assertEqual(res_screen["ent-hist"].bound_session_id, sid)
        self.assertEqual(res_screen["ent-hist"].binding_source, "screen_verified_cwd")
        self.assertTrue(res_screen["ent-hist"].binding_verified)

    def test_p1_4_pty_permission_synonyms(self) -> None:
        sent: list[bytes] = []

        def fake_pty_write(params: dict[str, Any]) -> dict[str, Any]:
            sent.append(base64.b64decode(params["data_b64"]))
            return {"ok": True, "sent_bytes": len(sent[-1])}

        expected = {
            "allow": b"1",
            "approve": b"1",
            "allow_once": b"1",
            "allow_always": b"2",
            "accept": b"1",
            "acceptForSession": b"2",
            "acceptAlways": b"2",
            "deny": b"\x1b",
            "reject": b"\x1b",
            "reject_once": b"\x1b",
            "reject_always": b"\x1b",
            "decline": b"\x1b",
            "cancel": b"\x1b",
        }
        with mock.patch.object(node_runtime, "pty_has", return_value=True), \
             mock.patch.object(node_runtime, "_find_structured", return_value=None), \
             mock.patch.object(node_runtime, "pty_write", side_effect=fake_pty_write):
            for decision, exp_bytes in expected.items():
                sent.clear()
                r = node_runtime.chat_permission({
                    "session": "kore-pty-perm",
                    "request_id": "pty-screen",
                    "decision": decision,
                })
                self.assertTrue(r["ok"], f"decision={decision!r} failed: {r}")
                self.assertEqual(sent, [exp_bytes], f"decision={decision!r}")

    def test_p1_6_mounts_last_entry_shadows_earlier_autofs(self) -> None:
        mnt_dir = self.tmp / "automnt"
        mnt_dir.mkdir(parents=True)
        real_mnt = os.path.realpath(str(mnt_dir))
        fake_mounts = self.tmp / "proc_mounts"
        fake_mounts.write_text(
            "\n".join([
                f"systemd-1 {real_mnt} autofs rw 0 0",
                f"filer:/vol {real_mnt} nfs4 rw 0 0",
            ]) + "\n",
            encoding="utf-8",
        )
        self.assertTrue(is_network_filesystem(str(mnt_dir / "state_5.sqlite"), mounts_path=str(fake_mounts)))

        # Reverse order: ext4 shadowing earlier nfs -> False
        clear_mounts_cache()
        fake_mounts.write_text(
            "\n".join([
                f"filer:/vol {real_mnt} nfs4 rw 0 0",
                f"/dev/nvme0n1 {real_mnt} ext4 rw 0 0",
            ]) + "\n",
            encoding="utf-8",
        )
        self.assertFalse(is_network_filesystem(str(mnt_dir / "state_5.sqlite"), mounts_path=str(fake_mounts)))

    def test_p1_7_read_claude_pid_session_continues_to_next_base_on_mismatch(self) -> None:
        proc_root = self.tmp / "proc"
        _write_proc_btime(proc_root)
        pid = 65432
        _make_fake_proc(proc_root, pid, 65400, "claude", ["claude"], start_ticks=888888)

        stale_base = self.tmp / "stale_claude"
        good_home = self.tmp / "good_home"
        good_base = good_home / ".claude"
        (stale_base / "sessions").mkdir(parents=True)
        (good_base / "sessions").mkdir(parents=True)

        # First base (CLAUDE_CONFIG_DIR) has stale mismatched procStart!
        (stale_base / "sessions" / f"{pid}.json").write_text(
            json.dumps({"pid": pid, "sessionId": "stale-sid", "cwd": "/old", "procStart": "111111"}),
            encoding="utf-8",
        )
        # Second base (HOME/.claude) has matching procStart!
        (good_base / "sessions" / f"{pid}.json").write_text(
            json.dumps({"pid": pid, "sessionId": "good-sid-42", "cwd": "/new", "procStart": "888888"}),
            encoding="utf-8",
        )
        with mock.patch.dict(
            os.environ,
            {"CLAUDE_CONFIG_DIR": str(stale_base), "HOME": str(good_home), "DSHOK_HOT_ROOT": "", "DSHOK_HOME": "", "DSHOK_GPFS_HOME": ""},
            clear=False,
        ):
            rec = read_claude_pid_session(pid, proc_root=str(proc_root))
        self.assertIsNotNone(rec)
        assert rec is not None
        self.assertEqual(rec["sessionId"], "good-sid-42")

    def test_p1_7_p1_10_p2_4_bridge_registry_flock_sh_killpg_and_native_pty_send_keys(self) -> None:
        import concurrent.futures

        bridge = _load_module("test_kore_bridge_fixes", "kore-bridge.py")

        # 1. Concurrent register/unregister under flock -> zero lost updates, zero leftover tmp files
        reg_path = self.tmp / "reg" / "sessions.json"
        bridge.REGISTRY_FILE = str(reg_path)

        def worker(idx: int) -> None:
            bridge.register(f"kore-w{idx}", "127.0.0.1", f"/work/{idx}", f"role-{idx}")

        with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
            list(pool.map(worker, range(16)))
        raw = json.loads(reg_path.read_text(encoding="utf-8"))
        self.assertEqual(len(raw), 16)
        self.assertEqual(list(reg_path.parent.glob("*.tmp*")), [])

        bridge.unregister("kore-w0")
        raw2 = json.loads(reg_path.read_text(encoding="utf-8"))
        self.assertNotIn("kore-w0", raw2)
        self.assertEqual(len(raw2), 15)

        # 2. _sh_local kills entire process group on timeout (no surviving grandchild!)
        pid_file = self.tmp / "grandchild.pid"
        r = bridge._sh_local(
            "127.0.0.1",
            f"sleep 30 & echo $! > {pid_file}; wait",
            timeout=1,
        )
        self.assertEqual(r["rc"], 124)
        self.assertTrue(pid_file.is_file())
        gpid = int(pid_file.read_text(encoding="utf-8").strip())
        # Give kernel a brief moment to reap the killed grandchild
        alive = True
        for _ in range(20):
            try:
                os.kill(gpid, 0)
            except ProcessLookupError:
                alive = False
                break
            time.sleep(0.05)
        self.assertFalse(alive, f"grandchild PID {gpid} survived _sh_local timeout!")

        # 3. kore_send and kore_keys route native-pty cleanly without tmux has_session or deadlock
        written: list[tuple[str, bytes, bool]] = []

        class _FakeRouter:
            def is_native_pty(self, br, ip, full):
                return full == "kore-pty-1"

            def write_pty_input(self, br, ip, full, raw, count, *, submit=False, bracketed_paste=False):
                if full != "kore-pty-1":
                    return None
                with br.session_lock(ip, full):
                    written.append((full, raw, submit))
                return {"ok": True, "runtime": "native-pty", "sent_bytes": len(raw)}

            def read_pty(self, br, ip, full, *, lines=120, ansi=False):
                return {"ok": True, "runtime": "native-pty", "status": "running", "text": "pty output ok\n"}

        import kore.backends.router as router_mod

        with mock.patch.object(router_mod, "default_router", _FakeRouter()), \
             mock.patch.object(bridge, "has_session", side_effect=AssertionError("must not call tmux has_session")), \
             mock.patch.object(bridge, "mark_busy"), \
             mock.patch.object(bridge.time, "sleep"):
            sres = bridge.kore_send("127.0.0.1", "pty-1", "hello world", wait=False)
            self.assertTrue(sres["ok"], sres)
            self.assertEqual(sres["runtime"], "native-pty")
            self.assertEqual(written[-1], ("kore-pty-1", b"hello world", True))

            kres = bridge.kore_keys("127.0.0.1", "pty-1", "C-c")
            self.assertTrue(kres["ok"], kres)
            self.assertEqual(kres["runtime"], "native-pty")
            self.assertEqual(written[-1], ("kore-pty-1", b"\x03", False))

    def test_p2_1_codex_lock_ranking_and_ghost_candidate_filtering(self) -> None:
        proc_root = self.tmp / "proc"
        _write_proc_btime(proc_root)
        codex_home = self.tmp / ".codex"
        cwd_target = str(self.tmp / "target_repo")
        cwd_other = str(self.tmp / "other_repo")
        Path(cwd_target).mkdir(parents=True)
        Path(cwd_other).mkdir(parents=True)

        tid_other = "019d0000-0001-7000-8000-111111111111"
        tid_arch = "019d0000-0002-7000-8000-222222222222"
        tid_best = "019d0000-0003-7000-8000-333333333333"
        tid_ghost = "019d0000-0004-7000-8000-444444444444"

        roll_other = codex_home / "sessions" / "2026" / "12" / "17" / f"rollout-2026-12-17T01-00-00-{tid_other}.jsonl"
        roll_arch = codex_home / "sessions" / "2026" / "12" / "17" / f"rollout-2026-12-17T01-01-00-{tid_arch}.jsonl"
        roll_best = codex_home / "sessions" / "2026" / "12" / "17" / f"rollout-2026-12-17T01-02-00-{tid_best}.jsonl"
        for p, tid, c in ((roll_other, tid_other, cwd_other), (roll_arch, tid_arch, cwd_target), (roll_best, tid_best, cwd_target)):
            _write_jsonl(p, [{"type": "session_meta", "payload": {"id": tid, "cwd": c}}])

        locks_dir = codex_home / "thread-writer-locks"
        locks_dir.mkdir(parents=True)
        for tid in (tid_other, tid_arch, tid_best):
            (locks_dir / f"{tid}.lock").write_text("", encoding="utf-8")

        conn = sqlite3.connect(str(codex_home / "state_5.sqlite"))
        conn.execute(
            """CREATE TABLE threads (
                id TEXT PRIMARY KEY, rollout_path TEXT, cwd TEXT, title TEXT,
                first_user_message TEXT, attached_thread_parent_id TEXT,
                created_at REAL, updated_at REAL, archived INTEGER
            )"""
        )
        now = time.time()
        conn.execute("INSERT INTO threads VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)", (tid_other, str(roll_other), cwd_other, "Other", "o", "", now, now, 0))
        conn.execute("INSERT INTO threads VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)", (tid_arch, str(roll_arch), cwd_target, "Archived", "a", "", now, now + 10, 1))
        conn.execute("INSERT INTO threads VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)", (tid_best, str(roll_best), cwd_target, "Best Active", "b", "", now, now, 0))
        # Ghost candidate whose rollout_path does not exist on disk
        conn.execute("INSERT INTO threads VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)", (tid_ghost, str(codex_home / "sessions" / "missing.jsonl"), cwd_target, "Ghost", "g", "", now, now + 50, 0))
        conn.commit()
        conn.close()

        # Put wrong-cwd and archived locks FIRST in fd order -> ranking must still pick tid_best!
        _make_fake_proc(
            proc_root, 51001, 51000, "codex", ["codex"],
            start_ticks=9101,
            fds=[locks_dir / f"{tid_other}.lock", locks_dir / f"{tid_arch}.lock", locks_dir / f"{tid_best}.lock"],
            env={"CODEX_HOME": str(codex_home)},
        )
        drv = create_default_registry().get("codex")
        assert drv is not None
        hit = drv.match_open_fd_session([51001], proc_root=str(proc_root), live_cwd=cwd_target)
        self.assertIsNotNone(hit)
        assert hit is not None
        self.assertEqual(hit.session_id, tid_best)

        # correlate_transcript skips ghost candidate with missing rollout_path!
        cands = drv.correlate_transcript(cwd_target, extra_roots=[str(codex_home / "sessions")])
        cand_ids = [c.session_id for c in cands]
        self.assertIn(tid_best, cand_ids)
        self.assertNotIn(tid_ghost, cand_ids)

    def test_p2_2_agy_generic_presence_lock_restricted_and_ghost_filtered(self) -> None:
        proc_root = self.tmp / "proc"
        _write_proc_btime(proc_root)

        unrelated_lock = self.tmp / "unrelated_app" / "presence" / "not-agy-conv.lock"
        unrelated_lock.parent.mkdir(parents=True)
        unrelated_lock.write_text("", encoding="utf-8")

        custom_agy = self.tmp / "custom_agy_root"
        custom_lock = custom_agy / "presence" / "custom-conv-1.lock"
        custom_lock.parent.mkdir(parents=True)
        custom_lock.write_text("", encoding="utf-8")

        _make_fake_proc(proc_root, 52001, 52000, "agy", ["agy"], start_ticks=9201, fds=[unrelated_lock])
        # Even via detect_live_agy_conversation (which normalizes extra_roots), unrelated lock MUST NOT match!
        cid, tp = detect_live_agy_conversation([52001], proc_root=str(proc_root), extra_roots=[str(custom_agy / "brain")])
        self.assertEqual((cid, tp), ("", ""))

        # A lock actually under caller-provided extra_roots DOES match!
        _make_fake_proc(proc_root, 52002, 52000, "agy", ["agy"], start_ticks=9202, fds=[custom_lock])
        cid2, _ = detect_live_agy_conversation([52002], proc_root=str(proc_root), extra_roots=[str(custom_agy / "brain")])
        self.assertEqual(cid2, "custom-conv-1")

        # Ghost AGY candidate (in DB with no transcript file on disk) is skipped by correlate_transcript!
        agy_home = self.tmp / "ghost_agy" / ".gemini" / "antigravity-cli"
        agy_home.mkdir(parents=True)
        work_cwd = str(self.tmp / "agy_proj")
        Path(work_cwd).mkdir(parents=True)
        conn = sqlite3.connect(str(agy_home / "conversation_summaries.db"))
        conn.execute(
            """CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY, title TEXT, preview TEXT,
                parent_conversation_id TEXT, nesting_depth INTEGER, workspace_uris TEXT,
                killed INTEGER, updated_at REAL
            )"""
        )
        conn.execute(
            "INSERT INTO conversation_summaries VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            ("ghost-cid-1", "Ghost", "preview", "", 0, json.dumps([f"file://{work_cwd}"]), 0, time.time()),
        )
        conn.commit()
        conn.close()
        agy_drv = create_default_registry().get("agy")
        assert agy_drv is not None
        self.assertEqual(agy_drv.correlate_transcript(work_cwd, extra_roots=[str(agy_home / "brain")]), [])

    def test_p2_3_prompt_cache_empty_title_ttl_and_claude_tail_title_scan(self) -> None:
        # 1. ClaudeDriver scans last 16 KiB tail for custom-title / ai-title in >64 KiB transcripts
        big_claude = self.tmp / "big_claude.jsonl"
        filler = "x" * 1000
        records: list[dict[str, Any]] = [
            {"type": "user", "message": {"content": "Initial prompt in large session"}},
        ]
        for i in range(80):
            records.append({"type": "assistant", "message": {"content": [{"type": "text", "text": f"{i}:{filler}"}]}})
        records.append({"type": "custom-title", "customTitle": "Renamed Late Session Title"})
        _write_jsonl(big_claude, records)
        self.assertGreater(big_claude.stat().st_size, 64 * 1024)
        fp, nt = extract_prompt_and_title("claude", str(big_claude))
        self.assertEqual(fp, "Initial prompt in large session")
        self.assertEqual(nt, "Renamed Late Session Title")

        # 2. _PROMPT_CACHE does not pin empty native_title indefinitely (short TTL)
        codex_home = self.tmp / "ttl_codex"
        tid = "019d0000-9999-7000-8000-999999999999"
        roll = codex_home / "sessions" / "2026" / "12" / "17" / f"rollout-2026-12-17T01-00-00-{tid}.jsonl"
        _write_jsonl(roll, [{"type": "event_msg", "payload": {"type": "user_message", "message": "Hello TTL"}}])
        db_path = codex_home / "state_5.sqlite"
        conn = sqlite3.connect(str(db_path))
        conn.execute("CREATE TABLE threads (id TEXT PRIMARY KEY, title TEXT, first_user_message TEXT)")
        conn.execute("INSERT INTO threads VALUES (?, ?, ?)", (tid, "", "Hello TTL"))
        conn.commit()
        conn.close()

        t_now = [1000.0]
        with mock.patch("kore.providers.session_binder.time.monotonic", side_effect=lambda: t_now[0]):
            fp1, nt1 = extract_prompt_and_title("codex", str(roll), session_id=tid, extra_roots=[str(codex_home / "sessions")])
            self.assertEqual((fp1, nt1), ("Hello TTL", ""))

            # Title arrives asynchronously in SQLite WITHOUT touching rollout JSONL mtime/size!
            conn = sqlite3.connect(str(db_path))
            conn.execute("UPDATE threads SET title = ? WHERE id = ?", ("Async Generated Title", tid))
            conn.commit()
            conn.close()

            # Still cached within 5s TTL
            t_now[0] = 1002.0
            _, nt_mid = extract_prompt_and_title("codex", str(roll), session_id=tid, extra_roots=[str(codex_home / "sessions")])
            self.assertEqual(nt_mid, "")

            # Past 5s TTL -> re-reads and picks up new title!
            t_now[0] = 1006.0
            fp2, nt2 = extract_prompt_and_title("codex", str(roll), session_id=tid, extra_roots=[str(codex_home / "sessions")])
            self.assertEqual((fp2, nt2), ("Hello TTL", "Async Generated Title"))

    def test_p2_4_tightened_command_detection_rejects_ordinary_shell_commands(self) -> None:
        reg = create_default_registry()
        for shell_cmd in (
            "vim claude_notes.md",
            "python3 pi_calc.py",
            "cat agy_log.txt",
            "grep codex_config README.md",
            "less opencode_notes.txt",
            "nano aider_guide.md",
        ):
            self.assertEqual(reg.detect_from_command(shell_cmd), "shell", f"misclassified {shell_cmd!r}")
            self.assertEqual(detect_provider(command=shell_cmd), "shell", f"detect_provider misclassified {shell_cmd!r}")
            for drv in reg.ai_drivers():
                self.assertFalse(drv.matches_command(shell_cmd), f"{drv.driver_id} matched {shell_cmd!r}")

        # Real agent invocations still match cleanly!
        self.assertEqual(reg.detect_from_command("claude --resume abc"), "claude")
        self.assertEqual(reg.detect_from_command("env HTTP_PROXY=x /usr/local/bin/ducx --yolo"), "codex")
        self.assertEqual(reg.detect_from_command("/opt/antigravity-cli/agy"), "agy")
        self.assertEqual(reg.detect_from_command("opencode acp"), "acp")
        self.assertEqual(reg.detect_from_command("python3 /usr/local/bin/pi"), "acp")


class TestPureReviewDefectRegressions(unittest.TestCase):
    """Targeted regression tests for Pure Review P0/P1/P2 defects across binder, chat, upload, and concurrency."""

    def setUp(self) -> None:
        self.td = tempfile.TemporaryDirectory()
        self.tmp = Path(self.td.name)
        clear_prompt_cache()
        clear_mounts_cache()

    def tearDown(self) -> None:
        clear_prompt_cache()
        clear_mounts_cache()
        self.td.cleanup()

    def test_p1_1_full_universe_binding_and_structured_external_claimed(self) -> None:
        claude_home = self.tmp / ".claude"
        shared_cwd = str(self.tmp / "same_cwd_proj")
        Path(shared_cwd).mkdir(parents=True)
        slug = os.path.realpath(shared_cwd).replace("/", "-")
        sid_struct = "struct01-0000-0000-0000-000000000001"
        sid_unclaimed = "unclm002-0000-0000-0000-000000000002"
        _write_jsonl(
            claude_home / "projects" / slug / f"{sid_struct}.jsonl",
            [{"type": "user", "message": {"content": "Structured session prompt"}}],
        )
        _write_jsonl(
            claude_home / "projects" / slug / f"{sid_unclaimed}.jsonl",
            [{"type": "user", "message": {"content": "Unclaimed prompt"}}],
        )

        tmux_snap = TerminalProcessSnapshot(
            session="kore-tm-1",
            runtime="tmux",
            entity_id="tmux:kore-tm-1",
            root_pid=41000,
            fg_pid=41001,
            fg_process="claude",
            live_cwd=shared_cwd,
            pane_id="%11",
            command="claude",
            descendant_pids=(41000, 41001),
            descendant_commands={41000: ["bash"], 41001: ["claude"]},
        )
        pty_snap = TerminalProcessSnapshot(
            session="kore-pty-1",
            runtime="native-pty",
            entity_id="ent-pty-1",
            root_pid=42000,
            fg_pid=42001,
            fg_process="claude",
            live_cwd=shared_cwd,
            command="claude",
            descendant_pids=(42000, 42001),
            descendant_commands={42000: ["bash"], 42001: ["claude"]},
        )

        binder = SessionBinder()
        fake_structured = [
            {"name": "kore-struct-1", "provider": "claude", "provider_session_id": sid_struct, "state": "idle"}
        ]
        # 1. With BOTH tmux and native-pty in the same cwd, sibling_count == 2 -> neither blind-binds
        # via single_cwd_candidate! And structured sid_struct is excluded via external_claimed!
        with mock.patch.dict(os.environ, {"CLAUDE_CONFIG_DIR": str(claude_home)}, clear=False), \
             mock.patch.object(node_runtime, "get_node_session_binder", return_value=binder), \
             mock.patch.object(node_runtime, "_collect_local_tmux_snapshots", return_value=[tmux_snap]), \
             mock.patch.object(node_runtime, "pty_list", return_value={"ok": True, "sessions": [{"name": "kore-pty-1"}]}), \
             mock.patch.object(node_runtime, "inspect_pty_session", return_value=pty_snap), \
             mock.patch.object(node_runtime, "chat_sessions", return_value={"ok": True, "sessions": fake_structured}), \
             mock.patch.object(node_runtime, "_read_all_hook_bindings", return_value={}), \
             mock.patch.object(node_runtime, "pty_read", return_value={"ok": True, "text": ""}), \
             mock.patch.object(node_runtime, "capture_pane_screen", return_value=""):
            b_tmux = node_runtime._resolve_transcript_binding("kore-tm-1")
            b_pty = node_runtime._resolve_transcript_binding("kore-pty-1")
            self.assertEqual(b_tmux["transcript_path"], "")
            self.assertEqual(b_pty["transcript_path"], "")

            # Now remove pty sibling -> only tmux remains, and sid_struct is STILL protected by external_claimed,
            # so tmux can ONLY see sid_unclaimed (never steals sid_struct)!
            with mock.patch.object(node_runtime, "pty_list", return_value={"ok": True, "sessions": []}):
                b_single = node_runtime._resolve_transcript_binding("kore-tm-1")
                self.assertEqual(b_single["provider_session_id"], sid_unclaimed)
                self.assertNotEqual(b_single["provider_session_id"], sid_struct)

        # 2. Verify kore-bridge.py:kore_list calls list_bound_terminals(include_tmux=True, include_pty=True)
        bridge = _load_module("test_kore_bridge_p1_1", "kore-bridge.py")
        rt_calls: list[tuple[str, str, dict[str, Any]]] = []

        def fake_rt_call(ip: str, op: str, params: dict[str, Any] | None = None, timeout: int = 30):
            rt_calls.append((ip, op, dict(params or {})))
            if op == "list_bound_terminals":
                return {"ok": True, "tmux": {}, "native_pty": {}}
            return {"ok": True, "structured": [], "native_pty": []}

        with mock.patch.object(bridge, "_local_node_ip", return_value="10.0.0.1"), \
             mock.patch.object(bridge, "sh", return_value={"stdout": "kore-a\t1\t1\tclaude\t/tmp\t%1\t100\tt\n", "stderr": "", "rc": 0}), \
             mock.patch.object(bridge, "node_hook_states", return_value={}), \
             mock.patch.object(bridge, "capture", return_value=""), \
             mock.patch.object(bridge, "load_registry", return_value={}), \
             mock.patch.object(bridge, "job_map", return_value={"10.0.0.1": {"job_name": "", "gpus": 0}}), \
             mock.patch.object(bridge, "node_runtime_call", side_effect=fake_rt_call):
            bridge.kore_list("10.0.0.1", with_summary=False)
        bound_calls = [c for c in rt_calls if c[1] == "list_bound_terminals"]
        self.assertEqual(len(bound_calls), 1)
        self.assertTrue(bound_calls[0][2]["include_tmux"])
        self.assertTrue(bound_calls[0][2]["include_pty"])

    def test_p1_3_chat_models_fallback_acp_adapter_and_tmux_semantic_decisions(self) -> None:
        from kore.chat.registry import AcpTranscriptAdapter, read_chat_delta
        from kore.chat.tmux_probe import send_tmux_screen_action
        from kore.chat.transcript import validate_transcript_path

        # 1. chat_models falls back cleanly to provider default_models for tmux & native-pty
        for is_pty, expected_rt in ((False, "tmux"), (True, "native-pty")):
            with mock.patch.object(node_runtime, "_find_structured", return_value=None), \
                 mock.patch.object(node_runtime, "pty_has", return_value=is_pty), \
                 mock.patch.object(
                     node_runtime,
                     "_resolve_transcript_binding",
                     return_value={"provider": "claude", "is_pty": is_pty},
                 ):
                res = node_runtime.chat_models({"session": "kore-term-1"})
                self.assertTrue(res["ok"], res)
                self.assertEqual(res["runtime"], expected_rt)
                self.assertEqual(res["provider"], "claude")
                model_ids = [m["id"] for m in res["models"]]
                self.assertIn("claude-sonnet-4-5", model_ids)

        # 2. AcpTranscriptAdapter + validate_transcript_path + read_chat_history/delta for ACP CLIs
        for alias in ("acp", "opencode", "kiro", "kiro-cli", "pi", "muse", "aider"):
            ad = get_adapter(alias)
            self.assertIsInstance(ad, AcpTranscriptAdapter)
            self.assertEqual(ad.provider, "acp")

        fake_home = self.tmp / "acp_home"
        acp_file = fake_home / ".local" / "share" / "opencode" / "sess-1.jsonl"
        _write_jsonl(
            acp_file,
            [
                {"id": "m1", "role": "user", "content": "Refactor parser cleanly", "ts": 1700000001},
                {"id": "m2", "role": "assistant", "content": "Done refactoring parser.", "ts": 1700000002},
            ],
        )
        with mock.patch.dict(os.environ, {"HOME": str(fake_home)}, clear=False):
            validated = validate_transcript_path(str(acp_file), provider="opencode")
            self.assertEqual(validated, os.path.realpath(str(acp_file)))
            hist = read_chat_history("opencode", str(acp_file), session_id="kore-acp-1")
            self.assertTrue(hist["ok"])
            self.assertEqual(hist["provider"], "acp")
            self.assertEqual([e["type"] for e in hist["events"]], ["user_message", "assistant_message"])
            self.assertEqual(hist["events"][0]["text"], "Refactor parser cleanly")

            # Append a new record and read via read_chat_delta
            with open(acp_file, "a", encoding="utf-8") as fh:
                fh.write(json.dumps({"id": "m3", "type": "assistant_message", "text": "Follow-up ok"}) + "\n")
            delta = read_chat_delta(
                "kiro",
                str(acp_file),
                session_id="kore-acp-1",
                offset=hist["end_offset"],
                inode=hist["inode"],
            )
            self.assertTrue(delta["ok"])
            self.assertEqual(len(delta["events"]), 1)
            self.assertEqual(delta["events"][0]["text"], "Follow-up ok")

        # 3. send_tmux_screen_action supports full semantic permission decision set
        sent_keys: list[str] = []

        def fake_tmux_run(args: list[str], timeout: float = 5.0):
            if args and args[0] == "send-keys":
                sent_keys.append(args[-1])
            return mock.Mock(returncode=0, stdout="", stderr="")

        expected_map = {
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
        with mock.patch("kore.chat.tmux_probe._tmux_run", side_effect=fake_tmux_run):
            for decision, exp_key in expected_map.items():
                sent_keys.clear()
                r = send_tmux_screen_action("kore-tm-perm", decision, pane_id="%5")
                self.assertTrue(r["ok"], f"decision={decision!r} failed: {r}")
                self.assertEqual(sent_keys, [exp_key], f"decision={decision!r}")

    def test_p1_4_gpfs_explicit_sqlite_preserved_and_extra_roots_propagated(self) -> None:
        # 1. Explicit CODEX_HOME / DUCX_HOME / extra_roots on GPFS are NEVER dropped even when local SSD DB exists
        local_home = self.tmp / "local_ssd" / "home"
        gpfs_custom = self.tmp / "gpfs_mnt" / "custom_codex"
        gpfs_agy = self.tmp / "gpfs_mnt" / "custom_agy"
        (local_home / ".codex").mkdir(parents=True)
        (local_home / ".gemini" / "antigravity-cli").mkdir(parents=True)
        gpfs_custom.mkdir(parents=True)
        gpfs_agy.mkdir(parents=True)
        (local_home / ".codex" / "state_5.sqlite").write_bytes(b"")
        (gpfs_custom / "state_5.sqlite").write_bytes(b"")
        (local_home / ".gemini" / "antigravity-cli" / "conversation_summaries.db").write_bytes(b"")
        (gpfs_agy / "conversation_summaries.db").write_bytes(b"")

        fake_mounts = self.tmp / "mounts_p1_4"
        fake_mounts.write_text(
            "\n".join([
                f"/dev/nvme0n1 {os.path.realpath(str(self.tmp / 'local_ssd'))} ext4 rw 0 0",
                f"filer:/shared {os.path.realpath(str(self.tmp / 'gpfs_mnt'))} gpfs rw 0 0",
            ]) + "\n",
            encoding="utf-8",
        )
        with mock.patch.dict(
            os.environ,
            {
                "HOME": str(local_home),
                "CODEX_HOME": str(gpfs_custom),
                "DUCX_HOME": "",
                "DSHOK_HOT_ROOT": "",
                "DSHOK_HOME": "",
                "DSHOK_GPFS_HOME": "",
            },
            clear=False,
        ):
            cdirs = _codex_home_dirs(for_sqlite=True, mounts_path=str(fake_mounts))
            self.assertIn(os.path.realpath(str(gpfs_custom)), cdirs)
            adirs = _agy_home_dirs(
                extra_roots=[str(gpfs_agy / "brain")],
                for_sqlite=True,
                mounts_path=str(fake_mounts),
            )
            self.assertIn(os.path.realpath(str(gpfs_agy)), adirs)

        # 2. SessionBinder.resolve_batch passes proc-env CODEX_HOME into extract_prompt_and_title
        proc_root = self.tmp / "proc_p1_4"
        _write_proc_btime(proc_root)
        custom_codex = self.tmp / "proc_codex_home"
        tid = "019e0000-0001-7000-8000-aaaaaaaaaaaa"
        roll = custom_codex / "sessions" / "2026" / "12" / "17" / f"rollout-2026-12-17T01-00-00-{tid}.jsonl"
        _write_jsonl(roll, [{"type": "session_meta", "payload": {"id": tid, "cwd": "/work/x"}}])
        conn = sqlite3.connect(str(custom_codex / "state_5.sqlite"))
        conn.execute("CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT, cwd TEXT, title TEXT, first_user_message TEXT)")
        conn.execute("INSERT INTO threads VALUES (?, ?, ?, ?, ?)", (tid, str(roll), "/work/x", "Proc Env Title", "Proc Env Prompt"))
        conn.commit()
        conn.close()
        _make_fake_proc(
            proc_root,
            61001,
            61000,
            "codex",
            ["codex"],
            start_ticks=7701,
            fds=[roll],
            env={"CODEX_HOME": str(custom_codex)},
        )
        snap = TerminalProcessSnapshot(
            session="kore-cdx-env",
            runtime="native-pty",
            entity_id="ent-cdx-env",
            root_pid=61000,
            fg_pid=61001,
            fg_process="codex",
            live_cwd="/work/x",
            descendant_pids=(61000, 61001),
            descendant_commands={61000: ["bash"], 61001: ["codex"]},
            descendant_start_ticks={61001: 7701},
        )
        binder = SessionBinder()
        with mock.patch.dict(os.environ, {"CODEX_HOME": "", "DUCX_HOME": ""}, clear=False):
            res = binder.resolve_batch([snap], proc_root=str(proc_root))
        self.assertEqual(res["ent-cdx-env"].native_title, "Proc Env Title")
        self.assertEqual(res["ent-cdx-env"].first_prompt, "Proc Env Prompt")

        # 3. node_runtime passes bind["extra_roots"] into list_session_subagents, resolve_subagent_transcript, read_chat_history
        custom_roots = [str(self.tmp / "custom_claude" / "projects")]
        fake_bind = {
            "provider": "claude",
            "provider_session_id": "s1",
            "bound_session_id": "s1",
            "transcript_path": str(self.tmp / "custom_claude" / "projects" / "-w" / "s1.jsonl"),
            "bound_transcript_path": str(self.tmp / "custom_claude" / "projects" / "-w" / "s1.jsonl"),
            "cwd": "/w",
            "state": "idle",
            "pane_id": "%1",
            "source": "proc_session_file",
            "verified": True,
            "binding_confidence": "fd",
            "session_title": "",
            "first_prompt": "",
            "generated_title": "w",
            "title_source": "cwd",
            "fg_process": "claude",
            "fg_pid": 123,
            "extra_roots": custom_roots,
            "is_pty": False,
        }
        fake_probe = {
            "status": "idle",
            "spinner": None,
            "terminal_draft": "",
            "prompt_screen": None,
            "permission_mode": "",
            "context_pct": None,
            "away": None,
        }
        with mock.patch.object(node_runtime, "_find_structured", return_value=None), \
             mock.patch.object(node_runtime, "pty_has", return_value=False), \
             mock.patch.object(node_runtime, "_resolve_transcript_binding", return_value=fake_bind), \
             mock.patch.object(node_runtime, "inspect_tmux_pane", return_value=fake_probe), \
             mock.patch.object(node_runtime, "read_chat_history", return_value={"ok": True, "provider": "claude", "events": []}) as m_hist, \
             mock.patch.object(node_runtime, "list_session_subagents", return_value=[]) as m_list_sub, \
             mock.patch.object(node_runtime, "resolve_subagent_transcript", return_value="/tmp/sub.jsonl") as m_res_sub:
            node_runtime.chat_history({"session": "kore-sub-test"})
            self.assertEqual(m_list_sub.call_args.kwargs.get("extra_roots"), custom_roots)

            node_runtime.chat_subagent_history({"session": "kore-sub-test", "agent_id": "agent-abc"})
            self.assertEqual(m_res_sub.call_args.kwargs.get("extra_roots"), custom_roots)
            self.assertEqual(m_hist.call_args.kwargs.get("extra_roots"), custom_roots)

    def test_p1_5_kore_open_validate_upload_destination_security(self) -> None:
        from kore.multihost.kore_open import validate_upload_destination

        ok_dir = self.tmp / "allowed_work"
        ok_dir.mkdir(parents=True)
        self.assertEqual(
            validate_upload_destination(str(ok_dir), "notes.txt"),
            os.path.realpath(str(ok_dir)),
        )

        # 1. Outside cwd_roots rejected
        with self.assertRaises(PermissionError):
            validate_upload_destination("/var/tmp", "ok.txt", cwd_roots=("/data", "/root", "/home"))

        # 2. Fail-closed on non-absolute KORE_FS_DENY
        with mock.patch.dict(os.environ, {"KORE_FS_DENY": "relative/secret"}, clear=False):
            with self.assertRaises(PermissionError):
                validate_upload_destination(str(ok_dir), "ok.txt")

        # 3. .cc-bridge-dsh rejected
        cc_dir = ok_dir / ".cc-bridge-dsh"
        cc_dir.mkdir()
        with self.assertRaises(PermissionError):
            validate_upload_destination(str(cc_dir), "ok.txt")

        # 4. Full secret_file_re rejected
        for secret_name in (
            "cert.pem",
            "server.key",
            "wb.token",
            "custom.token",
            ".token",
            ".netrc",
            ".git-credentials",
            ".pgpass",
            "id_rsa.pub",
            "id_ed25519",
            "authorized_keys",
            "authorized_keys2",
        ):
            with self.assertRaises(PermissionError, msg=f"must refuse {secret_name!r}"):
                validate_upload_destination(str(ok_dir), secret_name)

    def test_p2_2_p2_3_cmdline_last_latest_title_fg_process_and_pty_probe(self) -> None:
        reg = create_default_registry()
        codex_drv = reg.get("codex")
        agy_drv = reg.get("agy")
        assert codex_drv is not None and agy_drv is not None

        # 1. codex resume --last <prompt> returns "" and missing transcripts never emit verified cmdline hits
        self.assertEqual(codex_drv.extract_cmdline_session_id(["codex", "resume", "--last", "fix_bug"]), "")
        self.assertEqual(codex_drv.extract_cmdline_session_id(["codex", "resume", "valid-id-123"]), "valid-id-123")
        snap_missing_codex = TerminalProcessSnapshot(
            session="kore-c-miss",
            runtime="native-pty",
            entity_id="ent-c-miss",
            root_pid=71000,
            fg_pid=71001,
            live_cwd=str(self.tmp),
            descendant_pids=(71000, 71001),
            descendant_commands={71000: ["bash"], 71001: ["codex", "resume", "nonexistent-thread-xyz"]},
        )
        self.assertIsNone(codex_drv.bind_from_cmdline([71001], snap_missing_codex))

        snap_missing_agy = TerminalProcessSnapshot(
            session="kore-a-miss",
            runtime="native-pty",
            entity_id="ent-a-miss",
            root_pid=72000,
            fg_pid=72001,
            live_cwd=str(self.tmp),
            descendant_pids=(72000, 72001),
            descendant_commands={72000: ["bash"], 72001: ["agy", "--resume", "nonexistent-conv-xyz"]},
        )
        self.assertIsNone(agy_drv.bind_from_cmdline([72001], snap_missing_agy))

        # 2. ClaudeDriver.extract_prompt_and_title picks the LATEST custom-title in head AND tail!
        short_claude = self.tmp / "multi_title_short.jsonl"
        _write_jsonl(
            short_claude,
            [
                {"type": "user", "message": {"content": "Initial user prompt"}},
                {"type": "custom-title", "customTitle": "First Title"},
                {"type": "custom-title", "customTitle": "Latest Head Title"},
            ],
        )
        fp, nt = extract_prompt_and_title("claude", str(short_claude))
        self.assertEqual(fp, "Initial user prompt")
        self.assertEqual(nt, "Latest Head Title")

        long_claude = self.tmp / "multi_title_long.jsonl"
        filler = "z" * 1000
        long_recs: list[dict[str, Any]] = [
            {"type": "user", "message": {"content": "Long session prompt"}},
            {"type": "custom-title", "customTitle": "Early Head Title"},
        ]
        for i in range(80):
            long_recs.append({"type": "assistant", "message": {"content": [{"type": "text", "text": f"{i}:{filler}"}]}})
        long_recs.append({"type": "custom-title", "customTitle": "Latest Tail Override Title"})
        _write_jsonl(long_claude, long_recs)
        self.assertGreater(long_claude.stat().st_size, 64 * 1024)
        fp2, nt2 = extract_prompt_and_title("claude", str(long_claude))
        self.assertEqual(fp2, "Long session prompt")
        self.assertEqual(nt2, "Latest Tail Override Title")

        # 3. Prefer agent_pids[0] for fg_process/fg_pid when detected != "shell" (ignore MCP/LSP child)
        snap_mcp = TerminalProcessSnapshot(
            session="kore-mcp",
            runtime="tmux",
            entity_id="tmux:kore-mcp",
            root_pid=73000,
            fg_pid=73002,
            fg_process="mcp-server",
            live_cwd=str(self.tmp),
            descendant_pids=(73000, 73001, 73002),
            descendant_commands={
                73000: ["bash"],
                73001: ["claude"],
                73002: ["node", "/opt/mcp-server.js"],
            },
        )
        binder = SessionBinder()
        res_mcp = binder.resolve_batch([snap_mcp])
        self.assertEqual(res_mcp["tmux:kore-mcp"].detected_provider, "claude")
        self.assertEqual(res_mcp["tmux:kore-mcp"].fg_pid, 73001)
        self.assertEqual(res_mcp["tmux:kore-mcp"].fg_process, "claude")

        # 4. probe_pty_screen only short-circuits away/shell when provider == "shell"
        with mock.patch.object(
            node_runtime,
            "pty_read",
            return_value={"ok": True, "text": "· Working… (5s)\n"},
        ):
            agent_probe = node_runtime.probe_pty_screen("kore-pty-bash", fg_cmd="bash", provider="claude")
            self.assertIsNone(agent_probe["away"])
            self.assertEqual(agent_probe["status"], "busy")

            shell_probe = node_runtime.probe_pty_screen("kore-pty-shell", fg_cmd="bash", provider="shell")
            self.assertEqual(shell_probe["away"], {"cmd": "bash", "shell": True})
            self.assertEqual(shell_probe["status"], "idle")

    def test_concurrency_rlock_send_release_entity_local_and_pty_resize(self) -> None:
        import threading

        bridge = _load_module("test_kore_bridge_conc", "kore-bridge.py")

        # 1. session_lock is reentrant RLock
        lk = bridge.session_lock("127.0.0.1", "kore-reentrant")
        with lk:
            acquired_nested = lk.acquire(blocking=False)
            self.assertTrue(acquired_nested)
            lk.release()

        # 2. kore_send(..., wait=True) releases session_lock BEFORE the settlement polling loop!
        lock_free_during_poll = threading.Event()
        poll_count = [0]

        def fake_capture(ip: str, name: str, lines: int = 120) -> str:
            poll_count[0] += 1
            if poll_count[0] == 1:
                got = [False]

                def probe_thread() -> None:
                    lock = bridge.session_lock(ip, name)
                    if lock.acquire(blocking=False):
                        got[0] = True
                        lock.release()

                t = threading.Thread(target=probe_thread)
                t.start()
                t.join(timeout=2.0)
                if got[0]:
                    lock_free_during_poll.set()
            return "❯ \n"

        import kore.backends.router as router_mod

        class _NoPtyRouter:
            def write_pty_input(self, *a, **kw):
                return None

        with mock.patch.object(router_mod, "default_router", _NoPtyRouter()), \
             mock.patch.object(bridge, "has_session", return_value=True), \
             mock.patch.object(bridge, "send_keys"), \
             mock.patch.object(bridge, "mark_busy"), \
             mock.patch.object(bridge, "capture", side_effect=fake_capture), \
             mock.patch.object(bridge, "session_state", return_value="idle"), \
             mock.patch.object(bridge.time, "sleep"):
            sres = bridge.kore_send("127.0.0.1", "poll-unlock", "hi", wait=True, timeout=10)
        self.assertTrue(sres["ok"])
        self.assertTrue(lock_free_during_poll.is_set(), "session_lock MUST be released before polling loop!")

        # 3. _stamp_session_entity writes strictly under host-local <KORE_RUNTIME_DIR>/state/entities.json
        local_rt = self.tmp / "host_local_rt"
        gpfs_state = self.tmp / "gpfs_state"
        gpfs_state.mkdir(parents=True)
        row: dict[str, Any] = {}
        with mock.patch.dict(
            os.environ,
            {"KORE_RUNTIME_DIR": str(local_rt), "KORE_STATE_HOME": str(gpfs_state), "KORE_PTY_STATE_DIR": str(gpfs_state)},
            clear=False,
        ):
            bridge._stamp_session_entity(row, "127.0.0.1", "kore-local-ent", "tmux")
        self.assertTrue(str(row.get("entity_id") or "").startswith("session:"))
        self.assertTrue((local_rt / "state" / "entities.json").is_file())
        self.assertFalse((gpfs_state / "entities.json").exists())

        # 4. pty_resize ONLY releases without resizing when cols <= 0 or rows <= 0
        calls: list[tuple[str, Any]] = []

        class _ResizeClient:
            def release_resize(self, sess: str, owner: str) -> None:
                calls.append(("release", (sess, owner)))

            def resize(self, sess: str, cols: int, rows: int, **kw: Any) -> dict[str, Any]:
                calls.append(("resize", (sess, cols, rows, kw)))
                return {"ok": True}

        with mock.patch.object(node_runtime, "_pty_sock_exists", return_value=True), \
             mock.patch.object(node_runtime, "_pty_client", return_value=_ResizeClient()):
            # Valid cols & rows with auto=True -> MUST call client.resize (NOT release_resize)!
            r1 = node_runtime.pty_resize({"session": "kore-r1", "cols": 140, "rows": 45, "owner": "c1", "auto": True})
            self.assertTrue(r1["ok"])
            self.assertEqual(calls[-1][0], "resize")
            self.assertEqual(calls[-1][1][:3], ("kore-r1", 140, 45))

            # cols == 0 or rows == 0 with auto=True & owner -> release_resize without resizing!
            r2 = node_runtime.pty_resize({"session": "kore-r1", "cols": 0, "rows": 0, "owner": "c1", "auto": True})
            self.assertTrue(r2["ok"])
            self.assertEqual(calls[-1], ("release", ("kore-r1", "c1")))


if __name__ == "__main__":
    unittest.main()
