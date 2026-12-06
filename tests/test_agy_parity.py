"""Comprehensive unit tests for Antigravity transcript, ACP dialect, and subagent discovery parity."""
from __future__ import annotations

import json
import os
import sys
import threading
import time
from pathlib import Path

import pytest

SRC_DIR = str(Path(__file__).resolve().parent.parent / "src")
if SRC_DIR not in sys.path:
    sys.path.insert(0, SRC_DIR)

from kore.chat.events import validate_event
from kore.chat.providers.agy import (
    AgyTranscriptAdapter,
    _normalize_agy_tool_input,
    _parse_duration_ms,
)
from kore.chat.runtime.acp import (
    AcpClient,
    AcpError,
    AcpSession,
    classify_acp_error,
    translate_acp_child_update,
    translate_acp_update,
)
from kore.chat.subagents import list_session_subagents, resolve_subagent_transcript


def _write_jsonl(path: Path, records: list[dict]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8") as fh:
        for rec in records:
            fh.write(json.dumps(rec, ensure_ascii=False) + "\n")


# ---------------------------------------------------------------------------
# 1. AGY SYSTEM_MESSAGE: Subagent completion + multi-message + error/quota
# ---------------------------------------------------------------------------


def test_agy_system_message_subagent_completion_and_agent_message():
    sub_id = "11111111-2222-3333-4444-555555555555"
    records = [
        {
            "step_index": 1,
            "type": "PLANNER_RESPONSE",
            "timestamp": "2026-12-06T10:00:00Z",
            "tool_calls": [
                {
                    "id": "tc-sub-1",
                    "name": "invoke_subagent",
                    "args": {
                        "TypeName": '"research"',
                        "Role": '"Schema Auditor"',
                        "Model": '"flash"',
                        "Prompt": '"Audit event schemas."',
                    },
                }
            ],
        },
        {
            "step_index": 2,
            "type": "GENERIC",
            "source": "MODEL",
            "timestamp": "2026-12-06T10:00:01Z",
            "content": (
                "Created At: 2026-12-06T18:00:01+08:00\n"
                f'Created the following subagent:\n{{"conversationId": "{sub_id}"}}'
            ),
        },
        {
            "step_index": 3,
            "type": "SYSTEM_MESSAGE",
            "source": "SYSTEM",
            "timestamp": "2026-12-06T10:01:05Z",
            "content": (
                "The following is a <SYSTEM_MESSAGE> not actually sent by the user. "
                "It is provided by the system as important information to pay attention to.\n\n"
                "<SYSTEM_MESSAGE>\n"
                f"[Message] timestamp=2026-12-06T10:01:04Z sender={sub_id} "
                "priority=MESSAGE_PRIORITY_HIGH content=Audit complete.\n"
                "All 19 ChatEvent types validated cleanly.\n"
                "</SYSTEM_MESSAGE>"
            ),
        },
    ]

    adapter = AgyTranscriptAdapter()
    events = adapter.parse_records(records, session_id="main-conv-1")
    assert all(validate_event(ev) for ev in events)

    assert [ev["type"] for ev in events] == [
        "subagent_update",  # launch
        "subagent_update",  # conversationId bound
        "agent_message",    # inbound report from subagent
        "subagent_update",  # transitioned to completed
    ]

    msg_ev = events[2]
    assert msg_ev["sender_id"] == sub_id
    assert msg_ev["sender_label"] == "Schema Auditor"
    assert msg_ev["sender_kind"] == "subagent"
    assert msg_ev["direction"] == "inbound"
    assert msg_ev["priority"] == "MESSAGE_PRIORITY_HIGH"
    assert msg_ev["has_transcript"] is True
    assert "Audit complete." in msg_ev["text"]
    assert "Audit complete." in msg_ev["summary"]

    done_ev = events[3]
    assert done_ev["agent_id"] == sub_id
    assert done_ev["tool_id"] == "tc-sub-1"
    assert done_ev["label"] == "Schema Auditor"
    assert done_ev["state"] == "completed"
    assert done_ev["has_transcript"] is True
    assert "All 19 ChatEvent types" in done_ev["result"]


def test_agy_system_message_injected_in_user_input_never_leaks_as_user_bubble():
    parent_uuid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
    records = [
        {
            "step_index": 0,
            "type": "USER_INPUT",
            "timestamp": "2026-12-06T10:02:00Z",
            "content": (
                "The following is a <SYSTEM_MESSAGE> not actually sent by the user.\n\n"
                "<SYSTEM_MESSAGE>\n"
                f"[Message] timestamp=2026-12-06T10:02:00Z sender={parent_uuid} "
                "priority=MESSAGE_PRIORITY_HIGH content=Please inspect the parser.\n"
                "</SYSTEM_MESSAGE>"
            ),
        }
    ]
    adapter = AgyTranscriptAdapter()
    events = adapter.parse_records(records, session_id="child-conv-1")
    assert all(validate_event(ev) for ev in events)
    assert [ev for ev in events if ev["type"] == "user_message"] == []
    assert len(events) == 1
    assert events[0]["type"] == "agent_message"
    assert events[0]["sender_id"] == parent_uuid
    assert events[0]["sender_kind"] == "parent"
    assert events[0]["direction"] == "inbound"
    assert events[0]["has_transcript"] is True


def test_agy_system_message_subagent_quota_error_emits_failed_and_usage_limit():
    sub_id = "22222222-3333-4444-5555-666666666666"
    records = [
        {
            "step_index": 1,
            "type": "SYSTEM_MESSAGE",
            "timestamp": "2026-12-06T10:05:00Z",
            "content": (
                "<SYSTEM_MESSAGE>\n"
                "[Message] timestamp=2026-12-06T10:05:00Z sender=system priority=MESSAGE_PRIORITY_HIGH "
                f'content=The subagent UI Builder (self) with id "{sub_id}" encountered an error '
                "and has either stopped or failed to start execution: RESOURCE_EXHAUSTED (code 429): "
                "Individual quota reached.\n"
                "</SYSTEM_MESSAGE>"
            ),
        }
    ]
    adapter = AgyTranscriptAdapter()
    events = adapter.parse_records(records, session_id="main-1")
    assert all(validate_event(ev) for ev in events)
    assert [ev["type"] for ev in events] == ["subagent_update", "notice"]
    assert events[0]["agent_id"] == sub_id
    assert events[0]["state"] == "failed"
    assert events[1]["kind"] == "usage_limit"
    assert events[1]["tone"] == "warn"
    assert events[1]["can_continue"] is True


# ---------------------------------------------------------------------------
# 2. Auto-backgrounded run_command + SYSTEM_MESSAGE task-* lifecycle
# ---------------------------------------------------------------------------


def test_agy_auto_backgrounded_run_command_and_task_notifications():
    assert _parse_duration_ms("31s") == 31_000
    assert _parse_duration_ms("1m37s") == 97_000
    assert _parse_duration_ms("1h2m3s") == 3_723_000
    assert _parse_duration_ms("450ms") == 450

    tid_ok = "conv-main/task-42"
    tid_fail = "conv-main/task-43"
    tid_cancel = "conv-main/task-44"
    records = [
        {
            "step_index": 1,
            "type": "PLANNER_RESPONSE",
            "timestamp": "2026-12-06T10:10:00Z",
            "tool_calls": [
                {
                    "id": "tc-cmd-1",
                    "name": "run_command",
                    "args": {
                        "CommandLine": '"pytest -q tests"',
                        "Cwd": '"/workspace/app"',
                        "WaitMsBeforeAsync": "5000",
                        "toolSummary": '"Unit test suite"',
                    },
                }
            ],
        },
        {
            "step_index": 2,
            "type": "GENERIC",
            "source": "MODEL",
            "timestamp": "2026-12-06T10:10:05Z",
            "content": (
                "Created At: 2026-12-06T18:10:00+08:00\n"
                f"Tool is running as a background task with task id: {tid_ok}\n"
                "Task Description: pytest -q tests\n"
                "Task logs are available at: file:///tmp/fake-brain/tasks/task-42.log\n"
            ),
        },
        {
            "step_index": 3,
            "type": "SYSTEM_MESSAGE",
            "timestamp": "2026-12-06T10:11:00Z",
            "content": (
                "<SYSTEM_MESSAGE>\n"
                f"[Message] timestamp=2026-12-06T10:11:00Z sender={tid_ok} "
                "priority=MESSAGE_PRIORITY_HIGH "
                "content=Background command is still running after 60s: pytest -q tests\n"
                "</SYSTEM_MESSAGE>"
            ),
        },
        {
            "step_index": 4,
            "type": "SYSTEM_MESSAGE",
            "timestamp": "2026-12-06T10:11:37Z",
            "content": (
                "<SYSTEM_MESSAGE>\n"
                f"[Message] timestamp=2026-12-06T10:11:37Z sender={tid_ok} "
                "priority=MESSAGE_PRIORITY_HIGH "
                f'content=Task id "{tid_ok}" finished with result:\n'
                "Duration: 1m37s\n"
                "Command exited with code 0.\n\n"
                "Command output:\n"
                "42 passed in 96.8s\n"
                "Log: file:///tmp/fake-brain/tasks/task-42.log\n"
                "</SYSTEM_MESSAGE>"
            ),
        },
        {
            "step_index": 5,
            "type": "SYSTEM_MESSAGE",
            "timestamp": "2026-12-06T10:12:00Z",
            "content": (
                "<SYSTEM_MESSAGE>\n"
                f"[Message] timestamp=2026-12-06T10:12:00Z sender={tid_fail} "
                "priority=MESSAGE_PRIORITY_HIGH "
                f'content=Task id "{tid_fail}" finished with result:\n'
                "Duration: 12s\n"
                "Command exited with code 2.\n\n"
                "Command output:\n"
                "AssertionError: boom\n"
                f"[Message] timestamp=2026-12-06T10:12:01Z sender={tid_cancel} "
                "priority=MESSAGE_PRIORITY_HIGH "
                f'content=Task id "{tid_cancel}" canceled by user.\n'
                "</SYSTEM_MESSAGE>"
            ),
        },
    ]

    adapter = AgyTranscriptAdapter()
    events = adapter.parse_records(records, session_id="conv-main")
    assert all(validate_event(ev) for ev in events)

    assert [ev["type"] for ev in events] == [
        "tool_start",
        "background_task",  # auto-backgrounded
        "background_task",  # still running
        "background_task",  # finished exit 0
        "background_task",  # finished exit 2 -> failed
        "background_task",  # canceled -> stopped
    ]

    # tool_start has normalized keys
    assert events[0]["input"]["command"] == "pytest -q tests"
    assert events[0]["input"]["cwd"] == "/workspace/app"
    assert events[0]["input"]["CommandLine"] == "pytest -q tests"

    bg_start = events[1]
    assert bg_start["task_id"] == tid_ok
    assert bg_start["tool_id"] == "tc-cmd-1"
    assert bg_start["state"] == "working"
    assert bg_start["label"] == "Unit test suite"
    assert bg_start["command"] == "pytest -q tests"
    assert bg_start["output_file"] == "/tmp/fake-brain/tasks/task-42.log"

    bg_running = events[2]
    assert bg_running["task_id"] == tid_ok
    assert bg_running["state"] == "working"
    assert bg_running["duration_ms"] == 60_000

    bg_done = events[3]
    assert bg_done["task_id"] == tid_ok
    assert bg_done["state"] == "completed"
    assert bg_done["exit_code"] == 0
    assert bg_done["duration_ms"] == 97_000
    assert bg_done["output_file"] == "/tmp/fake-brain/tasks/task-42.log"
    assert bg_done["output"] == "42 passed in 96.8s"
    assert bg_done["label"] == "Unit test suite"

    bg_fail = events[4]
    assert bg_fail["task_id"] == tid_fail
    assert bg_fail["state"] == "failed"
    assert bg_fail["exit_code"] == 2
    assert bg_fail["duration_ms"] == 12_000
    assert "AssertionError: boom" in bg_fail["output"]

    bg_stop = events[5]
    assert bg_stop["task_id"] == tid_cancel
    assert bg_stop["state"] == "stopped"


# ---------------------------------------------------------------------------
# 3. File editing tools -> unified diff file_change + normalized tool_start
# ---------------------------------------------------------------------------


def test_agy_edit_write_replace_file_changes_and_key_normalization():
    norm = _normalize_agy_tool_input(
        "edit_file",
        {"TargetFile": "/repo/a.py", "TargetContent": "old", "ReplacementContent": "new"},
    )
    assert norm["file_path"] == "/repo/a.py"
    assert norm["old_string"] == "old"
    assert norm["new_string"] == "new"
    assert norm["TargetFile"] == "/repo/a.py"

    records = [
        {
            "step_index": 1,
            "type": "PLANNER_RESPONSE",
            "timestamp": "2026-12-06T10:20:00Z",
            "tool_calls": [
                {
                    "id": "tc-edit-single",
                    "name": "edit_file",
                    "args": {
                        "Path": '"/repo/app.py"',
                        "Target": '"x = 1\\n"',
                        "Replacement": '"x = 2\\n"',
                    },
                },
                {
                    "id": "tc-edit-multi",
                    "name": "edit_file",
                    "args": {
                        "Path": '"/repo/multi.py"',
                        "Edits": json.dumps([
                            {"Target": "a = 1", "Replacement": "a = 10"},
                            {"Target": "b = 2", "Replacement": "b = 20"},
                        ]),
                    },
                },
                {
                    "id": "tc-write-new",
                    "name": "write_file",
                    "args": {
                        "Path": '"/repo/new.py"',
                        "Content": '"print(1)\\n"',
                    },
                },
                {
                    "id": "tc-write-overwrite",
                    "name": "write_to_file",
                    "args": {
                        "TargetFile": '"/repo/existing.py"',
                        "CodeContent": '"print(2)\\n"',
                        "Overwrite": "true",
                    },
                },
                {
                    "id": "tc-replace",
                    "name": "replace_file_content",
                    "args": {
                        "TargetFile": '"/repo/rep.py"',
                        "TargetContent": '"foo()"',
                        "ReplacementContent": '"bar()"',
                    },
                },
                {
                    "id": "tc-multi-replace",
                    "name": "multi_replace_file_content",
                    "args": {
                        "TargetFile": '"/repo/mrep.py"',
                        "ReplacementChunks": json.dumps([
                            {"TargetContent": "k = 1", "ReplacementContent": "k = 2"},
                        ]),
                    },
                },
            ],
        }
    ]

    adapter = AgyTranscriptAdapter()
    events = adapter.parse_records(records, session_id="conv-edit")
    assert all(validate_event(ev) for ev in events)

    tool_starts = [ev for ev in events if ev["type"] == "tool_start"]
    file_changes = [ev for ev in events if ev["type"] == "file_change"]
    assert len(tool_starts) == 6
    assert len(file_changes) == 6

    # Single edit_file
    assert tool_starts[0]["input"]["file_path"] == "/repo/app.py"
    assert tool_starts[0]["input"]["old_string"] == "x = 1\n"
    assert tool_starts[0]["input"]["new_string"] == "x = 2\n"
    assert file_changes[0]["tool_id"] == "tc-edit-single"
    assert file_changes[0]["path"] == "/repo/app.py"
    assert file_changes[0]["kind"] == "edit"
    assert "-x = 1" in file_changes[0]["diff"] and "+x = 2" in file_changes[0]["diff"]

    # Multi Edits edit_file
    assert len(tool_starts[1]["input"]["edits"]) == 2
    assert tool_starts[1]["input"]["edits"][0]["old_string"] == "a = 1"
    assert file_changes[1]["tool_id"] == "tc-edit-multi"
    assert "-a = 1" in file_changes[1]["diff"] and "+b = 20" in file_changes[1]["diff"]

    # write_file create vs Overwrite=True edit
    assert file_changes[2]["kind"] == "create"
    assert file_changes[2]["path"] == "/repo/new.py"
    assert "+print(1)" in file_changes[2]["diff"]

    assert file_changes[3]["kind"] == "edit"
    assert file_changes[3]["path"] == "/repo/existing.py"
    assert tool_starts[3]["input"]["content"] == "print(2)\n"

    # replace_file_content & multi_replace_file_content
    assert file_changes[4]["tool_id"] == "tc-replace"
    assert "-foo()" in file_changes[4]["diff"] and "+bar()" in file_changes[4]["diff"]
    assert file_changes[5]["tool_id"] == "tc-multi-replace"
    assert "-k = 1" in file_changes[5]["diff"] and "+k = 2" in file_changes[5]["diff"]


# ---------------------------------------------------------------------------
# 4. CHECKPOINT, <CONTEXT_SUMMARY> in SYSTEM_MESSAGE, <SKILL> stripping
# ---------------------------------------------------------------------------


def test_agy_checkpoint_context_summary_and_skill_stripping():
    records = [
        {
            "step_index": 1,
            "type": "USER_INPUT",
            "timestamp": "2026-12-06T10:30:00Z",
            "content": (
                "<SKILL name=\"demo\">Verbose skill instructions...</SKILL>\n"
                "<ADDITIONAL_METADATA>cwd=/repo</ADDITIONAL_METADATA>\n"
                "<USER_REQUEST>\nFix the parser bug\n</USER_REQUEST>"
            ),
        },
        {
            "step_index": 2,
            "type": "CHECKPOINT",
            "source": "SYSTEM",
            "timestamp": "2026-12-06T10:35:00Z",
            "input_tokens": 8000,
            "cache_read_tokens": 420000,
            "output_tokens": 5200,
            "content": "# Resuming from a compaction\n...",
        },
        {
            "step_index": 3,
            "type": "SYSTEM_MESSAGE",
            "source": "SYSTEM",
            "timestamp": "2026-12-06T10:40:00Z",
            "content": "<CONTEXT_SUMMARY>\nCompacted summary text\n</CONTEXT_SUMMARY>",
        },
    ]

    adapter = AgyTranscriptAdapter()
    events = adapter.parse_records(records, session_id="conv-cp")
    assert all(validate_event(ev) for ev in events)

    assert [ev["type"] for ev in events] == ["user_message", "notice", "notice"]
    assert events[0]["text"] == "Fix the parser bug"

    cp_ev = events[1]
    assert cp_ev["kind"] == "compaction"
    assert cp_ev["label"] == "上下文已压缩"
    assert cp_ev["tokens_before"] == 428000
    assert cp_ev["tokens_after"] == 5200
    assert cp_ev["tone"] == "info"

    sys_ctx = events[2]
    assert sys_ctx["kind"] == "compaction"
    assert sys_ctx["label"] == "上下文已压缩"


# ---------------------------------------------------------------------------
# 5. Lifecycle tools (send_message, manage_task kill, manage_subagents kill)
# ---------------------------------------------------------------------------


def test_agy_lifecycle_tools_send_manage_task_and_manage_subagents():
    sub_a = "33333333-4444-5555-6666-777777777777"
    sub_b = "44444444-5555-6666-7777-888888888888"
    records = [
        # Launch subagent A + daemon task
        {
            "step_index": 1,
            "type": "PLANNER_RESPONSE",
            "timestamp": "2026-12-06T11:00:00Z",
            "tool_calls": [
                {
                    "id": "tc-sub-a",
                    "name": "invoke_subagent",
                    "args": {"Role": '"Backend Dev"', "TypeName": '"self"', "Prompt": '"Build API"'},
                },
                {
                    "id": "tc-sub-b",
                    "name": "invoke_subagent",
                    "args": {"Role": '"Test Runner"', "TypeName": '"self"', "Prompt": '"Run tests"'},
                },
                {
                    "id": "tc-daemon",
                    "name": "run_command",
                    "args": {"CommandLine": '"python3 server.py"', "IsDaemon": "true", "toolSummary": '"API Server"'},
                },
            ],
        },
        {"step_index": 2, "type": "GENERIC", "source": "MODEL", "content": json.dumps({"conversationId": sub_a})},
        {"step_index": 3, "type": "GENERIC", "source": "MODEL", "content": json.dumps({"conversationId": sub_b})},
        {"step_index": 4, "type": "GENERIC", "source": "MODEL", "content": "Tool is running as a background task with task id: conv-life/task-7"},
        # send_message + manage_task(kill) + manage_subagents(kill) + manage_subagents(kill_all)
        {
            "step_index": 5,
            "type": "PLANNER_RESPONSE",
            "timestamp": "2026-12-06T11:01:00Z",
            "tool_calls": [
                {
                    "id": "tc-send-1",
                    "name": "send_message",
                    "args": {"Recipient": json.dumps(sub_a), "Message": '"Please add unit tests too."'},
                },
                {
                    "id": "tc-kill-task",
                    "name": "manage_task",
                    "args": {"Action": '"kill"', "TaskId": '"conv-life/task-7"'},
                },
                {
                    "id": "tc-kill-sub",
                    "name": "manage_subagents",
                    "args": {"Action": '"kill"', "ConversationIds": json.dumps([sub_a])},
                },
                {
                    "id": "tc-kill-all",
                    "name": "manage_subagents",
                    "args": {"Action": '"kill_all"'},
                },
            ],
        },
        # Trivial acks should all be suppressed
        {"step_index": 6, "type": "GENERIC", "source": "MODEL", "content": f'Message sent to "{sub_a}".'},
        {"step_index": 7, "type": "GENERIC", "source": "MODEL", "content": "OK"},
        {"step_index": 8, "type": "GENERIC", "source": "MODEL", "content": "OK"},
        {"step_index": 9, "type": "GENERIC", "source": "MODEL", "content": "OK"},
    ]

    adapter = AgyTranscriptAdapter()
    events = adapter.parse_records(records, session_id="conv-life")
    assert all(validate_event(ev) for ev in events)
    assert [ev for ev in events if ev["type"] == "tool_result"] == []

    # Outbound agent_message
    out_msg = next(ev for ev in events if ev["type"] == "agent_message")
    assert out_msg["direction"] == "outbound"
    assert out_msg["sender_kind"] == "parent"
    assert out_msg["sender_label"] == "主 Agent"
    assert out_msg["target"] == "Backend Dev"
    assert out_msg["text"] == "Please add unit tests too."

    # Stopped background task
    stopped_bg = [ev for ev in events if ev["type"] == "background_task" and ev["state"] == "stopped"]
    assert len(stopped_bg) == 1
    assert stopped_bg[0]["task_id"] == "conv-life/task-7"
    assert stopped_bg[0]["label"] == "API Server"

    # Stopped subagents (sub_a via kill, sub_b via kill_all)
    stopped_subs = [ev for ev in events if ev["type"] == "subagent_update" and ev["state"] == "stopped"]
    assert {ev["agent_id"] for ev in stopped_subs} == {sub_a, sub_b}


# ---------------------------------------------------------------------------
# 6. GENERIC.media attachments
# ---------------------------------------------------------------------------


def test_agy_generic_media_attachments_and_blob_guard():
    huge_blob = "A" * (100 * 1024)
    records = [
        {
            "step_index": 1,
            "type": "PLANNER_RESPONSE",
            "tool_calls": [{"id": "tc-img-1", "name": "read_file", "args": {"Path": '"/tmp/shot.png"'}}],
        },
        {
            "step_index": 2,
            "type": "GENERIC",
            "source": "MODEL",
            "content": "Read image file.",
            "media": [
                {"mime_type": "image/png", "uri": "file:///tmp/shot.png"},
                {"mime_type": "image/jpeg", "data": huge_blob},  # must be skipped (too large, no uri/path)
                {"mime_type": "image/webp", "data": "UklGRg=="},  # small safe inline -> data_url
            ],
        },
    ]

    adapter = AgyTranscriptAdapter()
    events = adapter.parse_records(records, session_id="conv-media")
    assert all(validate_event(ev) for ev in events)
    tr = next(ev for ev in events if ev["type"] == "tool_result")
    assert len(tr["media"]) == 2
    assert tr["media"][0] == {
        "mime_type": "image/png",
        "uri": "file:///tmp/shot.png",
        "path": "/tmp/shot.png",
        "label": "shot.png",
    }
    assert tr["media"][1]["mime_type"] == "image/webp"
    assert tr["media"][1]["data_url"] == "data:image/webp;base64,UklGRg=="


# ---------------------------------------------------------------------------
# 7. ACP Antigravity dialect: child_update, plan -> task_list, interaction_*, quota
# ---------------------------------------------------------------------------


def test_acp_dialect_child_update_plan_and_pascalcase_normalization():
    # 1. antigravity/session/child_update -> subagent_update
    child_evs = translate_acp_child_update(
        {
            "sessionId": "parent-sess-1",
            "childSessionId": "child-conv-99",
            "role": "Frontend Reviewer",
            "typeName": "research",
            "model": "flash",
            "status": "running",
            "currentTool": "read_file",
        }
    )
    assert len(child_evs) == 1
    ev = child_evs[0]
    assert validate_event(ev)
    assert ev["type"] == "subagent_update"
    assert ev["session_id"] == "parent-sess-1"
    assert ev["parent_agent_id"] == "parent-sess-1"
    assert ev["agent_id"] == "child-conv-99"
    assert ev["label"] == "Frontend Reviewer"
    assert ev["state"] == "working"
    assert ev["current_tool"] == "read_file"
    assert ev["has_transcript"] is True

    # 2. plan -> task_list
    plan_evs = translate_acp_update(
        {
            "sessionId": "parent-sess-1",
            "update": {
                "sessionUpdate": "plan",
                "explanation": "Execution roadmap",
                "entries": [
                    {"id": "1", "content": "Audit adapters", "status": "done"},
                    {"id": "2", "title": "Wire ACP events", "status": "in_progress"},
                    {"content": "Verify tests", "status": "pending"},
                ],
            },
        }
    )
    assert len(plan_evs) == 1
    pe = plan_evs[0]
    assert validate_event(pe)
    assert pe["type"] == "task_list"
    assert pe["explanation"] == "Execution roadmap"
    assert pe["tasks"] == [
        {"id": "1", "content": "Audit adapters", "status": "completed"},
        {"id": "2", "content": "Wire ACP events", "status": "in_progress"},
        {"content": "Verify tests", "status": "pending"},
    ]

    # 3. PascalCase tool input normalization on ACP tool_call
    tc_evs = translate_acp_update(
        {
            "sessionId": "parent-sess-1",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "tc-agy-1",
                "title": "edit_file",
                "rawInput": {
                    "Path": "/repo/main.py",
                    "Target": "old()",
                    "Replacement": "new()",
                },
            },
        }
    )
    assert len(tc_evs) == 1
    assert tc_evs[0]["input"]["file_path"] == "/repo/main.py"
    assert tc_evs[0]["input"]["old_string"] == "old()"
    assert tc_evs[0]["input"]["new_string"] == "new()"
    assert tc_evs[0]["input"]["Path"] == "/repo/main.py"

    # 4. Quota / rate-limit error classification
    quota_info = classify_acp_error("RESOURCE_EXHAUSTED (code 429): quota exceeded, retry after 30s", code=429)
    assert quota_info is not None
    assert quota_info["kind"] == "usage_limit"
    assert quota_info["tone"] == "warn"
    assert quota_info["can_continue"] is True
    assert quota_info["retry_after_s"] == 30

    err_evs = translate_acp_update(
        {
            "sessionId": "parent-sess-1",
            "update": {
                "sessionUpdate": "error",
                "code": 429,
                "message": "Rate limit exceeded, try again in 45 seconds",
            },
        }
    )
    assert len(err_evs) == 1
    assert err_evs[0]["type"] == "notice"
    assert err_evs[0]["kind"] == "usage_limit"
    assert err_evs[0]["can_continue"] is True
    assert err_evs[0]["retry_after_s"] == 45


