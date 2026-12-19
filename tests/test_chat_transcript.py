"""Unit tests for Kore chat transcript reader, path validator, adapters, and registry."""
from __future__ import annotations

import json
import os
import sys

import pytest

SRC_DIR = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src")
if SRC_DIR not in sys.path:
    sys.path.insert(0, SRC_DIR)

from kore.chat.events import PROTOCOL_VERSION, stable_event_id, validate_event
from kore.chat.providers import (
    AgyTranscriptAdapter,
    ClaudeTranscriptAdapter,
    CodexTranscriptAdapter,
)
from kore.chat.registry import (
    detect_provider,
    get_adapter,
    read_chat_delta,
    read_chat_history,
)
from kore.chat.transcript import (
    IncrementalJsonlReader,
    resolve_provider_transcript,
    validate_transcript_path,
)


def _write_jsonl(path, records):
    with open(path, "w", encoding="utf-8") as fh:
        for rec in records:
            fh.write(json.dumps(rec, ensure_ascii=False) + "\n")


# ------------------------------------------------------------------ path validation & resolution


def test_validate_transcript_path_allows_valid_and_env_roots(tmp_path, monkeypatch):
    root = tmp_path / "allowed"
    sub = root / "proj-a"
    sub.mkdir(parents=True)
    f = sub / "sess-1.jsonl"
    f.write_text("{}\n", encoding="utf-8")

    # Via extra_roots
    got = validate_transcript_path(str(f), provider="claude", extra_roots=[str(root)])
    assert got == os.path.realpath(str(f))

    # Via KORE_CHAT_TRANSCRIPT_ROOTS
    monkeypatch.setenv("KORE_CHAT_TRANSCRIPT_ROOTS", str(root))
    got_env = validate_transcript_path(str(f), provider="claude")
    assert got_env == os.path.realpath(str(f))


def test_validate_transcript_path_rejects_traversal_symlink_and_non_jsonl(tmp_path):
    allowed = tmp_path / "allowed"
    outside = tmp_path / "outside"
    allowed.mkdir()
    outside.mkdir()

    secret_jsonl = outside / "secret.jsonl"
    secret_jsonl.write_text('{"secret": true}\n', encoding="utf-8")

    # 1. Path traversal escaping root
    traversal = str(allowed / ".." / "outside" / "secret.jsonl")
    with pytest.raises(ValueError):
        validate_transcript_path(traversal, provider="claude", extra_roots=[str(allowed)])

    # 2. Symlink inside root pointing outside root
    link = allowed / "escape.jsonl"
    link.symlink_to(secret_jsonl)
    with pytest.raises(ValueError):
        validate_transcript_path(str(link), provider="claude", extra_roots=[str(allowed)])

    # 3. Symlink directory escaping root
    dir_link = allowed / "linked_dir"
    dir_link.symlink_to(outside)
    with pytest.raises(ValueError):
        validate_transcript_path(
            str(dir_link / "secret.jsonl"),
            provider="claude",
            extra_roots=[str(allowed)],
        )

    # 4. Non-.jsonl extension inside root
    txt = allowed / "notes.txt"
    txt.write_text("hello\n", encoding="utf-8")
    with pytest.raises(ValueError):
        validate_transcript_path(str(txt), provider="claude", extra_roots=[str(allowed)])

    # 5. Directory named *.jsonl
    dir_jsonl = allowed / "fake.jsonl"
    dir_jsonl.mkdir()
    with pytest.raises(ValueError):
        validate_transcript_path(str(dir_jsonl), provider="claude", extra_roots=[str(allowed)])

    # 6. Empty / null byte
    with pytest.raises(ValueError):
        validate_transcript_path("", extra_roots=[str(allowed)])
    with pytest.raises(ValueError):
        validate_transcript_path(str(allowed / "a\x00.jsonl"), extra_roots=[str(allowed)])


def test_resolve_provider_transcript_o1_and_bounded(tmp_path):
    # AGY: prefers transcript_full.jsonl over transcript.jsonl
    agy_root = tmp_path / "agy_brain"
    logs_dir = agy_root / "conv-1234" / ".system_generated" / "logs"
    logs_dir.mkdir(parents=True)
    short_f = logs_dir / "transcript.jsonl"
    full_f = logs_dir / "transcript_full.jsonl"
    short_f.write_text("{}\n", encoding="utf-8")
    assert resolve_provider_transcript(
        "agy", session_id="conv-1234", extra_roots=[str(agy_root)]
    ) == os.path.realpath(str(short_f))
    full_f.write_text("{}\n", encoding="utf-8")
    assert resolve_provider_transcript(
        "agy", session_id="conv-1234", extra_roots=[str(agy_root)]
    ) == os.path.realpath(str(full_f))

    # Claude: derives project slug from cwd without globbing
    claude_root = tmp_path / "claude_projects"
    proj_dir = claude_root / "-work-demo-app"
    proj_dir.mkdir(parents=True)
    claude_f = proj_dir / "sess-abc.jsonl"
    claude_f.write_text("{}\n", encoding="utf-8")
    assert resolve_provider_transcript(
        "claude",
        session_id="sess-abc",
        cwd="/work/demo_app",
        extra_roots=[str(claude_root)],
    ) == os.path.realpath(str(claude_f))

    # Codex: bounded lookup inside sessions root
    codex_root = tmp_path / "codex_sessions"
    day_dir = codex_root / "2026" / "12" / "05"
    day_dir.mkdir(parents=True)
    codex_f = day_dir / "rollout-2026-12-05T07-00-00-codex-99.jsonl"
    codex_f.write_text("{}\n", encoding="utf-8")
    assert resolve_provider_transcript(
        "codex",
        session_id="codex-99",
        extra_roots=[str(codex_root)],
    ) == os.path.realpath(str(codex_f))

    # Explicit transcript_path outside allowed roots fails closed -> None
    outside = tmp_path / "outside.jsonl"
    outside.write_text("{}\n", encoding="utf-8")
    assert resolve_provider_transcript(
        "claude",
        transcript_path=str(outside),
        extra_roots=[str(claude_root)],
    ) is None


# ------------------------------------------------------------------ IncrementalJsonlReader


def test_incremental_reader_utf8_multibyte_and_partial_lines(tmp_path):
    p = tmp_path / "utf8.jsonl"
    rec1 = {"id": 1, "text": "你好世界，这是中文分块测试🚀"}
    rec2 = {"id": 2, "text": "第二行包含日本語と한국어和表情✨"}
    line1 = (json.dumps(rec1, ensure_ascii=False) + "\n").encode("utf-8")
    line2 = (json.dumps(rec2, ensure_ascii=False) + "\n").encode("utf-8")

    # Write first half of line1 (intentionally cutting inside a 3-byte Chinese UTF-8 char)
    split_at = line1.index("世".encode("utf-8")) + 1
    p.write_bytes(line1[:split_at])

    reader = IncrementalJsonlReader(str(p))
    c1 = reader.read_new()
    assert c1.records == []
    assert c1.compacted is False
    assert reader.committed_offset == 0

    # Append remainder of line1 + malformed line + partial start of line2
    malformed = b"{not valid json\n"
    split2 = line2.index("日".encode("utf-8")) + 2
    with open(p, "ab") as fh:
        fh.write(line1[split_at:] + malformed + line2[:split2])

    # Read with tiny max_bytes=5 to repeatedly split multi-byte UTF-8 across chunks!
    collected = []
    for _ in range(100):
        chunk = reader.read_new(max_bytes=5)
        collected.extend(chunk.records)
        if chunk.offset == os.path.getsize(p):
            break
    assert collected == [rec1]

    # Now finish writing line2
    with open(p, "ab") as fh:
        fh.write(line2[split2:])

    for _ in range(100):
        chunk = reader.read_new(max_bytes=7)
        collected.extend(chunk.records)
        if chunk.offset == os.path.getsize(p):
            break
    assert collected == [rec1, rec2]
    assert reader.partial_buf == b""
    assert reader.committed_offset == os.path.getsize(p)


def test_incremental_reader_compaction_truncation_and_replacement(tmp_path):
    p = tmp_path / "compact.jsonl"
    _write_jsonl(p, [{"i": i, "pad": "x" * 40} for i in range(10)])

    reader = IncrementalJsonlReader(str(p))
    c1 = reader.read_new()
    assert len(c1.records) == 10
    assert c1.compacted is False
    old_inode = c1.inode

    # 1. Truncation / compaction in place (file shrinks)
    _write_jsonl(p, [{"i": 100, "summary": "compacted"}])
    c2 = reader.read_new()
    assert c2.compacted is True
    assert c2.records == [{"i": 100, "summary": "compacted"}]

    # 2. Atomic file replacement (new inode, even with LARGER file size)
    tmp_new = tmp_path / "compact.jsonl.new"
    _write_jsonl(tmp_new, [{"i": j, "pad": "y" * 60} for j in range(15)])
    os.replace(tmp_new, p)
    assert os.stat(p).st_ino != old_inode or os.stat(p).st_size > c2.size

    c3 = reader.read_new()
    assert c3.compacted is True
    assert len(c3.records) == 15
    assert c3.records[0]["i"] == 0
    assert c3.records[-1]["i"] == 14


