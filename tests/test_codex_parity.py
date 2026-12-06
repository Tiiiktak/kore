"""Unit tests for Codex CLI transcript adapter P0 + P1 parity features."""
from __future__ import annotations

import json
import os
import sys

SRC_DIR = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src")
if SRC_DIR not in sys.path:
    sys.path.insert(0, SRC_DIR)

from kore.chat.events import validate_event
from kore.chat.providers.codex import CodexTranscriptAdapter, _parse_begin_patch


def _rec(rtype: str, payload: dict, ts: str = "2026-12-06T10:00:00Z", **extra) -> dict:
    out = {"timestamp": ts, "type": rtype, "payload": payload}
    out.update(extra)
    return out


# ------------------------------------------------------------------ 1. update_plan -> task_list


def test_codex_update_plan_emits_task_list_and_suppresses_ack():
    adapter = CodexTranscriptAdapter()
    records = [
        _rec("session_meta", {"id": "sess-plan"}),
        _rec(
            "response_item",
            {
                "type": "function_call",
                "call_id": "call_plan_1",
                "name": "update_plan",
                "arguments": json.dumps({
                    "explanation": "Break work into 3 clear milestones.",
                    "plan": [
                        {"step": "Audit parser", "status": "completed"},
                        {"step": "Implement diff helper", "status": "in_progress"},
                        {"step": "Add unit tests", "status": "pending"},
                    ],
                }),
            },
            ts="2026-12-06T10:00:01Z",
        ),
        _rec(
            "response_item",
            {
                "type": "function_call_output",
                "call_id": "call_plan_1",
                "output": "Plan updated",
            },
            ts="2026-12-06T10:00:02Z",
        ),
        # Second update_plan whose output IS an error must NOT be suppressed
        _rec(
            "response_item",
            {
                "type": "function_call",
                "call_id": "call_plan_2",
                "name": "update_plan",
                "arguments": json.dumps({"plan": [{"step": "Retry", "status": "pending"}]}),
            },
            ts="2026-12-06T10:00:03Z",
        ),
        _rec(
            "response_item",
            {
                "type": "function_call_output",
                "call_id": "call_plan_2",
                "output": "Invalid plan schema",
                "is_error": True,
            },
            ts="2026-12-06T10:00:04Z",
        ),
    ]

    events = adapter.parse_records(records)
    assert all(validate_event(ev) for ev in events)
    assert [ev["type"] for ev in events] == ["task_list", "task_list", "tool_result"]

    tl = events[0]
    assert tl["explanation"] == "Break work into 3 clear milestones."
    assert tl["tasks"] == [
        {"content": "Audit parser", "status": "completed"},
        {"content": "Implement diff helper", "status": "in_progress"},
        {"content": "Add unit tests", "status": "pending"},
    ]
    assert events[2]["is_error"] is True
    assert events[2]["tool_id"] == "call_plan_2"


# ------------------------------------------------------------------ 2. apply_patch / patch_apply_end / FileChange


def test_parse_begin_patch_add_update_move_delete():
    raw_patch = """*** Begin Patch
*** Add File: src/hello.py
+def greet(name):
+    return f"hi {name}"
*** Update File: src/old_name.py
*** Move to: src/new_name.py
@@ def calc():
 x = 1
-return x + 1
+return x + 2
*** Delete File: src/legacy.py
-old_var = 42
*** End Patch"""

    parsed = _parse_begin_patch(raw_patch)
    assert len(parsed) == 3

    add_entry, upd_entry, del_entry = parsed
    assert add_entry["path"] == "src/hello.py"
    assert add_entry["kind"] == "create"
    assert "--- /dev/null" in add_entry["diff"]
    assert "+++ b/src/hello.py" in add_entry["diff"]
    assert "+def greet(name):" in add_entry["diff"]

    assert upd_entry["path"] == "src/new_name.py"
    assert upd_entry["kind"] == "edit"
    assert "--- a/src/old_name.py" in upd_entry["diff"]
    assert "+++ b/src/new_name.py" in upd_entry["diff"]
    assert "-return x + 1" in upd_entry["diff"]
    assert "+return x + 2" in upd_entry["diff"]

    assert del_entry["path"] == "src/legacy.py"
    assert del_entry["kind"] == "delete"
    assert "--- a/src/legacy.py" in del_entry["diff"]
    assert "+++ /dev/null" in del_entry["diff"]
    assert "-old_var = 42" in del_entry["diff"]