def test_acp_live_child_update_interaction_question_feedback_and_quota_error(tmp_path: Path):
    script = tmp_path / "mock_agy_acp.py"
    script.write_text(
        r'''
import json, sys, threading

write_lock = threading.Lock()
pending = {}
next_id = 500

def send(obj):
    with write_lock:
        sys.stdout.write(json.dumps(obj, separators=(",", ":")) + "\n")
        sys.stdout.flush()

def server_call(method, params):
    global next_id
    next_id += 1
    rid = next_id
    ev = threading.Event()
    box = {}
    pending[rid] = (ev, box)
    send({"jsonrpc": "2.0", "id": rid, "method": method, "params": params})
    ev.wait(timeout=10.0)
    pending.pop(rid, None)
    return box.get("result")

def handle_prompt(rid, params):
    sid = params.get("sessionId", "")
    text = " ".join(b.get("text", "") for b in (params.get("prompt") or []) if isinstance(b, dict))
    if "quota_fail" in text:
        send({
            "jsonrpc": "2.0",
            "id": rid,
            "error": {"code": 429, "message": "RESOURCE_EXHAUSTED: Individual quota reached"},
        })
        return

    send({
        "jsonrpc": "2.0",
        "method": "antigravity/session/child_update",
        "params": {
            "sessionId": sid,
            "childSessionId": "sub-live-1",
            "role": "Worker Alpha",
            "status": "working",
            "currentTool": "run_command",
        },
    })
    resp = server_call("session/request_permission", {
        "sessionId": sid,
        "toolCall": {
            "toolCallId": "interaction_q_1",
            "title": "ask_question",
            "kind": "interaction_question",
            "rawInput": {
                "questions": [{
                    "question": "Pick deployment target?",
                    "is_multi_select": False,
                    "options": ["(Recommended) Staging", "Production"],
                }]
            },
        },
        "options": [
            {"optionId": "opt_staging", "name": "(Recommended) Staging", "kind": "interaction_option"},
            {"optionId": "opt_prod", "name": "Production", "kind": "interaction_option"},
        ],
    })
    outcome = (resp or {}).get("outcome") or {}
    send({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": sid,
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": json.dumps(outcome)},
            },
        },
    })
    send({"jsonrpc": "2.0", "id": rid, "result": {"stopReason": "end_turn"}})

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    if "id" in msg and "method" not in msg:
        pair = pending.get(msg["id"])
        if pair:
            pair[1]["result"] = msg.get("result")
            pair[0].set()
        continue
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        send({"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": 1, "agentInfo": {"name": "mock-agy"}, "agentCapabilities": {}}})
    elif m == "session/new":
        send({"jsonrpc": "2.0", "id": rid, "result": {"sessionId": "agy-s1"}})
    elif m == "session/prompt":
        threading.Thread(target=handle_prompt, args=(rid, msg.get("params") or {}), daemon=True).start()
    elif m == "session/close":
        send({"jsonrpc": "2.0", "id": rid, "result": {}})
''',
        encoding="utf-8",
    )

    q_seen = threading.Event()
    events: list[dict] = []

    def on_ev(ev: dict) -> None:
        events.append(ev)
        if ev["type"] == "question":
            q_seen.set()

    session = AcpSession(str(tmp_path), command=[sys.executable, str(script)], on_event=on_ev)
    try:
        session.start()

        def answer_worker() -> None:
            assert q_seen.wait(timeout=5.0)
            q_ev = next(e for e in events if e["type"] == "question")
            ok = session.respond_permission(
                q_ev["request_id"],
                "(Recommended) Staging",
                feedback="Deploy after tests pass",
            )
            assert ok is True

        t = threading.Thread(target=answer_worker, daemon=True)
        t.start()
        res = session.prompt("run flow", timeout=5.0)
        t.join(timeout=5.0)
        assert res["stopReason"] == "end_turn"
        assert all(validate_event(e) for e in events)

        sub_ev = next(e for e in events if e["type"] == "subagent_update")
        assert sub_ev["agent_id"] == "sub-live-1"
        assert sub_ev["current_tool"] == "run_command"
        assert sub_ev["has_transcript"] is True

        q_ev = next(e for e in events if e["type"] == "question")
        assert q_ev["request_id"].startswith("perm-")
        assert q_ev["answered"] is False
        assert q_ev["questions"][0]["question"] == "Pick deployment target?"

        delta_text = "".join(e["text"] for e in events if e["type"] == "assistant_delta")
        outcome_payload = json.loads(delta_text)
        assert outcome_payload["outcome"] == "selected"
        assert outcome_payload["optionId"] == "opt_staging"
        assert outcome_payload["feedback"] == "Deploy after tests pass"

        # Quota error turn emits notice(kind="usage_limit") before raising AcpError
        events.clear()
        with pytest.raises(AcpError):
            session.prompt("quota_fail", timeout=5.0)
        limit_ev = next(e for e in events if e["type"] == "notice")
        assert limit_ev["kind"] == "usage_limit"
        assert limit_ev["tone"] == "warn"
        assert limit_ev["can_continue"] is True
    finally:
        session.close()