def test_reverse_pagination_large_multiturn_jsonl(tmp_path):
    p = tmp_path / "large.jsonl"
    total = 240
    expected = [{"idx": i, "msg": f"回合-{i}-中文测试内容-" + ("a" * 80)} for i in range(total)]
    _write_jsonl(p, expected)

    # Walk backwards using small max_bytes to exercise multi-chunk reverse reading
    pages = []
    before = None
    first_end_offset = None
    while True:
        page = IncrementalJsonlReader.read_page(
            str(p),
            before_offset=before,
            limit=35,
            max_bytes=4096,
        )
        if first_end_offset is None:
            first_end_offset = page.end_offset
        pages.append(page.records)
        if not page.has_more:
            assert page.next_before_offset is None
            break
        assert page.next_before_offset is not None
        assert before is None or page.next_before_offset < before
        before = page.next_before_offset

    # Reassemble oldest -> newest
    reassembled = []
    for batch in reversed(pages):
        reassembled.extend(batch)

    assert len(reassembled) == total
    assert reassembled == expected
    assert first_end_offset == os.path.getsize(p)

    # Ensure appending after tail page works seamlessly with IncrementalJsonlReader
    extra = {"idx": total, "msg": "live-appended"}
    with open(p, "ab") as fh:
        fh.write((json.dumps(extra) + "\n").encode("utf-8"))
    reader = IncrementalJsonlReader(str(p), offset=first_end_offset, inode=os.stat(p).st_ino)
    delta = reader.read_new()
    assert delta.compacted is False
    assert delta.records == [extra]


def test_read_page_handles_incomplete_trailing_line(tmp_path):
    p = tmp_path / "trailing.jsonl"
    complete = (json.dumps({"n": 1}) + "\n" + json.dumps({"n": 2}) + "\n").encode("utf-8")
    partial = b'{"n": 3, "text": "incomp'
    p.write_bytes(complete + partial)

    page = IncrementalJsonlReader.read_page(str(p), limit=10)
    assert page.records == [{"n": 1}, {"n": 2}]
    assert page.end_offset == len(complete)


# ------------------------------------------------------------------ Claude adapter


def test_claude_transcript_adapter_full_flow():
    records = [
        # Noise records — all must be filtered
        {"type": "queue-operation", "uuid": "n1", "timestamp": "2026-12-05T07:00:00Z"},
        {"type": "attachment", "uuid": "n2"},
        {"type": "api-request", "uuid": "n3"},
        {"type": "api-request-shape", "uuid": "n4"},
        {"type": "api-request-blob", "uuid": "n5"},
        {"type": "last-prompt", "uuid": "n6"},
        {"type": "cost-state", "uuid": "n7"},
        {"type": "atis-latch", "uuid": "n8"},
        {"type": "progress", "uuid": "n9"},
        {"type": "file-history-snapshot", "uuid": "n10"},
        # Synthetic meta injection — ignored
        {
            "type": "user",
            "isMeta": True,
            "uuid": "u-meta",
            "message": {"role": "user", "content": "injected meta"},
        },
        # Pure system-reminder user block — stripped to empty -> ignored
        {
            "type": "user",
            "uuid": "u-pure-rem",
            "message": {"role": "user", "content": "<system-reminder>internal note</system-reminder>"},
        },
        # Real user message with embedded system-reminder
        {
            "type": "user",
            "uuid": "u-1",
            "sessionId": "claude-sess-1",
            "timestamp": "2026-12-05T07:01:00Z",
            "message": {
                "role": "user",
                "content": "<system-reminder>ignore me</system-reminder>\nFix bug in app.py",
            },
        },
        # Assistant turn: thinking + text + Edit tool_use + Write tool_use + MultiEdit + usage
        {
            "type": "assistant",
            "uuid": "a-1",
            "sessionId": "claude-sess-1",
            "timestamp": "2026-12-05T07:01:05Z",
            "message": {
                "id": "msg_01",
                "model": "claude-sonnet-4-5",
                "content": [
                    {"type": "thinking", "thinking": "Let me inspect and patch app.py."},
                    {"type": "text", "text": "I will update app.py and create helper.py."},
                    {
                        "type": "tool_use",
                        "id": "toolu_edit_1",
                        "name": "Edit",
                        "input": {
                            "file_path": "/work/app.py",
                            "old_string": "x = 1\n",
                            "new_string": "x = 2\n",
                        },
                    },
                    {
                        "type": "tool_use",
                        "id": "toolu_write_2",
                        "name": "Write",
                        "input": {
                            "file_path": "/work/helper.py",
                            "content": "def helper():\n    return 42\n",
                        },
                    },
                    {
                        "type": "tool_use",
                        "id": "toolu_multi_3",
                        "name": "MultiEdit",
                        "input": {
                            "file_path": "/work/config.py",
                            "edits": [
                                {"old_string": "DEBUG = True", "new_string": "DEBUG = False"},
                            ],
                        },
                    },
                ],
                "usage": {
                    "input_tokens": 1200,
                    "output_tokens": 350,
                    "cache_read_input_tokens": 800,
                    "cache_creation_input_tokens": 100,
                },
            },
        },
        # Duplicate of a-1 — must be deduplicated cleanly
        {
            "type": "assistant",
            "uuid": "a-1",
            "sessionId": "claude-sess-1",
            "timestamp": "2026-12-05T07:01:05Z",
            "message": {
                "id": "msg_01",
                "model": "claude-sonnet-4-5",
                "content": [
                    {"type": "thinking", "thinking": "Let me inspect and patch app.py."},
                    {"type": "text", "text": "I will update app.py and create helper.py."},
                ],
            },
        },
        # User record with tool_result blocks (pairing tool_id -> tool_name)
        {
            "type": "user",
            "uuid": "u-2",
            "sessionId": "claude-sess-1",
            "timestamp": "2026-12-05T07:01:06Z",
            "message": {
                "role": "user",
                "content": [
                    {
                        "type": "tool_result",
                        "tool_use_id": "toolu_edit_1",
                        "content": [{"type": "text", "text": "Edited /work/app.py"}],
                        "is_error": False,
                    },
                    {
                        "type": "tool_result",
                        "tool_use_id": "toolu_write_2",
                        "content": "Permission denied",
                        "is_error": True,
                    },
                ],
            },
        },
        # API error assistant message
        {
            "type": "assistant",
            "uuid": "a-err",
            "isApiErrorMessage": True,
            "timestamp": "2026-12-05T07:01:10Z",
            "message": {"content": [{"type": "text", "text": "Rate limit exceeded"}]},
        },
        # System api_error record
        {
            "type": "system",
            "subtype": "api_error",
            "level": "error",
            "uuid": "sys-err",
            "timestamp": "2026-12-05T07:01:12Z",
            "error": {"message": "529 overloaded"},
        },
    ]

    adapter = ClaudeTranscriptAdapter()
    events = adapter.parse_records(records)
    assert all(validate_event(ev) for ev in events)
    assert all(ev["v"] == PROTOCOL_VERSION and ev["provider"] == "claude" for ev in events)

    types = [ev["type"] for ev in events]
    assert types == [
        "user_message",
        "thinking",
        "assistant_message",
        "tool_start",
        "file_change",
        "tool_start",
        "file_change",
        "tool_start",
        "file_change",
        "usage",
        "tool_result",
        "tool_result",
        "error",
        "error",
    ]

    # Verify user message stripped system-reminder
    assert events[0]["text"] == "Fix bug in app.py"
    assert events[0]["id"] == stable_event_id("claude", "u-1", 0, "user_message")
    assert events[0]["session_id"] == "claude-sess-1"

    # Verify assistant message & model
    assert events[2]["model"] == "claude-sonnet-4-5"

    # Verify file_change events
    edit_fc = events[4]
    assert edit_fc["path"] == "/work/app.py"
    assert edit_fc["action"] == "edit"
    assert "-x = 1" in edit_fc["diff"] and "+x = 2" in edit_fc["diff"]

    write_fc = events[6]
    assert write_fc["path"] == "/work/helper.py"
    assert write_fc["action"] == "write"
    assert "return 42" in write_fc["content"]

    multi_fc = events[8]
    assert multi_fc["path"] == "/work/config.py"
    assert "-DEBUG = True" in multi_fc["diff"]

    # Verify usage
    usage = events[9]
    assert usage["input_tokens"] == 1200
    assert usage["output_tokens"] == 350
    assert usage["cache_read_tokens"] == 800

    # Verify tool_result pairing with tracked tool names
    tr1, tr2 = events[10], events[11]
    assert tr1["tool_id"] == "toolu_edit_1"
    assert tr1["name"] == "Edit"
    assert tr1["output"] == "Edited /work/app.py"
    assert tr1["is_error"] is False
    assert tr2["tool_id"] == "toolu_write_2"
    assert tr2["name"] == "Write"
    assert tr2["is_error"] is True

    # Verify error events
    assert events[12]["message"] == "Rate limit exceeded"
    assert events[13]["message"] == "529 overloaded"
    assert events[13]["recoverable"] is True