def test_codex_apply_patch_and_patch_apply_end_and_item_file_change():
    adapter = CodexTranscriptAdapter()
    patch_body = (
        "*** Begin Patch\n"
        "*** Add File: app.py\n"
        "+print('ok')\n"
        "*** Update File: lib.py\n"
        "@@\n"
        "-a = 1\n"
        "+a = 2\n"
        "*** End Patch"
    )
    records = [
        _rec("session_meta", {"id": "sess-patch"}),
        # 1) custom_tool_call apply_patch
        _rec(
            "response_item",
            {
                "type": "custom_tool_call",
                "call_id": "call_patch_1",
                "name": "apply_patch",
                "input": patch_body,
            },
            ts="2026-12-06T10:01:00Z",
        ),
        # Duplicate patch_apply_end for the SAME call_id must NOT duplicate file_change
        _rec(
            "event_msg",
            {
                "type": "patch_apply_end",
                "call_id": "call_patch_1",
                "status": "completed",
                "success": True,
                "changes": {"app.py": {"type": "add", "content": "print('ok')\n"}},
            },
            ts="2026-12-06T10:01:01Z",
        ),
        _rec(
            "response_item",
            {
                "type": "custom_tool_call_output",
                "call_id": "call_patch_1",
                "output": "Success. Updated 2 files.",
            },
            ts="2026-12-06T10:01:02Z",
        ),
        # 2) Standalone patch_apply_end (e.g. triggered via shell apply_patch)
        _rec(
            "event_msg",
            {
                "type": "patch_apply_end",
                "call_id": "call_patch_2",
                "status": "completed",
                "success": True,
                "changes": {
                    "new.js": {"type": "add", "content": "const x = 1;\n"},
                    "old.js": {
                        "type": "update",
                        "unified_diff": "@@ -1 +1 @@\n-old\n+new\n",
                        "move_path": "renamed.js",
                    },
                    "gone.js": {"type": "delete", "content": "bye\n"},
                },
            },
            ts="2026-12-06T10:01:03Z",
        ),
        # 3) item_completed FileChange
        _rec(
            "event_msg",
            {
                "type": "item_completed",
                "turn_id": "t-1",
                "item": {
                    "type": "FileChange",
                    "id": "fc_item_1",
                    "changes": [
                        {
                            "path": "notes.md",
                            "kind": "update",
                            "diff": "@@ -1 +1 @@\n-draft\n+final\n",
                        }
                    ],
                },
            },
            ts="2026-12-06T10:01:04Z",
        ),
    ]

    events = adapter.parse_records(records)
    assert all(validate_event(ev) for ev in events)
    assert all(ev["type"] == "file_change" for ev in events)
    assert [(ev["path"], ev["kind"], ev.get("tool_id")) for ev in events] == [
        ("app.py", "create", "call_patch_1"),
        ("lib.py", "edit", "call_patch_1"),
        ("new.js", "create", "call_patch_2"),
        ("renamed.js", "edit", "call_patch_2"),
        ("gone.js", "delete", "call_patch_2"),
        ("notes.md", "edit", "fc_item_1"),
    ]
    assert "+const x = 1;" in events[2]["diff"]
    assert "--- a/old.js" in events[3]["diff"]
    assert "+++ b/renamed.js" in events[3]["diff"]
    assert "-bye" in events[4]["diff"]


# ------------------------------------------------------------------ 3. Subagents & Inter-Agent Messaging