# ---------------------------------------------------------------------------
# 8. Subagent discovery: AGY parent completion, Swarm members.json, Codex rollouts
# ---------------------------------------------------------------------------


def test_agy_subagents_parent_completion_delivery_and_swarm_members(tmp_path: Path):
    brain_root = tmp_path / ".gemini" / "antigravity-cli" / "brain"
    main_cid = "main-0000-1111-2222-3333"
    sub_cid = "aaaa1111-bbbb-2222-cccc-333344445555"
    swarm_cid = "dddd6666-eeee-7777-ffff-888899990000"

    main_file = brain_root / main_cid / ".system_generated" / "logs" / "transcript_full.jsonl"
    now = time.time()
    _write_jsonl(
        main_file,
        [
            {
                "step_index": 1,
                "type": "PLANNER_RESPONSE",
                "created_at": now - 20,
                "tool_calls": [
                    {
                        "name": "invoke_subagent",
                        "args": {"Role": '"API Builder"', "TypeName": '"self"', "Prompt": '"Build API"'},
                    }
                ],
            },
            {
                "step_index": 2,
                "type": "GENERIC",
                "created_at": now - 19,
                "content": f'Created the following subagent:\n{{"conversationId": "{sub_cid}"}}',
            },
            {
                "step_index": 3,
                "type": "SYSTEM_MESSAGE",
                "created_at": now - 1,
                "content": (
                    "<SYSTEM_MESSAGE>\n"
                    f"[Message] timestamp=2026-12-06T20:00:00Z sender={sub_cid} "
                    "priority=MESSAGE_PRIORITY_HIGH content=Finished building API.\n"
                    "</SYSTEM_MESSAGE>"
                ),
            },
        ],
    )

    # Subagent transcript ends with a GENERIC tool ack (e.g. send_message result) and recent mtime:
    # without parent completion check it would look "working", but parent [Message] proves it is "completed"!
    sub_file = brain_root / sub_cid / ".system_generated" / "logs" / "transcript_full.jsonl"
    _write_jsonl(
        sub_file,
        [
            {"step_index": 0, "type": "SYSTEM_MESSAGE", "content": "You are running as a subagent"},
            {"step_index": 1, "type": "GENERIC", "source": "MODEL", "content": "Message sent."},
        ],
    )
    os.utime(str(sub_file), (now - 3, now - 3))
    # Ensure SYSTEM_MESSAGE timestamp is >= sub_file mtime by rewriting step 3 with numeric epoch >= now-2
    _write_jsonl(
        main_file,
        [
            {
                "step_index": 1,
                "type": "PLANNER_RESPONSE",
                "created_at": now - 20,
                "tool_calls": [
                    {
                        "name": "invoke_subagent",
                        "args": {"Role": '"API Builder"', "TypeName": '"self"', "Prompt": '"Build API"'},
                    }
                ],
            },
            {
                "step_index": 2,
                "type": "GENERIC",
                "created_at": now - 19,
                "content": f'Created the following subagent:\n{{"conversationId": "{sub_cid}"}}',
            },
            {
                "step_index": 3,
                "type": "SYSTEM_MESSAGE",
                "created_at": now,
                "content": (
                    "<SYSTEM_MESSAGE>\n"
                    f"[Message] timestamp={int(now)} sender={sub_cid} "
                    "priority=MESSAGE_PRIORITY_HIGH content=Finished building API.\n"
                    "</SYSTEM_MESSAGE>"
                ),
            },
        ],
    )

    # Sibling Swarm members.json
    swarm_manifest = brain_root / main_cid / "swarm" / "members.json"
    swarm_manifest.parent.mkdir(parents=True, exist_ok=True)
    swarm_manifest.write_text(
        json.dumps(
            {
                "title": "Kore Parity Swarm",
                "members": [
                    {
                        "name": "coordinator",
                        "conversationId": main_cid,
                        "state": "working",
                    },
                    {
                        "name": "frontend-worker",
                        "role": "Frontend Worker",
                        "conversationId": swarm_cid,
                        "model": "gemini-2.5-pro",
                        "state": "working",
                        "brief": "Upgrade chat cards",
                    },
                ],
            }
        ),
        encoding="utf-8",
    )
    swarm_file = brain_root / swarm_cid / ".system_generated" / "logs" / "transcript_full.jsonl"
    _write_jsonl(
        swarm_file,
        [
            {"step_index": 0, "type": "PLANNER_RESPONSE", "tool_calls": [{"name": "read_file", "args": {}}]},
        ],
    )
    os.utime(str(swarm_file), (now - 1, now - 1))

    items = list_session_subagents("agy", str(main_file), extra_roots=[str(brain_root)])
    by_id = {it["agent_id"]: it for it in items}
    assert set(by_id.keys()) == {sub_cid, swarm_cid}

    assert by_id[sub_cid]["label"] == "API Builder"
    assert by_id[sub_cid]["state"] == "completed"
    assert by_id[sub_cid]["has_transcript"] is True

    assert by_id[swarm_cid]["label"] == "Frontend Worker"
    assert by_id[swarm_cid]["team_name"] == "Kore Parity Swarm"
    assert by_id[swarm_cid]["model"] == "gemini-2.5-pro"
    assert by_id[swarm_cid]["state"] == "working"
    assert by_id[swarm_cid]["has_transcript"] is True
    assert resolve_subagent_transcript(
        "agy", str(main_file), swarm_cid, extra_roots=[str(brain_root)]
    ) == os.path.realpath(str(swarm_file))