# ------------------------------------------------------------------ AGY adapter


def test_agy_transcript_adapter_full_flow():
    records = [
        {
            "step_index": 0,
            "type": "SYSTEM_MESSAGE",
            "content": "Internal bootstrap info",
            "timestamp": "2026-12-05T07:00:00Z",
        },
        {
            "step_index": 1,
            "type": "USER_INPUT",
            "source": "USER_EXPLICIT",
            "timestamp": "2026-12-05T07:00:05Z",
            "content": (
                "<ADDITIONAL_METADATA>cwd=/work</ADDITIONAL_METADATA>\n"
                "<USER_SETTINGS_CHANGE>theme=dark</USER_SETTINGS_CHANGE>\n"
                "<USER_REQUEST>\nSummarize README.md and run tests\n</USER_REQUEST>"
            ),
        },
        {
            "step_index": 2,
            "type": "PLANNER_RESPONSE",
            "model": "gemini-2.5-pro",
            "timestamp": "2026-12-05T07:00:10Z",
            "thinking": "First read README.md, then run pytest.",
            "tool_calls": [
                {
                    "name": "read_file",
                    "args": {"Path": '"/work/README.md"', "StartLine": "1", "EndLine": "50"},
                },
                {
                    "name": "run_command",
                    "args": {"CommandLine": '"pytest -q"', "BypassSandbox": "false"},
                },
            ],
            "input_tokens": 900,
            "output_tokens": 120,
            "cache_read_tokens": 400,
        },
        {
            "step_index": 3,
            "type": "GENERIC",
            "source": "MODEL",
            "timestamp": "2026-12-05T07:00:11Z",
            "content": (
                "Created At: 2026-12-05T07:00:10Z\n"
                "Completed At: 2026-12-05T07:00:11Z\n\n"
                "# Demo Project\nAll good."
            ),
            "truncated_fields": ["content"],
        },
        {
            "step_index": 4,
            "type": "GENERIC",
            "source": "MODEL",
            "timestamp": "2026-12-05T07:00:15Z",
            "content": "Created At: 2026-12-05T07:00:12Z\nCompleted At: 2026-12-05T07:00:15Z\n5 passed in 0.2s",
        },
        {
            "step_index": 5,
            "type": "PLANNER_RESPONSE",
            "model": "gemini-2.5-pro",
            "timestamp": "2026-12-05T07:00:18Z",
            "content": "README describes Demo Project and all 5 tests pass.",
            "input_tokens": 1500,
            "output_tokens": 80,
        },
    ]

    adapter = AgyTranscriptAdapter()
    events = adapter.parse_records(records, session_id="agy-conv-1")
    assert all(validate_event(ev) for ev in events)
    assert all(ev["provider"] == "agy" and ev["session_id"] == "agy-conv-1" for ev in events)

    types = [ev["type"] for ev in events]
    assert types == [
        "user_message",
        "thinking",
        "tool_start",
        "tool_start",
        "usage",
        "tool_result",
        "tool_result",
        "assistant_message",
        "usage",
        "turn_end",
    ]

    # User request body extracted cleanly without metadata tags
    assert events[0]["text"] == "Summarize README.md and run tests"

    # JSON-stringified tool args decoded + normalized canonical keys
    ts1, ts2 = events[2], events[3]
    assert ts1["name"] == "read_file"
    assert ts1["input"] == {
        "Path": "/work/README.md",
        "StartLine": 1,
        "EndLine": 50,
        "file_path": "/work/README.md",
    }
    assert ts2["name"] == "run_command"
    assert ts2["input"] == {
        "CommandLine": "pytest -q",
        "BypassSandbox": False,
        "command": "pytest -q",
    }

    # FIFO pairing of GENERIC tool results + header stripping + truncated flag
    tr1, tr2 = events[5], events[6]
    assert tr1["tool_id"] == ts1["tool_id"]
    assert tr1["name"] == "read_file"
    assert tr1["output"] == "# Demo Project\nAll good."
    assert tr1["truncated"] is True

    assert tr2["tool_id"] == ts2["tool_id"]
    assert tr2["name"] == "run_command"
    assert tr2["output"] == "5 passed in 0.2s"
    assert tr2["truncated"] is False

    # Final turn produces assistant_message + usage + turn_end
    assert events[7]["text"] == "README describes Demo Project and all 5 tests pass."
    assert events[7]["model"] == "gemini-2.5-pro"
    assert events[9]["type"] == "turn_end"


# ------------------------------------------------------------------ Codex adapter


def test_codex_transcript_adapter_full_flow():
    records = [
        {
            "timestamp": "2026-12-05T07:10:00Z",
            "type": "session_meta",
            "payload": {"id": "codex-sess-7", "cwd": "/work/repo"},
        },
        {
            "timestamp": "2026-12-05T07:10:01Z",
            "type": "turn_context",
            "payload": {"model": "o4-mini"},
        },
        {
            "timestamp": "2026-12-05T07:10:02Z",
            "type": "response_item",
            "payload": {
                "id": "ri-1",
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "Check git status"}],
            },
        },
        {
            "timestamp": "2026-12-05T07:10:03Z",
            "type": "response_item",
            "payload": {
                "id": "ri-2",
                "type": "reasoning",
                "summary": [{"type": "summary_text", "text": "Need to run git status in shell."}],
            },
        },
        {
            "timestamp": "2026-12-05T07:10:04Z",
            "type": "response_item",
            "payload": {
                "type": "function_call",
                "call_id": "call_git_1",
                "name": "shell",
                "arguments": '{"command": ["git", "status"]}',
            },
        },
        {
            "timestamp": "2026-12-05T07:10:05Z",
            "type": "response_item",
            "payload": {
                "type": "function_call_output",
                "call_id": "call_git_1",
                "output": '{"output": "fatal: not a git repo", "metadata": {"exit_code": 128}}',
            },
        },
        {
            "timestamp": "2026-12-05T07:10:06Z",
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "info": {
                    "last_token_usage": {
                        "input_tokens": 500,
                        "output_tokens": 90,
                        "cached_input_tokens": 200,
                    }
                },
            },
        },
        {
            "timestamp": "2026-12-05T07:10:07Z",
            "type": "response_item",
            "payload": {
                "id": "ri-3",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "This folder is not a git repository."}],
            },
        },
        {
            "timestamp": "2026-12-05T07:10:08Z",
            "type": "event_msg",
            "payload": {"type": "task_complete", "turn_id": "t-1"},
        },
        {
            "timestamp": "2026-12-05T07:10:09Z",
            "type": "event_msg",
            "payload": {"type": "turn_aborted", "reason": "interrupted"},
        },
    ]

    adapter = CodexTranscriptAdapter()
    events = adapter.parse_records(records)
    assert all(validate_event(ev) for ev in events)
    assert all(ev["provider"] == "codex" and ev["session_id"] == "codex-sess-7" for ev in events)

    types = [ev["type"] for ev in events]
    assert types == [
        "user_message",
        "thinking",
        "tool_start",
        "tool_result",
        "usage",
        "assistant_message",
        "turn_end",
        "notice",
    ]

    assert events[2]["tool_id"] == "call_git_1"
    assert events[2]["input"] == {"command": ["git", "status"]}
    assert events[3]["name"] == "shell"
    assert events[3]["is_error"] is True
    assert events[4]["cache_read_tokens"] == 200
    assert events[5]["model"] == "o4-mini"
    assert events[7]["kind"] == "interrupted"
    assert events[7]["detail"] == "interrupted"


# ------------------------------------------------------------------ registry & end-to-end


def test_registry_get_adapter_and_detect_provider():
    assert isinstance(get_adapter("claude"), ClaudeTranscriptAdapter)
    assert isinstance(get_adapter("agy"), AgyTranscriptAdapter)
    assert isinstance(get_adapter("codex"), CodexTranscriptAdapter)
    with pytest.raises(ValueError):
        get_adapter("unknown-agent")

    assert detect_provider(command="/usr/local/bin/claude --resume") == "claude"
    assert detect_provider(command="env TERM=xterm agy") == "agy"
    assert detect_provider(command="npx @openai/codex --model o4-mini") == "codex"
    assert detect_provider(command="bash -l", title="strategy meeting") == "shell"
    assert detect_provider(title="Antigravity Workbench") == "agy"
    assert detect_provider(
        command="zsh",
        hook_meta={"transcript_path": "/work/.claude/projects/demo/abc.jsonl"},
    ) == "claude"
    assert detect_provider(hook_meta={"provider": "codex"}) == "codex"