def test_codex_subagent_lifecycle_and_inter_agent_messages():
    adapter = CodexTranscriptAdapter()
    records = [
        _rec("session_meta", {"id": "sess-agents"}),
        # spawn_agent call + output with returned agent_id
        _rec(
            "response_item",
            {
                "type": "function_call",
                "call_id": "call_sp_1",
                "name": "spawn_agent",
                "arguments": json.dumps({
                    "task_name": "docs-worker",
                    "agent_type": "researcher",
                    "model": "gpt-5.4",
                    "message": "Audit README sections",
                }),
            },
            ts="2026-12-06T10:02:00Z",
        ),
        _rec(
            "response_item",
            {
                "type": "function_call_output",
                "call_id": "call_sp_1",
                "output": json.dumps({
                    "agent_id": "thread-sub-1",
                    "nickname": "docs-worker",
                    "status": "running",
                }),
            },
            ts="2026-12-06T10:02:01Z",
        ),
        # send_message -> outbound agent_message (ack suppressed)
        _rec(
            "response_item",
            {
                "type": "function_call",
                "call_id": "call_msg_1",
                "name": "send_message",
                "arguments": json.dumps({
                    "target": "thread-sub-1",
                    "message": "Also check API table.",
                }),
            },
            ts="2026-12-06T10:02:02Z",
        ),
        _rec(
            "response_item",
            {
                "type": "function_call_output",
                "call_id": "call_msg_1",
                "output": "",
            },
            ts="2026-12-06T10:02:03Z",
        ),
        # send_input -> outbound agent_message
        _rec(
            "response_item",
            {
                "type": "function_call",
                "call_id": "call_inp_1",
                "name": "send_input",
                "arguments": json.dumps({
                    "id": "thread-sub-1",
                    "input": "Focus on v2 endpoints.",
                }),
            },
            ts="2026-12-06T10:02:04Z",
        ),
        # inter_agent_communication_metadata header + inbound response_item:agent_message
        _rec("inter_agent_communication_metadata", {"trigger_turn": True}, ts="2026-12-06T10:02:05Z"),
        _rec(
            "response_item",
            {
                "type": "agent_message",
                "id": "am_1",
                "author": "thread-sub-1",
                "recipient": "root",
                "content": [{"type": "input_text", "text": "README audit complete."}],
            },
            ts="2026-12-06T10:02:06Z",
        ),
        # wait call + output with agent status map
        _rec(
            "response_item",
            {
                "type": "function_call",
                "call_id": "call_wait_1",
                "name": "wait",
                "arguments": json.dumps({"ids": ["thread-sub-1"]}),
            },
            ts="2026-12-06T10:02:07Z",
        ),
        _rec(
            "response_item",
            {
                "type": "function_call_output",
                "call_id": "call_wait_1",
                "output": json.dumps({
                    "status": {"thread-sub-1": {"completed": "Found 2 outdated links."}},
                }),
            },
            ts="2026-12-06T10:02:08Z",
        ),
        # close_agent -> subagent_update(state="stopped") (ack suppressed)
        _rec(
            "response_item",
            {
                "type": "function_call",
                "call_id": "call_close_1",
                "name": "close_agent",
                "arguments": json.dumps({"id": "thread-sub-1"}),
            },
            ts="2026-12-06T10:02:09Z",
        ),
        _rec(
            "response_item",
            {
                "type": "function_call_output",
                "call_id": "call_close_1",
                "output": "closed",
            },
            ts="2026-12-06T10:02:10Z",
        ),
    ]

    events = adapter.parse_records(records)
    assert all(validate_event(ev) for ev in events)
    assert [ev["type"] for ev in events] == [
        "subagent_update",  # spawn_agent start
        "subagent_update",  # spawn_agent output with real agent_id
        "agent_message",    # send_message outbound
        "agent_message",    # send_input outbound
        "agent_message",    # inbound agent_message
        "subagent_update",  # wait completed
        "subagent_update",  # close_agent stopped
    ]

    assert events[0]["state"] == "working"
    assert events[0]["label"] == "docs-worker"
    assert events[0]["model"] == "gpt-5.4"

    assert events[1]["agent_id"] == "thread-sub-1"
    assert events[1]["state"] == "working"
    assert events[1]["has_transcript"] is True

    assert events[2]["direction"] == "outbound"
    assert events[2]["sender_kind"] == "parent"
    assert events[2]["target"] == "docs-worker"
    assert events[2]["text"] == "Also check API table."

    assert events[3]["direction"] == "outbound"
    assert events[3]["text"] == "Focus on v2 endpoints."

    assert events[4]["direction"] == "inbound"
    assert events[4]["sender_kind"] == "subagent"
    assert events[4]["sender_label"] == "docs-worker"
    assert events[4]["text"] == "README audit complete."

    assert events[5]["agent_id"] == "thread-sub-1"
    assert events[5]["state"] == "completed"
    assert "2 outdated links" in events[5]["result"]

    assert events[6]["agent_id"] == "thread-sub-1"
    assert events[6]["state"] == "stopped"