def test_codex_child_rollout_subagent_discovery_and_resolution(tmp_path: Path):
    sessions_root = tmp_path / ".codex" / "sessions"
    day_dir = sessions_root / "2026" / "12" / "06"
    parent_id = "01a00000-1111-7000-8000-000000000001"
    child1_id = "01a00000-2222-7000-8000-000000000002"
    child2_id = "01a00000-3333-7000-8000-000000000003"

    parent_file = day_dir / f"rollout-2026-12-06T10-00-00-{parent_id}.jsonl"
    child1_file = day_dir / f"rollout-2026-12-06T10-01-00-{child1_id}.jsonl"
    child2_file = day_dir / f"rollout-2026-12-06T10-02-00-{child2_id}.jsonl"

    _write_jsonl(
        parent_file,
        [
            {
                "timestamp": "2026-12-06T10:00:00Z",
                "type": "session_meta",
                "payload": {"id": parent_id, "session_id": parent_id, "cwd": "/repo"},
            },
            {
                "timestamp": "2026-12-06T10:01:00Z",
                "type": "response_item",
                "payload": {
                    "type": "function_call",
                    "call_id": "call-spawn-1",
                    "name": "spawn_agent",
                    "arguments": json.dumps({
                        "agent_type": "explorer",
                        "message": "Inspect backend routes",
                    }),
                },
            },
            {
                "timestamp": "2026-12-06T10:01:01Z",
                "type": "response_item",
                "payload": {
                    "type": "function_call_output",
                    "call_id": "call-spawn-1",
                    "output": json.dumps({"agent_id": child1_id, "nickname": "Arendt"}),
                },
            },
        ],
    )

    # child1: completed rollout
    _write_jsonl(
        child1_file,
        [
            {
                "timestamp": "2026-12-06T10:01:00Z",
                "type": "session_meta",
                "payload": {"id": child1_id, "session_id": parent_id, "parent_thread_id": parent_id},
            },
            {
                "timestamp": "2026-12-06T10:01:30Z",
                "type": "event_msg",
                "payload": {"type": "task_complete"},
            },
        ],
    )

    # child2: discovered purely via sibling session_meta parent_thread_id, aborted -> stopped
    _write_jsonl(
        child2_file,
        [
            {
                "timestamp": "2026-12-06T10:02:00Z",
                "type": "session_meta",
                "payload": {"id": child2_id, "session_id": parent_id, "parent_thread_id": parent_id},
            },
            {
                "timestamp": "2026-12-06T10:02:10Z",
                "type": "event_msg",
                "payload": {"type": "turn_aborted", "reason": "interrupted"},
            },
        ],
    )

    items = list_session_subagents("codex", str(parent_file), extra_roots=[str(sessions_root)])
    by_id = {it["agent_id"]: it for it in items}
    assert set(by_id.keys()) == {child1_id, child2_id}

    assert by_id[child1_id]["label"] == "Arendt"
    assert by_id[child1_id]["agent_type"] == "explorer"
    assert by_id[child1_id]["description"] == "Inspect backend routes"
    assert by_id[child1_id]["has_transcript"] is True
    assert by_id[child1_id]["state"] == "completed"

    assert by_id[child2_id]["has_transcript"] is True
    assert by_id[child2_id]["state"] == "stopped"

    assert resolve_subagent_transcript(
        "codex", str(parent_file), child1_id, extra_roots=[str(sessions_root)]
    ) == os.path.realpath(str(child1_file))
    assert resolve_subagent_transcript(
        "codex", str(parent_file), "../escape", extra_roots=[str(sessions_root)]
    ) == ""