def test_read_chat_history_and_delta_end_to_end(tmp_path):
    root = tmp_path / "transcripts"
    root.mkdir()
    fp = root / "session.jsonl"

    initial_records = [
        {
            "type": "user",
            "uuid": f"u-{i}",
            "timestamp": f"2026-12-05T07:20:{i:02d}Z",
            "message": {"role": "user", "content": f"消息 {i}"},
        }
        for i in range(6)
    ]
    _write_jsonl(fp, initial_records)

    # 1. History tail page
    h1 = read_chat_history("claude", str(fp), session_id="s1", limit=4, extra_roots=[str(root)])
    assert h1["ok"] is True
    assert h1["provider"] == "claude"
    assert [e["text"] for e in h1["events"]] == ["消息 2", "消息 3", "消息 4", "消息 5"]
    assert h1["has_more"] is True

    # 2. Load older page
    h0 = read_chat_history(
        "claude",
        str(fp),
        session_id="s1",
        before_offset=h1["next_before_offset"],
        limit=4,
        extra_roots=[str(root)],
    )
    assert h0["ok"] is True
    assert [e["text"] for e in h0["events"]] == ["消息 0", "消息 1"]
    assert h0["has_more"] is False

    # 3. Append a partial line (mid-UTF-8!) and poll delta — must hold offset at line boundary
    new_rec = {
        "type": "assistant",
        "uuid": "a-new",
        "timestamp": "2026-12-05T07:21:00Z",
        "message": {"model": "claude-sonnet-4-5", "content": [{"type": "text", "text": "你好增量"}]},
    }
    raw_new = (json.dumps(new_rec, ensure_ascii=False) + "\n").encode("utf-8")
    cut = raw_new.index("增".encode("utf-8")) + 1
    with open(fp, "ab") as fh:
        fh.write(raw_new[:cut])

    d1 = read_chat_delta(
        "claude",
        str(fp),
        session_id="s1",
        offset=h1["end_offset"],
        inode=h1["inode"],
        extra_roots=[str(root)],
    )
    assert d1["ok"] is True
    assert d1["events"] == []
    assert d1["offset"] == h1["end_offset"]
    assert d1["compacted"] is False

    # 4. Finish flushing the line and poll delta again
    with open(fp, "ab") as fh:
        fh.write(raw_new[cut:])

    d2 = read_chat_delta(
        "claude",
        str(fp),
        session_id="s1",
        offset=d1["offset"],
        inode=d1["inode"],
        extra_roots=[str(root)],
    )
    assert d2["ok"] is True
    assert d2["compacted"] is False
    assert len(d2["events"]) == 1
    assert d2["events"][0]["type"] == "assistant_message"
    assert d2["events"][0]["text"] == "你好增量"

    # 5. Truncate/compact file and poll delta
    _write_jsonl(
        fp,
        [
            {
                "type": "user",
                "uuid": "u-compact",
                "timestamp": "2026-12-05T07:22:00Z",
                "message": {"role": "user", "content": "after compaction"},
            }
        ],
    )
    d3 = read_chat_delta(
        "claude",
        str(fp),
        session_id="s1",
        offset=d2["offset"],
        inode=d2["inode"],
        extra_roots=[str(root)],
    )
    assert d3["ok"] is True
    assert d3["compacted"] is True
    assert [e["text"] for e in d3["events"]] == ["after compaction"]

    # 6. Path traversal fails closed in high-level helpers too
    outside = tmp_path / "escape.jsonl"
    outside.write_text("{}\n", encoding="utf-8")
    with pytest.raises(ValueError):
        read_chat_history("claude", str(outside), extra_roots=[str(root)])
    with pytest.raises(ValueError):
        read_chat_delta("claude", str(outside), extra_roots=[str(root)])


# ------------------------------------------------------------------ O(1) discovery & 404 fallback


def test_discover_claude_transcript_o1_and_provider_normalization(tmp_path):
    from kore.chat.registry import _discover_claude_transcript, resolve_session

    # 1. Provider normalization: antigravity-cli/brain/ or `agy` command -> "agy" (not "claude")
    assert detect_provider(
        command="node",
        hook_meta={
            "agent": "claude",
            "hook_event_name": "Stop",
            "transcript_path": "/tmp/fakehome/.gemini/antigravity-cli/brain/abc/.system_generated/logs/transcript.jsonl",
        },
    ) == "agy"
    assert detect_provider(
        command="agy",
        hook_meta={"agent": "claude", "hook_event_name": "Stop"},
    ) == "agy"

    # 2. O(1) single-dir Claude transcript discovery skips agent-* and claimed transcripts
    claude_root = tmp_path / "claude_projects"
    work_cwd = "/work/demo_app.v2"
    proj_dir = claude_root / "-work-demo-app-v2"
    proj_dir.mkdir(parents=True)

    claimed_file = proj_dir / "11111111-1111-1111-1111-111111111111.jsonl"
    unclaimed_file = proj_dir / "22222222-2222-2222-2222-222222222222.jsonl"
    subagent_file = proj_dir / "agent-sub-9999.jsonl"
    _write_jsonl(claimed_file, [{"type": "user", "uuid": "u1", "message": {"content": "other"}}])
    _write_jsonl(unclaimed_file, [{"type": "user", "uuid": "u2", "message": {"content": "target"}}])
    _write_jsonl(subagent_file, [{"type": "user", "uuid": "u3", "message": {"content": "sub"}}])

    now = os.path.getmtime(str(unclaimed_file))
    # Make subagent newest, claimed second newest, unclaimed third newest
    os.utime(str(unclaimed_file), (now - 20, now - 20))
    os.utime(str(claimed_file), (now - 10, now - 10))
    os.utime(str(subagent_file), (now, now))

    state_dir = tmp_path / "agent-state"
    state_dir.mkdir()
    # Another live session claims claimed_file
    (state_dir / "kore-other.json").write_text(
        json.dumps({"state": "idle", "agent": "claude", "transcript_path": str(claimed_file)}),
        encoding="utf-8",
    )
    # Target session hook meta lacks transcript_path
    target_hook = {"state": "idle", "agent": "claude", "cwd": work_cwd}
    (state_dir / "kore-arena.json").write_text(json.dumps(target_hook), encoding="utf-8")

    disc_path, disc_sid = _discover_claude_transcript(
        work_cwd,
        session_name="kore-arena",
        agent_state_dir=str(state_dir),
        extra_roots=[str(claude_root)],
    )
    assert disc_path == os.path.realpath(str(unclaimed_file))
    assert disc_sid == "22222222-2222-2222-2222-222222222222"

    resolved = resolve_session(
        "kore-arena",
        cwd=work_cwd,
        hook_meta=target_hook,
        agent_state_dir=str(state_dir),
        extra_roots=[str(claude_root)],
    )
    assert resolved["provider"] == "claude"
    assert resolved["transcript_path"] == os.path.realpath(str(unclaimed_file))
    assert resolved["provider_session_id"] == "22222222-2222-2222-2222-222222222222"