def test_codex_item_completed_subagent_activity_and_collab_tool_call():
    adapter = CodexTranscriptAdapter()
    records = [
        _rec("session_meta", {"id": "sess-collab"}),
        _rec(
            "event_msg",
            {
                "type": "item_completed",
                "turn_id": "t-1",
                "started_at_ms": 1000,
                "completed_at_ms": 1500,
                "item": {
                    "type": "SubAgentActivity",
                    "id": "sa_1",
                    "agent_thread_id": "thr-1",
                    "agent_path": "/main/analyzer",
                    "kind": "started",
                    "model": "gpt-5.4",
                },
            },
            ts="2026-12-06T10:03:00Z",
        ),
        _rec(
            "event_msg",
            {
                "type": "item_completed",
                "turn_id": "t-1",
                "started_at_ms": 1000,
                "completed_at_ms": 5500,
                "item": {
                    "type": "SubAgentActivity",
                    "id": "sa_2",
                    "agent_thread_id": "thr-1",
                    "agent_path": "/main/analyzer",
                    "kind": "completed",
                    "model": None,
                },
            },
            ts="2026-12-06T10:03:05Z",
        ),
        # Empty wait CollabAgentToolCall should emit nothing
        _rec(
            "event_msg",
            {
                "type": "item_completed",
                "turn_id": "t-1",
                "item": {
                    "type": "CollabAgentToolCall",
                    "id": "collab_empty",
                    "tool": "wait",
                    "status": "completed",
                    "agents_states": {},
                    "receiver_agents": [],
                    "receiver_thread_ids": [],
                },
            },
            ts="2026-12-06T10:03:06Z",
        ),
        # Populated CollabAgentToolCall -> subagent_update
        _rec(
            "event_msg",
            {
                "type": "item_completed",
                "turn_id": "t-1",
                "started_at_ms": 2000,
                "completed_at_ms": 4200,
                "item": {
                    "type": "CollabAgentToolCall",
                    "id": "collab_wait_1",
                    "tool": "wait",
                    "status": "completed",
                    "receiver_agents": [
                        {"thread_id": "thr-2", "nickname": "tester", "role": "qa"}
                    ],
                    "agents_states": {
                        "thr-2": {"status": "failed", "message": "1 test failed"},
                    },
                },
            },
            ts="2026-12-06T10:03:07Z",
        ),
    ]

    events = adapter.parse_records(records)
    assert all(validate_event(ev) for ev in events)
    assert len(events) == 3
    assert all(ev["type"] == "subagent_update" for ev in events)

    assert events[0]["agent_id"] == "thr-1"
    assert events[0]["label"] == "analyzer"
    assert events[0]["state"] == "working"
    assert events[0]["model"] == "gpt-5.4"

    assert events[1]["agent_id"] == "thr-1"
    assert events[1]["label"] == "analyzer"
    assert events[1]["state"] == "completed"
    assert events[1]["duration_ms"] == 4500

    assert events[2]["agent_id"] == "thr-2"
    assert events[2]["label"] == "tester"
    assert events[2]["agent_type"] == "qa"
    assert events[2]["state"] == "failed"
    assert events[2]["duration_ms"] == 2200
    assert events[2]["result"] == "1 test failed"


# ------------------------------------------------------------------ 4. item_completed & Deduplication


def test_codex_item_completed_variants_and_plan_review():
    adapter = CodexTranscriptAdapter()
    records = [
        _rec("session_meta", {"id": "sess-items"}),
        _rec("turn_context", {"model": "o4-mini"}),
        _rec(
            "event_msg",
            {
                "type": "item_completed",
                "turn_id": "t-1",
                "item": {
                    "type": "UserMessage",
                    "id": "u_ic_1",
                    "content": [{"type": "Text", "text": "Design the schema"}],
                },
            },
            ts="2026-12-06T10:04:00Z",
        ),
        _rec(
            "event_msg",
            {
                "type": "item_completed",
                "turn_id": "t-1",
                "item": {
                    "type": "Reasoning",
                    "id": "rs_ic_1",
                    "summary_text": [{"type": "Text", "text": "Checking table constraints."}],
                },
            },
            ts="2026-12-06T10:04:01Z",
        ),
        _rec(
            "event_msg",
            {
                "type": "item_completed",
                "turn_id": "t-1",
                "item": {
                    "type": "CommandExecution",
                    "id": "cmd_ic_1",
                    "command": ["pytest", "-q"],
                    "cwd": "/repo",
                    "aggregated_output": "5 passed",
                    "exit_code": 0,
                    "duration": {"secs": 1, "nanos": 350_000_000},
                    "status": "completed",
                },
            },
            ts="2026-12-06T10:04:02Z",
        ),
        _rec(
            "event_msg",
            {
                "type": "item_completed",
                "turn_id": "t-1",
                "item": {
                    "type": "Plan",
                    "id": "plan_ic_1",
                    "title": "Schema Migration Plan",
                    "text": "1. Add column\n2. Backfill rows",
                },
            },
            ts="2026-12-06T10:04:03Z",
        ),
        _rec(
            "event_msg",
            {
                "type": "item_completed",
                "turn_id": "t-1",
                "item": {
                    "type": "AgentMessage",
                    "id": "am_ic_1",
                    "phase": "final_answer",
                    "content": [{"type": "Text", "text": "Schema is ready."}],
                },
            },
            ts="2026-12-06T10:04:04Z",
        ),
    ]

    events = adapter.parse_records(records)
    assert all(validate_event(ev) for ev in events)
    assert [ev["type"] for ev in events] == [
        "user_message",
        "thinking",
        "tool_start",
        "tool_result",
        "plan_review",
        "assistant_message",
    ]
    assert events[2]["input"] == {"command": "pytest -q", "cwd": "/repo"}
    assert events[3]["exit_code"] == 0
    assert events[3]["duration_ms"] == 1350
    assert events[3]["output"] == "5 passed"
    assert events[4]["title"] == "Schema Migration Plan"
    assert "Add column" in events[4]["plan_text"]
    assert events[5]["text"] == "Schema is ready."