def test_agy_multi_edit_dedups_diff_headers_and_populates_hunks():
    records = [
        {
            "step_index": 1,
            "type": "PLANNER_RESPONSE",
            "timestamp": "2026-12-06T12:00:00Z",
            "tool_calls": [
                {
                    "id": "tc-multi-dedup",
                    "name": "edit_file",
                    "args": {
                        "Path": '"/repo/service.py"',
                        "Edits": json.dumps([
                            {
                                "Target": "-- old header comment\nalpha = 1",
                                "Replacement": "alpha = 10",
                                "StartLine": 5,
                            },
                            {
                                "Target": "beta = 2\ngamma = 3",
                                "Replacement": "beta = 20\ngamma = 30\ndelta = 40",
                                "StartLine": 25,
                            },
                        ]),
                    },
                }
            ],
        }
    ]

    adapter = AgyTranscriptAdapter()
    events = adapter.parse_records(records, session_id="conv-multi-hunks")
    assert all(validate_event(ev) for ev in events)
    file_changes = [ev for ev in events if ev["type"] == "file_change"]
    assert len(file_changes) == 1

    fc = file_changes[0]
    diff = fc["diff"]
    diff_lines = diff.splitlines()
    assert diff_lines[0] == "--- a//repo/service.py"
    assert diff_lines[1] == "+++ b//repo/service.py"
    # Exactly ONE --- a/... header and ONE +++ b/... header across both edits
    assert sum(1 for ln in diff_lines if ln == "--- a//repo/service.py") == 1
    assert sum(1 for ln in diff_lines if ln == "+++ b//repo/service.py") == 1
    # Deleted line starting with "-- " is preserved inside the hunk (not stripped as a header)
    assert "--- old header comment" in diff_lines
    assert "+alpha = 10" in diff_lines
    assert "+delta = 40" in diff_lines

    hunks = fc.get("hunks")
    assert isinstance(hunks, list) and len(hunks) == 2
    assert hunks[0]["old_start"] == 5
    assert hunks[0]["old_lines"] == 2
    assert hunks[0]["new_start"] == 5
    assert hunks[0]["new_lines"] == 1
    assert "--- old header comment" in hunks[0]["lines"]
    assert "+alpha = 10" in hunks[0]["lines"]

    assert hunks[1]["old_start"] == 25
    assert hunks[1]["old_lines"] == 2
    assert hunks[1]["new_start"] == 25
    assert hunks[1]["new_lines"] == 3
    assert "+delta = 40" in hunks[1]["lines"]


