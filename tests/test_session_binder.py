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
        self.assertEqual(rec["hook_pid"], os.getppid())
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


if __name__ == "__main__":
    unittest.main()