def test_codex_message_deduplication_preserves_repeated_turns():
    adapter = CodexTranscriptAdapter()
    records = [
        _rec("session_meta", {"id": "sess-dedup"}),
        # Turn 1: duplicated user_message and duplicated assistant_message (ri + em + ic)
        _rec("event_msg", {"type": "task_started", "turn_id": "t-1"}, ts="2026-12-06T10:05:00Z"),
        _rec(
            "response_item",
            {
                "type": "message",
                "id": "u-1",
                "role": "user",
                "content": [{"type": "input_text", "text": "continue"}],
            },
            ts="2026-12-06T10:05:01Z",
        ),
        _rec(
            "event_msg",
            {"type": "user_message", "message": "continue"},
            ts="2026-12-06T10:05:01Z",
        ),
        _rec(
            "event_msg",
            {
                "type": "item_completed",
                "turn_id": "t-1",
                "item": {
                    "type": "AgentMessage",
                    "id": "msg_a1",
                    "content": [{"type": "Text", "text": "Step 1 done."}],
                },
            },
            ts="2026-12-06T10:05:02Z",
        ),
        _rec(
            "response_item",
            {
                "type": "message",
                "id": "msg_a1",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "Step 1 done."}],
            },
            ts="2026-12-06T10:05:02Z",
        ),
        _rec(
            "event_msg",
            {"type": "agent_message", "message": "Step 1 done."},
            ts="2026-12-06T10:05:02Z",
        ),
        _rec("event_msg", {"type": "task_complete", "turn_id": "t-1"}, ts="2026-12-06T10:05:03Z"),
        # Turn 2: SAME user message "continue" MUST still be emitted once!
        _rec("event_msg", {"type": "task_started", "turn_id": "t-2"}, ts="2026-12-06T10:05:10Z"),
        _rec(
            "response_item",
            {
                "type": "message",
                "id": "u-2",
                "role": "user",
                "content": [{"type": "input_text", "text": "continue"}],
            },
            ts="2026-12-06T10:05:11Z",
        ),
        _rec(
            "event_msg",
            {"type": "user_message", "message": "continue"},
            ts="2026-12-06T10:05:11Z",
        ),
        _rec(
            "event_msg",
            {"type": "agent_message", "message": "Step 2 done."},
            ts="2026-12-06T10:05:12Z",
        ),
        _rec(
            "response_item",
            {
                "type": "message",
                "id": "msg_a2",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "Step 2 done."}],
            },
            ts="2026-12-06T10:05:12Z",
        ),
        _rec("event_msg", {"type": "task_complete", "turn_id": "t-2"}, ts="2026-12-06T10:05:13Z"),
    ]

    events = adapter.parse_records(records)
    assert all(validate_event(ev) for ev in events)
    assert [(ev["type"], ev.get("text")) for ev in events] == [
        ("user_message", "continue"),
        ("assistant_message", "Step 1 done."),
        ("turn_end", None),
        ("user_message", "continue"),
        ("assistant_message", "Step 2 done."),
        ("turn_end", None),
    ]