def test_koreops_remote_404_fallback_history_delta_send_cancel_handoff(tmp_path, monkeypatch):
    import subprocess
    import threading
    import urllib.error
    from kore import koreops

    # Create a fake remote Claude transcript + hook state under isolated HOME & KORE_RUNTIME_DIR
    fake_home = tmp_path / "rhome"
    fake_rt = tmp_path / "rrun"
    proj_dir = fake_home / ".claude" / "projects" / "-tmp-remote-work"
    proj_dir.mkdir(parents=True)
    tpath = proj_dir / "remote-sid-1.jsonl"
    _write_jsonl(
        tpath,
        [
            {"type": "api-request-blob", "uuid": "noise-1", "blob": "x" * 2048},
            {
                "type": "user",
                "uuid": "ru-1",
                "timestamp": "2026-12-05T08:00:00Z",
                "message": {"role": "user", "content": "远端节点你好"},
            },
            {
                "type": "assistant",
                "uuid": "ra-1",
                "timestamp": "2026-12-05T08:00:02Z",
                "message": {
                    "id": "m-r1",
                    "model": "claude-sonnet-4-5",
                    "content": [{"type": "text", "text": "收到，远端已响应"}],
                },
            },
        ],
    )
    sdir = fake_rt / "agent-state"
    sdir.mkdir(parents=True)
    (sdir / "kore-rem1.json").write_text(
        json.dumps(
            {
                "state": "idle",
                "agent": "claude",
                "provider_session_id": "remote-sid-1",
                "transcript_path": str(tpath),
                "cwd": "/tmp/remote/work",
            }
        ),
        encoding="utf-8",
    )

    sh_calls: list[str] = []
    keys_calls: list[tuple[str, str, str]] = []
    lock_obj = threading.Lock()

    class FakeOldAgentBridge:
        TMUX_PREFIX = "kore-"

        def validate_ip(self, ip: str) -> str:
            return ip

        def norm_name(self, name: str) -> str:
            return name if name.startswith("kore-") else "kore-" + name

        def session_lock(self, _ip: str, _name: str):
            return lock_obj

        def has_session(self, _ip: str, _name: str) -> bool:
            return True

        def mark_busy(self, _ip: str, _name: str) -> None:
            pass

        def send_keys(self, ip: str, name: str, literal: str | None = None, key: str | None = None) -> None:
            # Mirrors kore-bridge.send_keys (raises on failure, returns None).
            keys_calls.append((ip, name, key))

        def node_runtime_call(self, _ip: str, op: str, _params: dict, _timeout: int = 30) -> dict:
            raise urllib.error.HTTPError(
                f"http://10.0.0.2:7701/runtime?op={op}", 404, "Not Found", {}, None
            )

        def sh(self, _ip: str, cmd: str, timeout: int = 25) -> dict:
            sh_calls.append(cmd)
            if "tmux send-keys" in cmd or "tmux display-message" in cmd and "pane_in_mode" in cmd:
                return {"stdout": "", "stderr": "", "rc": 0}
            env = dict(os.environ)
            env["HOME"] = str(fake_home)
            env["KORE_RUNTIME_DIR"] = str(fake_rt)
            env["TMUX_TMPDIR"] = str(tmp_path / "no-tmux")
            r = subprocess.run(cmd, shell=True, capture_output=True, text=True, timeout=timeout, env=env)
            return {"stdout": r.stdout, "stderr": r.stderr, "rc": r.returncode}

    br = FakeOldAgentBridge()

    # 1. chat_history falls back on 404 and returns normalized ChatEvent v1
    hist = koreops._read_dispatch(
        "chat",
        {"node_ip": "10.0.0.2", "op": "chat_history", "params": {"session": "kore-rem1", "limit": 20}},
        br,
    )
    assert hist["ok"] is True, hist
    assert hist["provider"] == "claude"
    assert hist["runtime"] == "tmux"
    assert hist["transcript_bound"] is True
    assert [e["type"] for e in hist["events"]] == ["user_message", "assistant_message"]
    assert hist["events"][0]["text"] == "远端节点你好"
    assert hist["events"][1]["text"] == "收到，远端已响应"

    # 2. chat_delta falls back on 404 and picks up appended record
    with open(tpath, "a", encoding="utf-8") as fh:
        fh.write(
            json.dumps(
                {
                    "type": "assistant",
                    "uuid": "ra-2",
                    "timestamp": "2026-12-05T08:00:10Z",
                    "message": {"id": "m-r2", "content": [{"type": "text", "text": "增量到达"}]},
                },
                ensure_ascii=False,
            )
            + "\n"
        )
    delta = koreops._read_dispatch(
        "chat",
        {
            "node_ip": "10.0.0.2",
            "op": "chat_delta",
            "params": {"session": "kore-rem1", "offset": hist["end_offset"], "inode": hist["inode"]},
        },
        br,
    )
    assert delta["ok"] is True, delta
    assert delta["compacted"] is False
    assert [e["text"] for e in delta["events"]] == ["增量到达"]

    # 3. chat_send falls back to tmux delivery on 404
    send_res = koreops._chat_write_exec(br, "10.0.0.2", "rem1", {"op": "send", "text": "hello remote"})
    assert send_res["ok"] is True and send_res["runtime"] == "tmux"
    assert any("tmux send-keys" in c for c in sh_calls)

    # 4. chat_cancel falls back to tmux C-c on 404
    cancel_res = koreops._chat_write_exec(br, "10.0.0.2", "rem1", {"op": "cancel"})
    assert cancel_res["ok"] is True
    assert keys_calls == [("10.0.0.2", "kore-rem1", "C-c")]

    # 5. chat_handoff returns clear upgrade prompt on 404
    hoff_res = koreops._chat_write_exec(
        br, "10.0.0.2", "rem1", {"op": "handoff", "target_runtime": "structured", "mode": "resume"}
    )
    assert hoff_res["ok"] is False
    assert "升级并重启" in hoff_res["error"]


def test_read_chat_history_multimegabyte_noisy_reverse_chunks_exact_pagination(tmp_path):
    """Single-pass reverse chunk reader handles 3+ MiB noisy transcripts cleanly with exact pagination."""
    from kore.chat.registry import _RENDERABLE_TYPES

    root = tmp_path / "big_transcripts"
    root.mkdir()
    fp = root / "noisy-big.jsonl"

    records: list[dict] = []
    # Build 20 turns separated by huge api-request-blob noise (> 3.5 MiB total),
    # including individual noise lines > 300 KiB that span multiple 256 KiB reverse chunks.
    big_blob = "N" * (160 * 1024)
    huge_blob = "H" * (320 * 1024)

    for i in range(20):
        records.append(
            {
                "type": "api-request-blob",
                "uuid": f"noise-pre-{i}",
                "blob": huge_blob if i % 4 == 0 else big_blob,
            }
        )
        records.append(
            {
                "type": "user",
                "uuid": f"u-{i}",
                "timestamp": f"2026-12-06T07:{i:02d}:00Z",
                "message": {"role": "user", "content": f"第 {i} 轮中文提问 🚀"},
            }
        )
        if i % 3 == 0:
            # Turn with tool_use + subsequent tool_result to verify pairing stays intact
            records.append(
                {
                    "type": "assistant",
                    "uuid": f"a-tool-{i}",
                    "timestamp": f"2026-12-06T07:{i:02d}:01Z",
                    "message": {
                        "id": f"m-tool-{i}",
                        "model": "claude-sonnet-4-5",
                        "content": [
                            {
                                "type": "tool_use",
                                "id": f"toolu_{i}",
                                "name": "Bash",
                                "input": {"command": f"echo turn-{i}"},
                            }
                        ],
                    },
                }
            )
            records.append(
                {
                    "type": "user",
                    "uuid": f"u-tr-{i}",
                    "timestamp": f"2026-12-06T07:{i:02d}:02Z",
                    "message": {
                        "role": "user",
                        "content": [
                            {
                                "type": "tool_result",
                                "tool_use_id": f"toolu_{i}",
                                "content": f"turn-{i}",
                                "is_error": False,
                            }
                        ],
                    },
                }
            )
        records.append(
            {
                "type": "assistant",
                "uuid": f"a-{i}",
                "timestamp": f"2026-12-06T07:{i:02d}:05Z",
                "message": {
                    "id": f"m-{i}",
                    "model": "claude-sonnet-4-5",
                    "content": [{"type": "text", "text": f"第 {i} 轮助手回复完成"}],
                    "usage": {"input_tokens": 100 + i, "output_tokens": 50 + i},
                },
            }
        )

    _write_jsonl(fp, records)
    total_size = os.path.getsize(fp)
    assert total_size > 3 * 1024 * 1024

    # Ground truth via forward full-file parse
    full_events = ClaudeTranscriptAdapter().parse_records(records, session_id="big-sess")
    expected_renderable = [ev for ev in full_events if ev["type"] in _RENDERABLE_TYPES]
    assert len(expected_renderable) == 47  # 20 user + 20 assistant + 7 tool_start

    # 1. Tail page returns the exact latest `limit` renderable events in chronological order
    page_limit = 10
    first_page = read_chat_history(
        "claude",
        str(fp),
        session_id="big-sess",
        limit=page_limit,
        extra_roots=[str(root)],
    )
    assert first_page["ok"] is True
    assert first_page["has_more"] is True
    assert first_page["next_before_offset"] is not None
    assert first_page["end_offset"] == total_size

    first_renderable = [ev for ev in first_page["events"] if ev["type"] in _RENDERABLE_TYPES]
    assert [ev["id"] for ev in first_renderable] == [
        ev["id"] for ev in expected_renderable[-page_limit:]
    ]

    # 2. Paginate all the way back to byte 0 without duplicating or dropping a single event
    pages = [first_page["events"]]
    before = first_page["next_before_offset"]
    while True:
        pg = read_chat_history(
            "claude",
            str(fp),
            session_id="big-sess",
            before_offset=before,
            limit=page_limit,
            extra_roots=[str(root)],
        )
        assert pg["ok"] is True
        # Every tool_result inside a page that also has its tool_start must preserve tool name
        page_tool_ids = {ev["tool_id"] for ev in pg["events"] if ev["type"] == "tool_start"}
        for ev in pg["events"]:
            if ev["type"] == "tool_result" and ev["tool_id"] in page_tool_ids:
                assert ev["name"] == "Bash"

        pages.append(pg["events"])
        if not pg["has_more"]:
            assert pg["next_before_offset"] is None
            break
        assert pg["next_before_offset"] is not None
        assert pg["next_before_offset"] < before
        before = pg["next_before_offset"]

    # Reassemble oldest -> newest and compare every event ID & payload against full parse
    reassembled = []
    for batch in reversed(pages):
        reassembled.extend(batch)

    reassembled_ids = [ev["id"] for ev in reassembled]
    assert len(reassembled_ids) == len(set(reassembled_ids)), "duplicate events across pages"
    assert reassembled_ids == [ev["id"] for ev in full_events]
    assert [ev["text"] for ev in reassembled if ev["type"] == "user_message"] == [
        f"第 {i} 轮中文提问 🚀" for i in range(20)
    ]
    assert [ev["text"] for ev in reassembled if ev["type"] == "assistant_message"] == [
        f"第 {i} 轮助手回复完成" for i in range(20)
    ]

    # 3. Verify EOF incomplete trailing line protection still holds end_offset cleanly
    partial = b'{"type":"user","uuid":"u-partial","message":{"content":"\xe4\xb8'
    with open(fp, "ab") as fh:
        fh.write(partial)
    tail_with_partial = read_chat_history(
        "claude",
        str(fp),
        session_id="big-sess",
        limit=5,
        extra_roots=[str(root)],
    )
    assert tail_with_partial["ok"] is True
    assert tail_with_partial["end_offset"] == total_size
    assert [ev["id"] for ev in tail_with_partial["events"] if ev["type"] in _RENDERABLE_TYPES] == [
        ev["id"] for ev in expected_renderable[-5:]
    ]