def test_agy_and_acp_long_outputs_preserved_up_to_32000():
    out_10k = "L" * 10000
    out_40k = "X" * 40000
    records = [
        {
            "step_index": 1,
            "type": "SYSTEM_MESSAGE",
            "timestamp": "2026-12-06T12:10:00Z",
            "content": (
                '[Message] timestamp=2026-12-06T12:10:00Z '
                'sender=conv-cap/task-10k priority=MESSAGE_PRIORITY_LOW '
                'content=Task id "conv-cap/task-10k" finished with result:\n'
                'Command exited with code 0.\n\n'
                f'Command output:\n{out_10k}\n'
                'Log: file:///tmp/task-10k.log'
            ),
        },
        {
            "step_index": 2,
            "type": "SYSTEM_MESSAGE",
            "timestamp": "2026-12-06T12:11:00Z",
            "content": (
                '[Message] timestamp=2026-12-06T12:11:00Z '
                'sender=conv-cap/task-40k priority=MESSAGE_PRIORITY_LOW '
                'content=Task id "conv-cap/task-40k" finished with result:\n'
                'Command exited with code 0.\n\n'
                f'Command output:\n{out_40k}\n'
                'Log: file:///tmp/task-40k.log'
            ),
        },
    ]

    adapter = AgyTranscriptAdapter()
    events = adapter.parse_records(records, session_id="conv-cap")
    bg_events = [ev for ev in events if ev["type"] == "background_task"]
    assert len(bg_events) == 2
    assert len(bg_events[0]["output"]) == 10000
    assert bg_events[0]["output"] == out_10k
    assert len(bg_events[1]["output"]) == 32000

    # ACP subagent_update result also preserves > 4000 chars up to 32000
    acp_evs = translate_acp_child_update(
        {
            "sessionId": "acp-cap",
            "child": {
                "agentId": "sub-1",
                "label": "Long worker",
                "state": "completed",
                "result": out_10k,
            },
        }
    )
    assert len(acp_evs) == 1
    assert acp_evs[0]["type"] == "subagent_update"
    assert len(acp_evs[0]["result"]) == 10000

    acp_evs_capped = translate_acp_child_update(
        {
            "sessionId": "acp-cap",
            "child": {
                "agentId": "sub-2",
                "label": "Huge worker",
                "state": "completed",
                "result": out_40k,
            },
        }
    )
    assert len(acp_evs_capped) == 1
    assert len(acp_evs_capped[0]["result"]) == 32000