def test_codex_command_execution_pairs_with_open_exec_without_duplicates():
    adapter = CodexTranscriptAdapter()
    records = [
        _rec("session_meta", {"id": "sess-exec-pair"}),
        _rec(
            "response_item",
            {
                "type": "custom_tool_call",
                "call_id": "call_exec_1",
                "name": "exec",
                "input": "ls -la",
            },
            ts="2026-12-06T10:06:00Z",
        ),
        _rec(
            "event_msg",
            {
                "type": "item_completed",
                "turn_id": "t-1",
                "item": {
                    "type": "CommandExecution",
                    "id": "exec-internal-99",
                    "command": ["bash", "-lc", "ls -la"],
                    "aggregated_output": "README.md\n",
                    "exit_code": 0,
                    "duration": {"secs": 0, "nanos": 120_000_000},
                    "status": "completed",
                },
            },
            ts="2026-12-06T10:06:01Z",
        ),
        _rec(
            "response_item",
            {
                "type": "custom_tool_call_output",
                "call_id": "call_exec_1",
                "output": [{"type": "input_text", "text": "README.md\n"}],
            },
            ts="2026-12-06T10:06:02Z",
        ),
    ]

    events = adapter.parse_records(records)
    assert all(validate_event(ev) for ev in events)
    assert [ev["type"] for ev in events] == ["tool_start", "tool_result"]
    assert events[0]["tool_id"] == "call_exec_1"
    assert events[0]["input"]["command"] == "ls -la"
    assert events[1]["tool_id"] == "call_exec_1"
    assert events[1]["exit_code"] == 0
    assert events[1]["duration_ms"] == 120


# ------------------------------------------------------------------ 5. turn_aborted & compaction


def test_codex_turn_aborted_and_compaction_notices():
    adapter = CodexTranscriptAdapter()
    records = [
        _rec("session_meta", {"id": "sess-notices"}),
        _rec(
            "event_msg",
            {"type": "turn_aborted", "reason": "interrupted"},
            ts="2026-12-06T10:07:00Z",
        ),
        _rec(
            "compacted",
            {"message": "", "tokens_before": 90000, "tokens_after": 12000},
            ts="2026-12-06T10:07:01Z",
            ordinal=10,
        ),
        _rec(
            "event_msg",
            {"type": "context_compacted"},
            ts="2026-12-06T10:07:02Z",
        ),
        _rec(
            "event_msg",
            {
                "type": "item_completed",
                "turn_id": "t-2",
                "item": {"type": "ContextCompaction", "id": "cc_1"},
            },
            ts="2026-12-06T10:07:03Z",
        ),
        _rec(
            "event_msg",
            {"type": "stream_error", "message": "network reset"},
            ts="2026-12-06T10:07:04Z",
        ),
    ]

    events = adapter.parse_records(records)
    assert all(validate_event(ev) for ev in events)
    assert [ev["type"] for ev in events] == ["notice", "notice", "notice", "notice", "error"]

    interrupted = events[0]
    assert interrupted["kind"] == "interrupted"
    assert interrupted["label"] == "对话已中断"
    assert interrupted["detail"] == "interrupted"
    assert interrupted["can_continue"] is True
    assert interrupted["tone"] == "warn"

    for compact_ev in events[1:4]:
        assert compact_ev["kind"] == "compaction"
        assert compact_ev["label"] == "上下文已压缩"
        assert compact_ev["tone"] == "info"
    assert events[1]["tokens_before"] == 90000
    assert events[1]["tokens_after"] == 12000

    assert events[4]["message"] == "network reset"


# ------------------------------------------------------------------ 6. Shell JSON, view_image, MCP, web_search, <skill>


def test_codex_shell_json_unwrapping_and_cmd_normalization():
    adapter = CodexTranscriptAdapter()
    records = [
        _rec("session_meta", {"id": "sess-shell"}),
        _rec(
            "response_item",
            {
                "type": "function_call",
                "call_id": "call_sh_1",
                "name": "exec_command",
                "arguments": json.dumps({"cmd": "git status --short"}),
            },
            ts="2026-12-06T10:08:00Z",
        ),
        _rec(
            "response_item",
            {
                "type": "function_call_output",
                "call_id": "call_sh_1",
                "output": json.dumps({
                    "output": " M src/app.py\n",
                    "metadata": {"exit_code": 0, "duration_seconds": 1.25},
                }),
            },
            ts="2026-12-06T10:08:01Z",
        ),
        _rec(
            "response_item",
            {
                "type": "local_shell_call",
                "call_id": "call_lsc_1",
                "action": {
                    "type": "exec",
                    "command": ["false"],
                    "working_directory": "/tmp/demo",
                },
            },
            ts="2026-12-06T10:08:02Z",
        ),
        _rec(
            "response_item",
            {
                "type": "function_call_output",
                "call_id": "call_lsc_1",
                "output": json.dumps({
                    "output": "failed",
                    "metadata": {"exit_code": 1, "duration_seconds": 0.4},
                }),
            },
            ts="2026-12-06T10:08:03Z",
        ),
    ]

    events = adapter.parse_records(records)
    assert all(validate_event(ev) for ev in events)
    assert [ev["type"] for ev in events] == [
        "tool_start",
        "tool_result",
        "tool_start",
        "tool_result",
    ]
    assert events[0]["input"]["command"] == "git status --short"
    assert events[1]["output"] == " M src/app.py\n"
    assert events[1]["exit_code"] == 0
    assert events[1]["duration_ms"] == 1250
    assert events[1]["is_error"] is False

    assert events[2]["name"] == "local_shell"
    assert events[2]["input"] == {"command": ["false"], "cwd": "/tmp/demo"}
    assert events[3]["output"] == "failed"
    assert events[3]["exit_code"] == 1
    assert events[3]["duration_ms"] == 400
    assert events[3]["is_error"] is True