# ------------------------------------------------------------------ Structured events & subagent isolation


def test_claude_task_notifications_and_system_preamble_never_emit_user_message():
    records = [
        # 1. Pure [SYSTEM NOTIFICATION - NOT USER INPUT] preamble without XML -> suppressed completely
        {
            "type": "user",
            "uuid": "u-preamble",
            "timestamp": "2026-12-06T08:00:00Z",
            "message": {
                "role": "user",
                "content": "[SYSTEM NOTIFICATION - NOT USER INPUT]\nBackground tasks are running.",
            },
        },
        # 2. Background Bash spawn + tool_result with background task ID
        {
            "type": "assistant",
            "uuid": "a-bg-bash",
            "timestamp": "2026-12-06T08:00:01Z",
            "message": {
                "id": "m-bg-bash",
                "content": [
                    {
                        "type": "tool_use",
                        "id": "toolu_bg_1",
                        "name": "Bash",
                        "input": {
                            "command": "pytest -q tests/",
                            "description": "Run test suite in background",
                            "run_in_background": True,
                        },
                    }
                ],
            },
        },
        {
            "type": "user",
            "uuid": "u-bg-res",
            "timestamp": "2026-12-06T08:00:02Z",
            "message": {
                "role": "user",
                "content": [
                    {
                        "type": "tool_result",
                        "tool_use_id": "toolu_bg_1",
                        "content": "Command running in background with ID: bg_shell_42. Output is being written to: /tmp/bg_42.log",
                        "is_error": False,
                    }
                ],
            },
        },
        # 3. <task-notification> for that background shell (with origin.kind == "task-notification")
        {
            "type": "user",
            "uuid": "u-tn-bg",
            "origin": {"kind": "task-notification"},
            "timestamp": "2026-12-06T08:00:10Z",
            "message": {
                "role": "user",
                "content": (
                    "[SYSTEM NOTIFICATION - NOT USER INPUT]\n"
                    "<task-notification>\n"
                    "<task-id>bg_shell_42</task-id>\n"
                    "<tool-use-id>toolu_bg_1</tool-use-id>\n"
                    "<output-file>/tmp/bg_42.log</output-file>\n"
                    "<status>completed</status>\n"
                    "<summary>Background command \"Run test suite\" completed (exit code 0)</summary>\n"
                    "<result>42 passed in 1.3s</result>\n"
                    "<usage><duration_ms>1300</duration_ms></usage>\n"
                    "</task-notification>"
                ),
            },
        },
        # 4. Standalone <task-notification> mentioning "Agent ..." -> subagent_update
        {
            "type": "user",
            "uuid": "u-tn-agent",
            "origin": {"kind": "task-notification"},
            "timestamp": "2026-12-06T08:00:20Z",
            "message": {
                "role": "user",
                "content": (
                    "<task-notification>\n"
                    "<task-id>a-researcher-7</task-id>\n"
                    "<status>failed</status>\n"
                    "<summary>Agent \"researcher\" failed with error</summary>\n"
                    "<result>timeout fetching schema</result>\n"
                    "<usage><total_tokens>12345</total_tokens><duration_ms>8900</duration_ms></usage>\n"
                    "</task-notification>"
                ),
            },
        },
        # 5. Killed background shell notification
        {
            "type": "user",
            "uuid": "u-tn-killed",
            "timestamp": "2026-12-06T08:00:25Z",
            "message": {
                "role": "user",
                "content": (
                    "<task-notification>\n"
                    "<task-id>shell_kill_9</task-id>\n"
                    "<status>killed</status>\n"
                    "<summary>Long watcher stopped</summary>\n"
                    "</task-notification>"
                ),
            },
        },
    ]

    adapter = ClaudeTranscriptAdapter()
    events = adapter.parse_records(records, session_id="s-tn")
    assert all(validate_event(ev) for ev in events)
    # CRITICAL: zero user_message events from any task-notification or system preamble!
    assert [ev for ev in events if ev["type"] == "user_message"] == []

    assert [ev["type"] for ev in events] == [
        "background_task",  # Bash(run_in_background=True) start
        "background_task",  # tool_result linking bg_shell_42
        "background_task",  # <task-notification> completion
        "subagent_update",  # Agent summary notification
        "background_task",  # killed notification
    ]

    bg_start, bg_linked, bg_done, sub_fail, bg_killed = events
    assert bg_start["task_id"] == "toolu_bg_1"
    assert bg_start["kind"] == "shell"
    assert bg_start["state"] == "working"
    assert bg_start["command"] == "pytest -q tests/"

    assert bg_linked["task_id"] == "bg_shell_42"
    assert bg_linked["tool_id"] == "toolu_bg_1"
    assert bg_linked["state"] == "working"
    assert bg_linked["output_file"] == "/tmp/bg_42.log"

    assert bg_done["task_id"] == "bg_shell_42"
    assert bg_done["state"] == "completed"
    assert bg_done["output"] == "42 passed in 1.3s"
    assert bg_done["output_file"] == "/tmp/bg_42.log"
    assert bg_done["duration_ms"] == 1300

    assert sub_fail["agent_id"] == "a-researcher-7"
    assert sub_fail["state"] == "failed"
    assert sub_fail["tokens"] == 12345
    assert sub_fail["duration_ms"] == 8900
    assert sub_fail["has_transcript"] is True
    assert sub_fail["result"] == "timeout fetching schema"

    assert bg_killed["task_id"] == "shell_kill_9"
    assert bg_killed["state"] == "stopped"


def test_claude_isolation_sidechain_parent_synthetic_compact_and_queued_prompts():
    records = [
        # Sidechain record -> excluded
        {
            "type": "assistant",
            "isSidechain": True,
            "uuid": "sc-1",
            "message": {"content": [{"type": "text", "text": "sidechain leak"}]},
        },
        # parent_tool_use_id -> excluded
        {
            "type": "assistant",
            "parent_tool_use_id": "toolu_agent_1",
            "uuid": "pt-1",
            "message": {"content": [{"type": "text", "text": "subagent prose leak"}]},
        },
        # parentToolUseID (camelCase) -> excluded
        {
            "type": "user",
            "parentToolUseID": "toolu_agent_1",
            "uuid": "pt-2",
            "message": {"role": "user", "content": "subagent prompt leak"},
        },
        # isSynthetic pure text -> excluded
        {
            "type": "user",
            "isSynthetic": True,
            "uuid": "syn-1",
            "message": {"role": "user", "content": "synthetic injection"},
        },
        # isCompactSummary pure text -> excluded
        {
            "type": "user",
            "isCompactSummary": True,
            "uuid": "cs-1",
            "message": {"role": "user", "content": "This session is being continued from a previous conversation..."},
        },
        # isSynthetic carrying a genuine tool_result -> tool_result kept, text dropped
        {
            "type": "user",
            "isSynthetic": True,
            "uuid": "syn-tr",
            "timestamp": "2026-12-06T08:05:00Z",
            "message": {
                "role": "user",
                "content": [
                    {"type": "text", "text": "injected text must be dropped"},
                    {"type": "tool_result", "tool_use_id": "toolu_ok", "content": "real tool out"},
                ],
            },
        },
        # Human queued_command attachment -> decoded as user_message
        {
            "type": "attachment",
            "uuid": "att-human",
            "timestamp": "2026-12-06T08:05:05Z",
            "attachment": {
                "type": "queued_command",
                "commandMode": "prompt",
                "origin": {"kind": "human"},
                "prompt": "Also check edge cases please",
            },
        },
        # Legacy queued_command attachment (no origin) -> decoded as user_message
        {
            "type": "attachment",
            "uuid": "att-legacy",
            "timestamp": "2026-12-06T08:05:06Z",
            "attachment": {
                "type": "queued_command",
                "commandMode": "prompt",
                "prompt": "Legacy queued prompt",
            },
        },
        # Non-human queued_command attachment (origin.kind == task-notification) -> excluded
        {
            "type": "attachment",
            "uuid": "att-nonhuman",
            "attachment": {
                "type": "queued_command",
                "commandMode": "prompt",
                "origin": {"kind": "task-notification"},
                "prompt": "internal queue item",
            },
        },
    ]

    adapter = ClaudeTranscriptAdapter()
    events = adapter.parse_records(records, session_id="s-iso")
    assert all(validate_event(ev) for ev in events)
    assert [(ev["type"], ev.get("text") or ev.get("output")) for ev in events] == [
        ("tool_result", "real tool out"),
        ("user_message", "Also check edge cases please"),
        ("user_message", "Legacy queued prompt"),
    ]