def test_codex_view_image_and_user_media_attachments():
    adapter = CodexTranscriptAdapter()
    data_url = "data:image/png;base64,iVBORw0KGgo="
    records = [
        _rec("session_meta", {"id": "sess-media"}),
        # User message with input_image block + local_image block
        _rec(
            "response_item",
            {
                "type": "message",
                "id": "u_img_1",
                "role": "user",
                "content": [
                    {"type": "input_text", "text": "Inspect this screenshot"},
                    {"type": "input_image", "image_url": data_url},
                    {"type": "local_image", "path": "/tmp/mock/ui.jpg"},
                ],
            },
            ts="2026-12-06T10:09:00Z",
        ),
        # view_image tool call + output carrying input_image
        _rec(
            "response_item",
            {
                "type": "function_call",
                "call_id": "call_vi_1",
                "name": "view_image",
                "arguments": json.dumps({"path": "/tmp/mock/chart.png"}),
            },
            ts="2026-12-06T10:09:01Z",
        ),
        _rec(
            "response_item",
            {
                "type": "function_call_output",
                "call_id": "call_vi_1",
                "output": [{"type": "input_image", "detail": "high", "image_url": data_url}],
            },
            ts="2026-12-06T10:09:02Z",
        ),
        # event_msg:user_message with local_images in a later turn
        _rec(
            "event_msg",
            {
                "type": "user_message",
                "message": "Check second image",
                "local_images": ["/tmp/mock/second.webp"],
            },
            ts="2026-12-06T10:09:03Z",
        ),
    ]

    events = adapter.parse_records(records)
    assert all(validate_event(ev) for ev in events)
    assert [ev["type"] for ev in events] == [
        "user_message",
        "tool_start",
        "tool_result",
        "user_message",
    ]

    assert len(events[0]["media"]) == 2
    assert events[0]["media"][0]["data_url"] == data_url
    assert events[0]["media"][0]["mime_type"] == "image/png"
    assert events[0]["media"][1]["path"] == "/tmp/mock/ui.jpg"
    assert events[0]["media"][1]["mime_type"] == "image/jpeg"

    assert len(events[2]["media"]) == 1
    assert events[2]["media"][0]["data_url"] == data_url
    assert events[2]["media"][0]["path"] == "/tmp/mock/chart.png"
    assert events[2]["media"][0]["label"] == "chart.png"

    assert events[3]["media"] == [
        {"mime_type": "image/webp", "path": "/tmp/mock/second.webp", "label": "second.webp"}
    ]


def test_codex_mcp_tool_call_end_and_web_search_results():
    adapter = CodexTranscriptAdapter()
    records = [
        _rec("session_meta", {"id": "sess-mcp-web"}),
        # MCP call: function_call -> mcp_tool_call_end -> trailing function_call_output (deduped!)
        _rec(
            "response_item",
            {
                "type": "function_call",
                "call_id": "call_mcp_1",
                "name": "mcp__docs_srv__search_docs",
                "arguments": json.dumps({"query": "streaming"}),
            },
            ts="2026-12-06T10:10:00Z",
        ),
        _rec(
            "event_msg",
            {
                "type": "mcp_tool_call_end",
                "call_id": "call_mcp_1",
                "duration": {"secs": 0, "nanos": 320_000_000},
                "invocation": {
                    "server": "docs_srv",
                    "tool": "search_docs",
                    "arguments": {"query": "streaming"},
                },
                "result": {
                    "Ok": {
                        "content": [{"type": "text", "text": "Streaming guide found."}],
                        "isError": False,
                    }
                },
            },
            ts="2026-12-06T10:10:01Z",
        ),
        _rec(
            "response_item",
            {
                "type": "function_call_output",
                "call_id": "call_mcp_1",
                "output": "duplicate raw output",
            },
            ts="2026-12-06T10:10:02Z",
        ),
        # MCP error result
        _rec(
            "event_msg",
            {
                "type": "mcp_tool_call_end",
                "call_id": "call_mcp_err",
                "duration": {"secs": 2, "nanos": 0},
                "invocation": {"server": "db_srv", "tool": "query"},
                "result": {"Err": "connection refused"},
            },
            ts="2026-12-06T10:10:03Z",
        ),
        # web_search_call with clickable sources
        _rec(
            "response_item",
            {
                "type": "web_search_call",
                "id": "ws_1",
                "status": "completed",
                "action": {
                    "type": "search",
                    "query": "python difflib unified_diff",
                    "sources": [
                        {
                            "title": "difflib — Python Docs",
                            "url": "https://docs.python.org/3/library/difflib.html",
                            "snippet": "Helpers for computing deltas",
                        }
                    ],
                },
            },
            ts="2026-12-06T10:10:04Z",
        ),
    ]

    events = adapter.parse_records(records)
    assert all(validate_event(ev) for ev in events)
    assert [ev["type"] for ev in events] == [
        "tool_start",
        "tool_result",
        "tool_result",
        "tool_start",
        "tool_result",
    ]

    assert events[0]["mcp_server"] == "docs_srv"
    assert events[1]["mcp_server"] == "docs_srv"
    assert events[1]["duration_ms"] == 320
    assert events[1]["is_error"] is False
    assert events[1]["output"] == "Streaming guide found."

    assert events[2]["mcp_server"] == "db_srv"
    assert events[2]["duration_ms"] == 2000
    assert events[2]["is_error"] is True
    assert events[2]["output"] == "connection refused"

    assert events[3]["name"] == "web_search"
    assert events[3]["input"]["query"] == "python difflib unified_diff"
    assert events[4]["web_results"] == [
        {
            "title": "difflib — Python Docs",
            "url": "https://docs.python.org/3/library/difflib.html",
            "snippet": "Helpers for computing deltas",
        }
    ]


def test_codex_strips_injected_skill_environment_and_agents_wrappers():
    adapter = CodexTranscriptAdapter()
    records = [
        _rec("session_meta", {"id": "sess-strip"}),
        # Pure boilerplate messages -> completely suppressed
        _rec(
            "response_item",
            {
                "type": "message",
                "id": "u_env",
                "role": "user",
                "content": [
                    {
                        "type": "input_text",
                        "text": "<environment_context>\n  <cwd>/work/repo</cwd>\n</environment_context>",
                    }
                ],
            },
            ts="2026-12-06T10:11:00Z",
        ),
        _rec(
            "response_item",
            {
                "type": "message",
                "id": "u_agents",
                "role": "user",
                "content": [
                    {
                        "type": "input_text",
                        "text": "# AGENTS.md instructions for /work/repo\n\n<INSTRUCTIONS>\nFollow rules.\n</INSTRUCTIONS>",
                    }
                ],
            },
            ts="2026-12-06T10:11:01Z",
        ),
        _rec(
            "response_item",
            {
                "type": "message",
                "id": "u_perm",
                "role": "user",
                "content": [
                    {
                        "type": "input_text",
                        "text": "<permissions instructions>\nSandbox policy\n</permissions instructions>",
                    }
                ],
            },
            ts="2026-12-06T10:11:02Z",
        ),
        _rec(
            "response_item",
            {
                "type": "message",
                "id": "u_aborted_wrap",
                "role": "user",
                "content": [
                    {
                        "type": "input_text",
                        "text": "<turn_aborted>\nUser interrupted.\n</turn_aborted>",
                    }
                ],
            },
            ts="2026-12-06T10:11:03Z",
        ),
        # Mixed message: <skill>...</skill> + <AGENTS.md>...</AGENTS.md> + real user request
        _rec(
            "response_item",
            {
                "type": "message",
                "id": "u_real",
                "role": "user",
                "content": [
                    {
                        "type": "input_text",
                        "text": (
                            "<skill>\n<name>demo</name>\nLong skill instructions\n</skill>\n"
                            "<AGENTS.md>repo rules</AGENTS.md>\n"
                            "Please run the test suite."
                        ),
                    }
                ],
            },
            ts="2026-12-06T10:11:04Z",
        ),
    ]

    events = adapter.parse_records(records)
    assert all(validate_event(ev) for ev in events)
    assert len(events) == 1
    assert events[0]["type"] == "user_message"
    assert events[0]["text"] == "Please run the test suite."