def test_claude_agent_spawn_todos_tasks_question_compaction_and_interrupted():
    records = [
        # 1. Agent spawn + async Spawned successfully tool_result + completion notification
        {
            "type": "assistant",
            "uuid": "a-agent",
            "timestamp": "2026-12-06T08:10:00Z",
            "message": {
                "id": "m-agent",
                "content": [
                    {
                        "type": "tool_use",
                        "id": "toolu_agent_99",
                        "name": "Agent",
                        "input": {
                            "name": "extract-pipeline",
                            "description": "Extract data pipeline",
                            "subagent_type": "general-purpose",
                            "model": "sonnet",
                        },
                    }
                ],
            },
        },
        {
            "type": "user",
            "uuid": "u-agent-spawn",
            "timestamp": "2026-12-06T08:10:01Z",
            "message": {
                "role": "user",
                "content": [
                    {
                        "type": "tool_result",
                        "tool_use_id": "toolu_agent_99",
                        "content": (
                            "Spawned successfully. (This tool result is internal metadata.)\n"
                            "agent_id: aextract-pipeline-1234\n"
                            "name: extract-pipeline"
                        ),
                    }
                ],
            },
        },
        {
            "type": "user",
            "uuid": "u-agent-done",
            "origin": {"kind": "task-notification"},
            "timestamp": "2026-12-06T08:10:30Z",
            "message": {
                "role": "user",
                "content": (
                    "<task-notification>\n"
                    "<task-id>aextract-pipeline-1234</task-id>\n"
                    "<tool-use-id>toolu_agent_99</tool-use-id>\n"
                    "<status>completed</status>\n"
                    "<summary>Pipeline extracted 12 stages</summary>\n"
                    "<result>All 12 stages exported cleanly.</result>\n"
                    "<usage><total_tokens>4500</total_tokens><duration_ms>29000</duration_ms></usage>\n"
                    "</task-notification>"
                ),
            },
        },
        # 2. TodoWrite -> task_list (trivial tool_result suppressed)
        {
            "type": "assistant",
            "uuid": "a-todo",
            "timestamp": "2026-12-06T08:11:00Z",
            "message": {
                "id": "m-todo",
                "content": [
                    {
                        "type": "tool_use",
                        "id": "toolu_todo_1",
                        "name": "TodoWrite",
                        "input": {
                            "todos": [
                                {"id": "1", "content": "Read spec", "status": "completed"},
                                {"id": "2", "content": "Implement decoder", "activeForm": "Implementing decoder", "status": "in_progress"},
                            ]
                        },
                    }
                ],
            },
        },
        {
            "type": "user",
            "uuid": "u-todo-ack",
            "message": {
                "role": "user",
                "content": [{"type": "tool_result", "tool_use_id": "toolu_todo_1", "content": "Todos updated"}],
            },
        },
        # 3. TaskCreate + TaskUpdate -> stateful task_list
        {
            "type": "assistant",
            "uuid": "a-tc",
            "timestamp": "2026-12-06T08:11:10Z",
            "message": {
                "id": "m-tc",
                "content": [
                    {
                        "type": "tool_use",
                        "id": "toolu_tc_1",
                        "name": "TaskCreate",
                        "input": {"subject": "Audit events", "activeForm": "Auditing events"},
                    },
                    {
                        "type": "tool_use",
                        "id": "toolu_tu_1",
                        "name": "TaskUpdate",
                        "input": {"taskId": "1", "status": "completed"},
                    },
                ],
            },
        },
        # 4. AskUserQuestion + answer tool_result -> question(answered=False) then question(answered=True)
        {
            "type": "assistant",
            "uuid": "a-ask",
            "timestamp": "2026-12-06T08:12:00Z",
            "message": {
                "id": "m-ask",
                "content": [
                    {
                        "type": "tool_use",
                        "id": "toolu_ask_1",
                        "name": "AskUserQuestion",
                        "input": {
                            "questions": [
                                {
                                    "header": "Deployment",
                                    "question": "Which port should we bind?",
                                    "multiSelect": False,
                                    "options": [
                                        {"label": "8427", "description": "Default Kore port"},
                                        {"label": "8500", "description": "Staging port"},
                                    ],
                                }
                            ]
                        },
                    }
                ],
            },
        },
        {
            "type": "user",
            "uuid": "u-ask-ans",
            "timestamp": "2026-12-06T08:12:10Z",
            "message": {
                "role": "user",
                "content": [{"type": "tool_result", "tool_use_id": "toolu_ask_1", "content": "8427"}],
            },
        },
        # 5. system compact_boundary -> notice(kind="compaction")
        {
            "type": "system",
            "subtype": "compact_boundary",
            "uuid": "sys-compact",
            "timestamp": "2026-12-06T08:13:00Z",
            "compactMetadata": {"preTokens": 180000, "postTokens": 24000},
        },
        # 6. system api_retry -> notice(kind="api_retry")
        {
            "type": "system",
            "subtype": "api_retry",
            "uuid": "sys-retry",
            "timestamp": "2026-12-06T08:13:05Z",
            "attempt": 1,
            "max_retries": 3,
            "error_status": 529,
        },
        # 7. Interrupted user marker -> notice(kind="interrupted") instead of user_message
        {
            "type": "user",
            "uuid": "u-int",
            "timestamp": "2026-12-06T08:14:00Z",
            "message": {"role": "user", "content": "[Request interrupted by user for tool use]"},
        },
    ]

    adapter = ClaudeTranscriptAdapter()
    events = adapter.parse_records(records, session_id="s-struct")
    assert all(validate_event(ev) for ev in events)
    assert [ev["type"] for ev in events] == [
        "subagent_update",  # Agent start
        "subagent_update",  # Async spawn with agent_id & has_transcript=True
        "subagent_update",  # Completion notification
        "task_list",        # TodoWrite
        "task_list",        # TaskCreate
        "task_list",        # TaskUpdate
        "question",         # AskUserQuestion
        "question",         # Answer
        "notice",           # compact_boundary
        "notice",           # api_retry
        "notice",           # interrupted
    ]

    sub_start, sub_spawn, sub_done = events[0], events[1], events[2]
    assert sub_start["agent_id"] == "toolu_agent_99"
    assert sub_start["label"] == "extract-pipeline"
    assert sub_start["agent_type"] == "general-purpose"
    assert sub_start["model"] == "sonnet"
    assert sub_start["state"] == "working"

    assert sub_spawn["agent_id"] == "aextract-pipeline-1234"
    assert sub_spawn["tool_id"] == "toolu_agent_99"
    assert sub_spawn["state"] == "working"
    assert sub_spawn["has_transcript"] is True
    assert "result" not in sub_spawn  # raw internal spawn metadata suppressed

    assert sub_done["agent_id"] == "aextract-pipeline-1234"
    assert sub_done["state"] == "completed"
    assert sub_done["tokens"] == 4500
    assert sub_done["duration_ms"] == 29000
    assert sub_done["summary"] == "Pipeline extracted 12 stages"
    assert sub_done["result"] == "All 12 stages exported cleanly."

    todo_ev, tc_ev, tu_ev = events[3], events[4], events[5]
    assert len(todo_ev["tasks"]) == 2
    assert todo_ev["tasks"][1]["active_form"] == "Implementing decoder"
    assert tc_ev["tasks"] == [{"id": "1", "content": "Audit events", "status": "pending", "active_form": "Auditing events"}]
    assert tu_ev["tasks"] == [{"id": "1", "content": "Audit events", "status": "completed", "active_form": "Auditing events"}]

    q_open, q_ans = events[6], events[7]
    assert q_open["tool_id"] == "toolu_ask_1"
    assert q_open["answered"] is False
    assert q_open["questions"][0]["header"] == "Deployment"
    assert len(q_open["questions"][0]["options"]) == 2
    assert q_ans["answered"] is True
    assert q_ans["answer_text"] == "8427"

    n_compact, n_retry, n_int = events[8], events[9], events[10]
    assert n_compact["kind"] == "compaction"
    assert n_compact["label"] == "上下文已压缩"
    assert n_compact["tokens_before"] == 180000
    assert n_compact["tokens_after"] == 24000

    assert n_retry["kind"] == "api_retry"
    assert n_retry["tone"] == "warn"
    assert "529" in n_retry["detail"]

    assert n_int["kind"] == "interrupted"
    assert n_int["label"] == "已中断当前轮次"


def test_agy_structured_tools_and_context_summary():
    records = [
        # 1. Compacted context summary -> notice(kind="compaction"), NOT user_message
        {
            "step_index": 1,
            "type": "USER_INPUT",
            "timestamp": "2026-12-06T08:20:00Z",
            "content": "<CONTEXT_SUMMARY>\nHuge compacted history...\n</CONTEXT_SUMMARY>",
        },
        # 2. Planner calls invoke_subagent, update_steps, ask_question, run_command(IsDaemon=true)
        {
            "step_index": 2,
            "type": "PLANNER_RESPONSE",
            "model": "gemini-2.5-pro",
            "timestamp": "2026-12-06T08:20:05Z",
            "tool_calls": [
                {
                    "id": "tc-sub-1",
                    "name": "invoke_subagent",
                    "args": {
                        "TypeName": '"research"',
                        "Role": '"Codebase Researcher"',
                        "Model": '"flash"',
                        "Prompt": '"Inspect the chat event decoders and summarize."',
                    },
                },
                {
                    "id": "tc-steps-1",
                    "name": "update_steps",
                    "args": {
                        "steps": json.dumps([
                            {"title": "Inspect decoders", "status": "done"},
                            {"title": "Implement parser", "status": "in_progress"},
                            {"title": "Run tests", "status": "pending"},
                        ])
                    },
                },
                {
                    "id": "tc-ask-1",
                    "name": "ask_question",
                    "args": {
                        "questions": json.dumps([
                            {
                                "question": "Proceed with deployment?",
                                "is_multi_select": False,
                                "options": ["(Recommended) Yes", "No"],
                            }
                        ])
                    },
                },
                {
                    "id": "tc-daemon-1",
                    "name": "run_command",
                    "args": {
                        "CommandLine": '"uvicorn app:app --port 8427"',
                        "IsDaemon": "true",
                        "toolSummary": '"Dev server startup"',
                    },
                },
            ],
        },
        # 3. FIFO GENERIC results for the 4 calls above
        {
            "step_index": 3,
            "type": "GENERIC",
            "source": "MODEL",
            "timestamp": "2026-12-06T08:20:06Z",
            "content": '{"conversationId": "sub-conv-abcd1234", "status": "launched"}',
        },
        {
            "step_index": 4,
            "type": "GENERIC",
            "source": "MODEL",
            "timestamp": "2026-12-06T08:20:07Z",
            "content": "Steps updated.",
        },
        {
            "step_index": 5,
            "type": "GENERIC",
            "source": "MODEL",
            "timestamp": "2026-12-06T08:20:08Z",
            "content": "(Recommended) Yes",
        },
        {
            "step_index": 6,
            "type": "GENERIC",
            "source": "MODEL",
            "timestamp": "2026-12-06T08:20:09Z",
            "content": "Tool is running as a background task with task id: conv-1/task-99",
        },
    ]

    adapter = AgyTranscriptAdapter()
    events = adapter.parse_records(records, session_id="agy-struct-1")
    assert all(validate_event(ev) for ev in events)
    assert [ev for ev in events if ev["type"] == "user_message"] == []

    assert [ev["type"] for ev in events] == [
        "notice",           # <CONTEXT_SUMMARY>
        "subagent_update",  # invoke_subagent call
        "task_list",        # update_steps call
        "question",         # ask_question call
        "background_task",  # run_command(IsDaemon=true) call
        "subagent_update",  # invoke_subagent result with conversationId
        # update_steps ack suppressed
        "question",         # ask_question answer
        "background_task",  # daemon task result
    ]

    assert events[0]["kind"] == "compaction"
    assert events[0]["label"] == "上下文已压缩"

    sub_call, sub_res = events[1], events[5]
    assert sub_call["agent_id"] == "tc-sub-1"
    assert sub_call["label"] == "Codebase Researcher"
    assert sub_call["agent_type"] == "research"
    assert sub_call["model"] == "flash"
    assert sub_res["agent_id"] == "sub-conv-abcd1234"
    assert sub_res["tool_id"] == "tc-sub-1"
    assert sub_res["has_transcript"] is True
    assert sub_res["state"] == "working"

    assert events[2]["tasks"] == [
        {"content": "Inspect decoders", "status": "completed"},
        {"content": "Implement parser", "status": "in_progress"},
        {"content": "Run tests", "status": "pending"},
    ]

    assert events[3]["answered"] is False
    assert events[3]["questions"][0]["options"][0]["label"] == "(Recommended) Yes"
    assert events[6]["answered"] is True
    assert events[6]["answer_text"] == "(Recommended) Yes"

    assert events[4]["kind"] == "shell"
    assert events[4]["label"] == "Dev server startup"
    assert events[7]["task_id"] == "conv-1/task-99"
    assert events[7]["state"] == "working"


def test_claude_stream_isolation_and_structured_events(tmp_path):
    from kore.chat.runtime.claude_stream import _ClaudeStreamState, translate_claude_message

    st = _ClaudeStreamState()

    # Subagent/sidechain stream frames are strictly ignored on main stream
    assert translate_claude_message(
        {
            "type": "stream_event",
            "parent_tool_use_id": "toolu_sub_1",
            "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": "sub prose"}},
        },
        state=st,
    ) == []
    assert translate_claude_message(
        {"type": "assistant", "isSidechain": True, "message": {"content": [{"type": "text", "text": "sidechain"}]}},
        state=st,
    ) == []

    # compact_boundary -> notice
    compact_evs = translate_claude_message(
        {
            "type": "system",
            "subtype": "compact_boundary",
            "compact_metadata": {"pre_tokens": 120000, "post_tokens": 18000},
        },
        state=st,
    )
    assert len(compact_evs) == 1
    assert compact_evs[0]["type"] == "notice"
    assert compact_evs[0]["kind"] == "compaction"
    assert compact_evs[0]["tokens_before"] == 120000
    assert compact_evs[0]["tokens_after"] == 18000

    # task_started + task_notification -> subagent_update
    ts_evs = translate_claude_message(
        {
            "type": "system",
            "subtype": "task_started",
            "task_id": "agent-xyz",
            "tool_use_id": "toolu_ag_1",
            "task_type": "local_agent",
            "description": "Analyze logs",
        },
        state=st,
    )
    assert ts_evs[0]["type"] == "subagent_update"
    assert ts_evs[0]["agent_id"] == "agent-xyz"
    assert ts_evs[0]["state"] == "working"

    tn_evs = translate_claude_message(
        {
            "type": "system",
            "subtype": "task_notification",
            "task_id": "agent-xyz",
            "status": "completed",
            "summary": "Logs analyzed",
            "usage": {"total_tokens": 900, "duration_ms": 1200},
        },
        state=st,
    )
    assert tn_evs[0]["type"] == "subagent_update"
    assert tn_evs[0]["state"] == "completed"
    assert tn_evs[0]["tokens"] == 900

    # TodoWrite + AskUserQuestion + Agent tool_use in assistant frame
    asst_evs = translate_claude_message(
        {
            "type": "assistant",
            "message": {
                "content": [
                    {"type": "tool_use", "id": "tu-td", "name": "TodoWrite", "input": {"todos": [{"content": "Ship", "status": "in_progress"}]}},
                    {"type": "tool_use", "id": "tu-q", "name": "AskUserQuestion", "input": {"questions": [{"question": "Continue?", "options": [{"label": "Yes"}]}]}},
                ]
            },
        },
        state=st,
    )
    assert [e["type"] for e in asst_evs] == ["task_list", "question"]

    # Registry exposes context_tokens and counts new renderable types
    root = tmp_path / "reg_ctx"
    root.mkdir()
    fp = root / "s.jsonl"
    _write_jsonl(
        fp,
        [
            {
                "type": "system",
                "subtype": "compact_boundary",
                "uuid": "c1",
                "compactMetadata": {"preTokens": 90000, "postTokens": 15000},
            },
            {
                "type": "assistant",
                "uuid": "a1",
                "message": {
                    "id": "m1",
                    "content": [{"type": "text", "text": "Ready"}],
                    "usage": {
                        "input_tokens": 2000,
                        "output_tokens": 100,
                        "cache_read_input_tokens": 10000,
                        "cache_creation_input_tokens": 500,
                    },
                },
            },
        ],
    )
    hist = read_chat_history("claude", str(fp), limit=10, extra_roots=[str(root)])
    assert hist["ok"] is True
    assert hist["context_tokens"] == 12500
    assert any(ev["type"] == "notice" and ev["kind"] == "compaction" for ev in hist["events"])
