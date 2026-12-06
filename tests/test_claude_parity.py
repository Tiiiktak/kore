"""Unit tests for Claude Code transcript & stream-json P0 + P1 parity upgrades."""
from __future__ import annotations

import json
import os
import sys

SRC_DIR = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src")
if SRC_DIR not in sys.path:
    sys.path.insert(0, SRC_DIR)

from kore.chat.events import PROTOCOL_VERSION, validate_event
from kore.chat.providers.claude import ClaudeTranscriptAdapter
from kore.chat.runtime.claude_stream import _ClaudeStreamState, translate_claude_message


def test_claude_teammate_messages_and_send_message() -> None:
    records = [
        # Single inbound <teammate-message> with all attributes
        {
            "type": "user",
            "uuid": "u-tm-1",
            "timestamp": "2026-12-06T10:00:00Z",
            "message": {
                "role": "user",
                "content": (
                    '<teammate-message teammate_id="researcher-1" color="blue" '
                    'summary="Finished API audit">\nFound 3 endpoints needing auth.\n</teammate-message>'
                ),
            },
        },
        # Multiple <teammate-message> blocks in one user record (second omits summary)
        {
            "type": "user",
            "uuid": "u-tm-2",
            "timestamp": "2026-12-06T10:00:05Z",
            "message": {
                "role": "user",
                "content": [
                    {
                        "type": "text",
                        "text": (
                            '<teammate-message teammate_id="worker-a" color="green">First update body</teammate-message>\n'
                            '<teammate-message teammate_id="worker-b">Second update body</teammate-message>'
                        ),
                    }
                ],
            },
        },
        # Outbound SendMessage tool_use (success ack suppressed, error preserved)
        {
            "type": "assistant",
            "uuid": "a-sm-1",
            "timestamp": "2026-12-06T10:00:10Z",
            "message": {
                "id": "m-sm-1",
                "content": [
                    {
                        "type": "tool_use",
                        "id": "toolu_sm_ok",
                        "name": "SendMessage",
                        "input": {
                            "recipient": "researcher-1",
                            "summary": "Check rate limits",
                            "content": "Please also inspect the retry middleware.",
                        },
                    },
                    {
                        "type": "tool_use",
                        "id": "toolu_sm_err",
                        "name": "SendMessage",
                        "input": {
                            "recipient": "missing-worker",
                            "content": "Ping",
                        },
                    },
                ],
            },
        },
        {
            "type": "user",
            "uuid": "u-sm-res",
            "timestamp": "2026-12-06T10:00:11Z",
            "message": {
                "role": "user",
                "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_sm_ok", "content": "Message sent."},
                    {
                        "type": "tool_result",
                        "tool_use_id": "toolu_sm_err",
                        "content": "Recipient not found",
                        "is_error": True,
                    },
                ],
            },
        },
    ]

    adapter = ClaudeTranscriptAdapter()
    events = adapter.parse_records(records, session_id="s-team")
    assert all(validate_event(ev) for ev in events)
    assert [ev["type"] for ev in events] == [
        "agent_message",
        "agent_message",
        "agent_message",
        "agent_message",
        "agent_message",
        "tool_result",  # only the errored SendMessage result survives
    ]
    assert not any(ev["type"] == "user_message" for ev in events)

    tm1 = events[0]
    assert tm1["direction"] == "inbound"
    assert tm1["sender_kind"] == "teammate"
    assert tm1["sender_id"] == "researcher-1"
    assert tm1["sender_label"] == "researcher-1"
    assert tm1["color"] == "blue"
    assert tm1["summary"] == "Finished API audit"
    assert tm1["text"] == "Found 3 endpoints needing auth."

    tm2, tm3 = events[1], events[2]
    assert tm2["sender_id"] == "worker-a" and tm2["color"] == "green"
    assert tm2["summary"] == "First update body"
    assert tm3["sender_id"] == "worker-b" and "color" not in tm3
    assert tm3["summary"] == "Second update body"

    out1 = events[3]
    assert out1["direction"] == "outbound"
    assert out1["sender_kind"] == "parent"
    assert out1["sender_label"] == "主 Agent"
    assert out1["target"] == "researcher-1"
    assert out1["summary"] == "Check rate limits"
    assert out1["text"] == "Please also inspect the retry middleware."

    err_tr = events[5]
    assert err_tr["tool_id"] == "toolu_sm_err"
    assert err_tr["is_error"] is True


def test_claude_auto_backgrounded_bash_via_tool_use_result() -> None:
    records = [
        {
            "type": "assistant",
            "uuid": "a-bash-1",
            "timestamp": "2026-12-06T10:05:00Z",
            "message": {
                "id": "m-bash-1",
                "content": [
                    {
                        "type": "tool_use",
                        "id": "toolu_bash_fg",
                        "name": "Bash",
                        "input": {
                            "command": "python3 train.py --epochs 10",
                            "description": "Run training job",
                        },
                    }
                ],
            },
        },
        {
            "type": "user",
            "uuid": "u-bash-bg",
            "timestamp": "2026-12-06T10:05:10Z",
            "toolUseResult": {
                "stdout": "Epoch 1/10...",
                "stderr": "",
                "backgroundTaskId": "bg_train_42",
                "outputFile": "/tmp/train-42.log",
            },
            "message": {
                "role": "user",
                "content": [
                    {
                        "type": "tool_result",
                        "tool_use_id": "toolu_bash_fg",
                        "content": "Command running in background with ID: bg_train_42",
                    }
                ],
            },
        },
        {
            "type": "user",
            "uuid": "u-bash-done",
            "origin": {"kind": "task-notification"},
            "timestamp": "2026-12-06T10:06:00Z",
            "message": {
                "role": "user",
                "content": (
                    "<task-notification>"
                    "<task-id>bg_train_42</task-id>"
                    "<status>completed</status>"
                    "<summary>Training finished</summary>"
                    "<result>val_acc=0.98</result>"
                    "<usage><duration_ms>50000</duration_ms></usage>"
                    "</task-notification>"
                ),
            },
        },
    ]

    adapter = ClaudeTranscriptAdapter()
    events = adapter.parse_records(records, session_id="s-bg")
    assert all(validate_event(ev) for ev in events)
    assert [ev["type"] for ev in events] == [
        "tool_start",
        "background_task",
        "background_task",
    ]

    bg_start, bg_done = events[1], events[2]
    assert bg_start["state"] == "working"
    assert bg_start["task_id"] == "bg_train_42"
    assert bg_start["tool_id"] == "toolu_bash_fg"
    assert bg_start["kind"] == "shell"
    assert bg_start["label"] == "Run training job"
    assert bg_start["command"] == "python3 train.py --epochs 10"
    assert bg_start["output_file"] == "/tmp/train-42.log"

    assert bg_done["state"] == "completed"
    assert bg_done["task_id"] == "bg_train_42"
    assert bg_done["tool_id"] == "toolu_bash_fg"
    assert bg_done["command"] == "python3 train.py --epochs 10"
    assert bg_done["output"] == "val_acc=0.98"
    assert bg_done["duration_ms"] == 50000


def test_claude_task_notification_monitor_event_and_subagent_usage() -> None:
    records = [
        {
            "type": "assistant",
            "uuid": "a-sub-1",
            "timestamp": "2026-12-06T10:10:00Z",
            "message": {
                "id": "m-sub-1",
                "content": [
                    {
                        "type": "tool_use",
                        "id": "toolu_ag_10",
                        "name": "Agent",
                        "input": {"name": "schema-auditor", "subagent_type": "Explore"},
                    }
                ],
            },
        },
        # Subagent notification using <subagent_tokens> + <tool_uses>
        {
            "type": "user",
            "uuid": "u-sub-done",
            "origin": {"kind": "task-notification"},
            "timestamp": "2026-12-06T10:10:25Z",
            "message": {
                "role": "user",
                "content": (
                    "<task-notification>"
                    "<task-id>ag-auditor-9</task-id>"
                    "<tool-use-id>toolu_ag_10</tool-use-id>"
                    "<status>completed</status>"
                    "<summary>Audited 14 models</summary>"
                    "<result>No schema drift found.</result>"
                    "<usage><subagent_tokens>9200</subagent_tokens><tool_uses>17</tool_uses><duration_ms>25000</duration_ms></usage>"
                    "</task-notification>"
                ),
            },
        },
        # Monitor notification using <event> tag (no <result> tag)
        {
            "type": "user",
            "uuid": "u-mon-ev",
            "origin": {"kind": "task-notification"},
            "timestamp": "2026-12-06T10:10:30Z",
            "message": {
                "role": "user",
                "content": (
                    "<task-notification>"
                    "<task-id>mon-build-3</task-id>"
                    "<status>running</status>"
                    "<summary>Build watcher event</summary>"
                    "<event>ERROR: test_auth failed on line 42</event>"
                    "</task-notification>"
                ),
            },
        },
    ]

    adapter = ClaudeTranscriptAdapter()
    events = adapter.parse_records(records, session_id="s-notif")
    assert all(validate_event(ev) for ev in events)
    assert [ev["type"] for ev in events] == [
        "subagent_update",
        "subagent_update",
        "background_task",
    ]

    sub_done = events[1]
    assert sub_done["agent_id"] == "ag-auditor-9"
    assert sub_done["state"] == "completed"
    assert sub_done["tokens"] == 9200
    assert sub_done["tool_uses"] == 17
    assert sub_done["duration_ms"] == 25000
    assert sub_done["summary"] == "Audited 14 models"
    assert sub_done["result"] == "No schema drift found."

    mon_ev = events[2]
    assert mon_ev["task_id"] == "mon-build-3"
    assert mon_ev["kind"] == "monitor"
    assert mon_ev["state"] == "working"
    assert mon_ev["output"] == "ERROR: test_auth failed on line 42"


def test_claude_structured_patch_and_bash_edit_diff() -> None:
    records = [
        {
            "type": "assistant",
            "uuid": "a-edit-1",
            "timestamp": "2026-12-06T10:15:00Z",
            "message": {
                "id": "m-edit-1",
                "content": [
                    {
                        "type": "tool_use",
                        "id": "toolu_edit_sp",
                        "name": "Edit",
                        "input": {
                            "file_path": "/work/server.py",
                            "old_string": "PORT = 8000",
                            "new_string": "PORT = 8427",
                        },
                    },
                    {
                        "type": "tool_use",
                        "id": "toolu_bash_sed",
                        "name": "Bash",
                        "input": {"command": "sed -i 's/foo/bar/' /work/cfg.ini"},
                    },
                ],
            },
        },
        {
            "type": "user",
            "uuid": "u-edit-sp-res",
            "timestamp": "2026-12-06T10:15:01Z",
            "toolUseResult": {
                "filePath": "/work/server.py",
                "structuredPatch": [
                    {
                        "oldStart": 42,
                        "oldLines": 3,
                        "newStart": 42,
                        "newLines": 3,
                        "lines": [" HOST = '0.0.0.0'", "-PORT = 8000", "+PORT = 8427", " DEBUG = False"],
                    }
                ],
            },
            "message": {
                "role": "user",
                "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_edit_sp", "content": "File updated."}
                ],
            },
        },
        {
            "type": "user",
            "uuid": "u-bash-sed-res",
            "timestamp": "2026-12-06T10:15:02Z",
            "toolUseResult": {
                "stdout": "",
                "stderr": "",
                "bashEditDiff": {
                    "files": [
                        {
                            "filePath": "/work/cfg.ini",
                            "hunks": [
                                {
                                    "oldStart": 10,
                                    "oldLines": 2,
                                    "newStart": 10,
                                    "newLines": 2,
                                    "lines": ["-mode = foo", "+mode = bar", " enabled = true"],
                                }
                            ],
                        }
                    ],
                    "moreFiles": False,
                },
            },
            "message": {
                "role": "user",
                "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_bash_sed", "content": ""}
                ],
            },
        },
    ]

    adapter = ClaudeTranscriptAdapter()
    events = adapter.parse_records(records, session_id="s-diff")
    assert all(validate_event(ev) for ev in events)

    # Upgraded Edit file_change carries real line-numbered unified diff + structured hunks
    patch_fcs = [ev for ev in events if ev["type"] == "file_change" and ev.get("hunks")]
    assert len(patch_fcs) == 2

    edit_fc = patch_fcs[0]
    assert edit_fc["tool_id"] == "toolu_edit_sp"
    assert edit_fc["path"] == "/work/server.py"
    assert edit_fc["action"] == "edit"
    assert "@@ -42,3 +42,3 @@" in edit_fc["diff"]
    assert "-PORT = 8000" in edit_fc["diff"] and "+PORT = 8427" in edit_fc["diff"]
    assert edit_fc["hunks"][0]["old_start"] == 42
    assert edit_fc["hunks"][0]["new_lines"] == 3

    bash_fc = patch_fcs[1]
    assert bash_fc["tool_id"] == "toolu_bash_sed"
    assert bash_fc["path"] == "/work/cfg.ini"
    assert "@@ -10,2 +10,2 @@" in bash_fc["diff"]
    assert bash_fc["hunks"][0]["old_start"] == 10


def test_claude_plan_mode_and_plan_review_lifecycle() -> None:
    records = [
        {
            "type": "assistant",
            "uuid": "a-plan-1",
            "timestamp": "2026-12-06T10:20:00Z",
            "message": {
                "id": "m-plan-1",
                "content": [
                    {"type": "tool_use", "id": "toolu_enter_p", "name": "EnterPlanMode", "input": {}},
                ],
            },
        },
        {
            "type": "user",
            "uuid": "u-plan-1",
            "message": {
                "role": "user",
                "content": [{"type": "tool_result", "tool_use_id": "toolu_enter_p", "content": "Entered plan mode"}],
            },
        },
        {
            "type": "assistant",
            "uuid": "a-plan-2",
            "timestamp": "2026-12-06T10:20:10Z",
            "message": {
                "id": "m-plan-2",
                "content": [
                    {
                        "type": "tool_use",
                        "id": "toolu_exit_ok",
                        "name": "ExitPlanMode",
                        "input": {
                            "plan": "1. Add parser\n2. Add tests",
                            "planFilePath": "/work/.plans/p1.md",
                        },
                    }
                ],
            },
        },
        {
            "type": "user",
            "uuid": "u-plan-2",
            "timestamp": "2026-12-06T10:20:20Z",
            "message": {
                "role": "user",
                "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_exit_ok", "content": "User approved the plan."}
                ],
            },
        },
        {
            "type": "assistant",
            "uuid": "a-plan-3",
            "timestamp": "2026-12-06T10:20:30Z",
            "message": {
                "id": "m-plan-3",
                "content": [
                    {
                        "type": "tool_use",
                        "id": "toolu_exit_rej",
                        "name": "ExitPlanMode",
                        "input": {"plan": "Rewrite everything"},
                    }
                ],
            },
        },
        {
            "type": "user",
            "uuid": "u-plan-3",
            "timestamp": "2026-12-06T10:20:40Z",
            "message": {
                "role": "user",
                "content": [
                    {
                        "type": "tool_result",
                        "tool_use_id": "toolu_exit_rej",
                        "content": "Keep changes minimal",
                        "is_error": True,
                    }
                ],
            },
        },
    ]

    adapter = ClaudeTranscriptAdapter()
    events = adapter.parse_records(records, session_id="s-plan")
    assert all(validate_event(ev) for ev in events)
    assert [ev["type"] for ev in events] == [
        "notice",
        "plan_review",
        "plan_review",
        "plan_review",
        "plan_review",
    ]

    assert events[0]["kind"] == "plan_mode"
    assert events[0]["label"] == "已进入规划模式"

    p_pres, p_app = events[1], events[2]
    assert p_pres["status"] == "presented"
    assert p_pres["title"] == "执行计划"
    assert p_pres["plan_path"] == "/work/.plans/p1.md"
    assert "Add parser" in p_pres["plan_text"]

    assert p_app["tool_id"] == "toolu_exit_ok"
    assert p_app["status"] == "approved"
    assert p_app["feedback"] == "User approved the plan."

    p_rej = events[4]
    assert p_rej["tool_id"] == "toolu_exit_rej"
    assert p_rej["status"] == "rejected"
    assert p_rej["feedback"] == "Keep changes minimal"


def test_claude_local_commands_and_inline_bash() -> None:
    records = [
        # Inline !bash input
        {
            "type": "user",
            "uuid": "u-bi-1",
            "timestamp": "2026-12-06T10:25:00Z",
            "message": {"role": "user", "content": "<bash-input>git status -s</bash-input>"},
        },
        # Inline !bash stdout
        {
            "type": "user",
            "uuid": "u-bo-1",
            "timestamp": "2026-12-06T10:25:01Z",
            "message": {
                "role": "user",
                "content": "<bash-stdout> M app.py</bash-stdout><bash-stderr></bash-stderr>",
            },
        },
        # Inline !bash stderr
        {
            "type": "user",
            "uuid": "u-be-1",
            "timestamp": "2026-12-06T10:25:02Z",
            "message": {
                "role": "user",
                "content": "<bash-stdout></bash-stdout><bash-stderr>fatal: not a git repository</bash-stderr>",
            },
        },
        # Slash command invocation + local-command-caveat + ANSI local-command-stdout
        {
            "type": "user",
            "uuid": "u-cmd-1",
            "timestamp": "2026-12-06T10:25:05Z",
            "message": {
                "role": "user",
                "content": "<command-name>/cost</command-name><command-args></command-args>",
            },
        },
        {
            "type": "user",
            "uuid": "u-cmd-out",
            "timestamp": "2026-12-06T10:25:06Z",
            "message": {
                "role": "user",
                "content": (
                    "<local-command-caveat>Caveat: local output</local-command-caveat>"
                    "<local-command-stdout>\x1b[2mTotal cost: $0.42\x1b[22m</local-command-stdout>"
                ),
            },
        },
        # system:local_command header + stdout + empty stdout
        {
            "type": "system",
            "subtype": "local_command",
            "uuid": "sys-lc-1",
            "timestamp": "2026-12-06T10:25:10Z",
            "content": "<command-name>/context</command-name><command-message>context</command-message>",
        },
        {
            "type": "system",
            "subtype": "local_command",
            "uuid": "sys-lc-2",
            "timestamp": "2026-12-06T10:25:11Z",
            "content": "<local-command-stdout>Context usage: 34%</local-command-stdout>",
        },
        {
            "type": "system",
            "subtype": "local_command",
            "uuid": "sys-lc-empty",
            "timestamp": "2026-12-06T10:25:12Z",
            "content": "<local-command-stdout></local-command-stdout>",
        },
    ]

    adapter = ClaudeTranscriptAdapter()
    events = adapter.parse_records(records, session_id="s-lc")
    assert all(validate_event(ev) for ev in events)
    assert [ev["type"] for ev in events] == [
        "user_message",  # !git status -s
        "notice",        # bash stdout
        "notice",        # bash stderr
        "user_message",  # /cost
        "notice",        # /cost stdout
        "notice",        # system:local_command /context stdout
    ]

    assert events[0]["text"] == "!git status -s"
    assert events[1]["kind"] == "command_output"
    assert events[1]["command"] == "!git status -s"
    assert events[1]["detail"] == "M app.py"
    assert events[1]["tone"] == "info"

    assert events[2]["kind"] == "command_output"
    assert events[2]["tone"] == "error"
    assert "not a git repository" in events[2]["detail"]

    assert events[3]["text"] == "/cost"
    assert events[4]["kind"] == "command_output"
    assert events[4]["label"] == "/cost"
    assert events[4]["detail"] == "Total cost: $0.42"
    assert "\x1b" not in events[4]["detail"]

    assert events[5]["kind"] == "command_output"
    assert events[5]["label"] == "/context"
    assert events[5]["command"] == "/context"
    assert events[5]["detail"] == "Context usage: 34%"


def test_claude_scheduled_task_fire_and_task_stop() -> None:
    records = [
        {
            "type": "system",
            "subtype": "scheduled_task_fire",
            "uuid": "sys-sched-1",
            "timestamp": "2026-12-06T10:30:00Z",
            "taskName": "nightly-check",
            "prompt": "Run nightly health suite",
        },
        {
            "type": "assistant",
            "uuid": "a-bg-1",
            "timestamp": "2026-12-06T10:30:05Z",
            "message": {
                "id": "m-bg-1",
                "content": [
                    {
                        "type": "tool_use",
                        "id": "toolu_bg_run",
                        "name": "Bash",
                        "input": {
                            "command": "tail -f /tmp/app.log",
                            "description": "Tail logs",
                            "run_in_background": True,
                        },
                    }
                ],
            },
        },
        {
            "type": "user",
            "uuid": "u-bg-1",
            "toolUseResult": {"backgroundTaskId": "bg_tail_7"},
            "message": {
                "role": "user",
                "content": [{"type": "tool_result", "tool_use_id": "toolu_bg_run", "content": "Started bg_tail_7"}],
            },
        },
        {
            "type": "assistant",
            "uuid": "a-stop-1",
            "timestamp": "2026-12-06T10:30:20Z",
            "message": {
                "id": "m-stop-1",
                "content": [
                    {"type": "tool_use", "id": "toolu_stop_1", "name": "TaskStop", "input": {"task_id": "bg_tail_7"}}
                ],
            },
        },
        {
            "type": "user",
            "uuid": "u-stop-1",
            "message": {
                "role": "user",
                "content": [{"type": "tool_result", "tool_use_id": "toolu_stop_1", "content": "Stopped"}],
            },
        },
    ]

    adapter = ClaudeTranscriptAdapter()
    events = adapter.parse_records(records, session_id="s-sched")
    assert all(validate_event(ev) for ev in events)
    assert [ev["type"] for ev in events] == [
        "notice",
        "background_task",
        "background_task",
        "background_task",
    ]

    sched = events[0]
    assert sched["kind"] == "scheduled_run"
    assert "nightly-check" in sched["label"]
    assert sched["detail"] == "Run nightly health suite"
    assert sched["tone"] == "info"

    stopped = events[3]
    assert stopped["task_id"] == "bg_tail_7"
    assert stopped["state"] == "stopped"
    assert stopped["label"] == "Tail logs"
    assert stopped["command"] == "tail -f /tmp/app.log"


def test_claude_images_synthetic_noise_system_and_usage_limit() -> None:
    huge_b64 = "A" * (600 * 1024)
    records = [
        # Noise record types -> all skipped
        {"type": "file-history-delta", "uuid": "n-1"},
        {"type": "api-request", "uuid": "n-2"},
        {"type": "api-request-blob", "uuid": "n-3"},
        {"type": "api-request-shape", "uuid": "n-4"},
        {"type": "atis-latch", "uuid": "n-5"},
        {"type": "cost-state", "uuid": "n-6"},
        {"type": "tools-used", "uuid": "n-7"},
        {"type": "last-prompt", "uuid": "n-8"},
        # isMeta image source companion + user message with base64 image + text
        {
            "type": "user",
            "uuid": "u-img-meta",
            "isMeta": True,
            "message": {"role": "user", "content": "[Image: source: /work/ui-bug.png]"},
        },
        {
            "type": "user",
            "uuid": "u-img-1",
            "timestamp": "2026-12-06T10:35:00Z",
            "message": {
                "role": "user",
                "content": [
                    {
                        "type": "image",
                        "source": {"type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo="},
                    },
                    {"type": "text", "text": "Fix the alignment in this screenshot"},
                ],
            },
        },
        # Oversized base64 image without text -> bounded media, no huge data_url
        {
            "type": "user",
            "uuid": "u-img-big",
            "timestamp": "2026-12-06T10:35:05Z",
            "message": {
                "role": "user",
                "content": [
                    {
                        "type": "image",
                        "source": {"type": "base64", "media_type": "image/jpeg", "data": huge_b64},
                    }
                ],
            },
        },
        # Synthetic assistant repair frame -> stripped cleanly
        {
            "type": "assistant",
            "uuid": "a-syn-noop",
            "timestamp": "2026-12-06T10:35:10Z",
            "message": {
                "model": "<synthetic>",
                "content": [{"type": "text", "text": "No response requested."}],
            },
        },
        # Usage limit / 429 API error -> notice(kind="usage_limit")
        {
            "type": "assistant",
            "uuid": "a-rl-429",
            "isApiErrorMessage": True,
            "error": "rate_limit",
            "apiErrorStatus": 429,
            "resetsAt": "2026-12-06T12:00:00Z",
            "timestamp": "2026-12-06T10:35:15Z",
            "message": {
                "model": "<synthetic>",
                "content": [{"type": "text", "text": "API Error: Request rejected (429)"}],
            },
        },
        # Model refusal -> notice(kind="usage_limit", can_continue=True)
        {
            "type": "assistant",
            "uuid": "a-refusal",
            "isApiErrorMessage": True,
            "error": "model_refusal_no_fallback",
            "timestamp": "2026-12-06T10:35:20Z",
            "message": {
                "model": "<synthetic>",
                "content": [{"type": "text", "text": "Model refused to respond"}],
            },
        },
        # system:turn_duration -> turn_end(duration_ms=4200), away_summary, agents_killed
        {"type": "system", "subtype": "turn_duration", "uuid": "sys-td", "durationMs": 4200},
        {
            "type": "system",
            "subtype": "away_summary",
            "uuid": "sys-away",
            "timestamp": "2026-12-06T10:35:25Z",
            "content": "Tests are green and deployment is ready.",
        },
        {
            "type": "system",
            "subtype": "agents_killed",
            "uuid": "sys-ak",
            "timestamp": "2026-12-06T10:35:30Z",
            "agentIds": ["ag-1", "ag-2"],
        },
    ]

    adapter = ClaudeTranscriptAdapter()
    events = adapter.parse_records(records, session_id="s-misc")
    assert all(validate_event(ev) for ev in events)
    assert all(ev["v"] == PROTOCOL_VERSION for ev in events)
    assert [ev["type"] for ev in events] == [
        "user_message",  # image + text
        "user_message",  # oversized image only
        "notice",        # 429 rate_limit
        "notice",        # model_refusal_no_fallback
        "turn_end",      # turn_duration
        "notice",        # away_summary
        "notice",        # agents_killed
    ]

    u1 = events[0]
    assert u1["text"] == "Fix the alignment in this screenshot"
    assert len(u1["media"]) == 1
    assert u1["media"][0]["mime_type"] == "image/png"
    assert u1["media"][0]["data_url"] == "data:image/png;base64,iVBORw0KGgo="
    assert u1["media"][0]["path"] == "/work/ui-bug.png"
    assert u1["media"][0]["label"] == "ui-bug.png"

    u2 = events[1]
    assert u2["text"] == ""
    assert u2["media"][0]["omitted"] is True
    assert "data_url" not in u2["media"][0]

    rl = events[2]
    assert rl["kind"] == "usage_limit"
    assert rl["can_continue"] is True
    assert rl["tone"] == "warn"
    assert rl["reset_at"] == "2026-12-06T12:00:00Z"

    ref = events[3]
    assert ref["kind"] == "usage_limit"
    assert ref["can_continue"] is True
    assert ref["tone"] == "warn"

    td = events[4]
    assert td["duration_ms"] == 4200

    away = events[5]
    assert away["kind"] == "away_summary"
    assert "Tests are green" in away["detail"]

    ak = events[6]
    assert ak["kind"] == "system"
    assert "2" in ak["detail"]


def test_claude_stream_api_retry_child_tool_and_rate_limit() -> None:
    st = _ClaudeStreamState()

    # 1. api_retry -> notice(kind="api_retry", tone="warn") aligned with claude.py
    retry_evs = translate_claude_message(
        {"type": "system", "subtype": "api_retry", "attempt": 2, "max_retries": 5, "error_status": 529},
        session_id="cs-1",
        state=st,
    )
    assert len(retry_evs) == 1
    assert validate_event(retry_evs[0])
    assert retry_evs[0]["type"] == "notice"
    assert retry_evs[0]["kind"] == "api_retry"
    assert retry_evs[0]["tone"] == "warn"
    assert retry_evs[0]["detail"] == "API 重试 2/5 (529)"

    # 2. Register parent Agent tool_use, then receive child tool_use frames
    parent_evs = translate_claude_message(
        {
            "type": "assistant",
            "session_id": "cs-1",
            "message": {
                "id": "m-parent",
                "content": [
                    {
                        "type": "tool_use",
                        "id": "toolu_sub_42",
                        "name": "Agent",
                        "input": {"name": "code-reviewer", "subagent_type": "Explore"},
                    }
                ],
            },
        },
        state=st,
    )
    assert parent_evs[0]["type"] == "subagent_update"

    # Child text delta is still suppressed (isolated from main prose)
    assert translate_claude_message(
        {
            "type": "stream_event",
            "parent_tool_use_id": "toolu_sub_42",
            "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": "internal"}},
        },
        session_id="cs-1",
        state=st,
    ) == []

    # Child content_block_start tool_use surfaces current_tool on subagent_update
    child_start_evs = translate_claude_message(
        {
            "type": "stream_event",
            "parent_tool_use_id": "toolu_sub_42",
            "event": {
                "type": "content_block_start",
                "content_block": {"type": "tool_use", "id": "toolu_child_1", "name": "Grep", "input": {}},
            },
        },
        session_id="cs-1",
        state=st,
    )
    assert len(child_start_evs) == 1
    assert child_start_evs[0]["type"] == "subagent_update"
    assert child_start_evs[0]["tool_id"] == "toolu_sub_42"
    assert child_start_evs[0]["label"] == "code-reviewer"
    assert child_start_evs[0]["state"] == "working"
    assert child_start_evs[0]["current_tool"] == "Grep"

    # Child assistant tool_use includes current_tool_summary
    child_asst_evs = translate_claude_message(
        {
            "type": "assistant",
            "parent_tool_use_id": "toolu_sub_42",
            "message": {
                "id": "m-child",
                "content": [
                    {
                        "type": "tool_use",
                        "id": "toolu_child_2",
                        "name": "Read",
                        "input": {"file_path": "/work/main.py"},
                    }
                ],
            },
        },
        session_id="cs-1",
        state=st,
    )
    assert len(child_asst_evs) == 1
    assert child_asst_evs[0]["current_tool"] == "Read"
    assert child_asst_evs[0]["current_tool_summary"] == "/work/main.py"

    # 3. rate_limit_event: benign status=allowed skipped, rejected/usage_limit emits notice
    assert translate_claude_message(
        {"type": "rate_limit_event", "rate_limit_info": {"status": "allowed"}},
        session_id="cs-1",
        state=st,
    ) == []

    rl_evs = translate_claude_message(
        {
            "type": "rate_limit_event",
            "rate_limit_info": {
                "status": "rejected",
                "resetsAt": "2026-12-06T14:00:00Z",
                "rateLimitType": "five_hour",
            },
        },
        session_id="cs-1",
        state=st,
    )
    assert len(rl_evs) == 1
    assert validate_event(rl_evs[0])
    assert rl_evs[0]["type"] == "notice"
    assert rl_evs[0]["kind"] == "usage_limit"
    assert rl_evs[0]["can_continue"] is True
    assert rl_evs[0]["tone"] == "warn"
    assert rl_evs[0]["reset_at"] == "2026-12-06T14:00:00Z"

    sys_ul_evs = translate_claude_message(
        {
            "type": "system",
            "subtype": "usage_limit",
            "message": "Usage limit reached. Resets at 15:00 UTC.",
        },
        session_id="cs-1",
        state=st,
    )
    assert len(sys_ul_evs) == 1
    assert sys_ul_evs[0]["type"] == "notice"
    assert sys_ul_evs[0]["kind"] == "usage_limit"
    assert sys_ul_evs[0]["can_continue"] is True
    assert sys_ul_evs[0]["tone"] == "warn"
    assert sys_ul_evs[0]["reset_at"] == "15:00 UTC"

    # 4. Stream parity for teammate-message, SendMessage, ExitPlanMode, auto-bg Bash, TaskStop
    tm_evs = translate_claude_message(
        {
            "type": "user",
            "message": {
                "role": "user",
                "content": '<teammate-message teammate_id="peer-1" color="purple" summary="Ready">Done</teammate-message>',
            },
        },
        session_id="cs-1",
        state=st,
    )
    assert len(tm_evs) == 1
    assert tm_evs[0]["type"] == "agent_message"
    assert tm_evs[0]["direction"] == "inbound"
    assert tm_evs[0]["sender_id"] == "peer-1"

    sm_evs = translate_claude_message(
        {
            "type": "assistant",
            "message": {
                "id": "m-sm-s",
                "content": [
                    {
                        "type": "tool_use",
                        "id": "tu-sm-s",
                        "name": "SendMessage",
                        "input": {"recipient": "peer-1", "content": "Proceed"},
                    },
                    {
                        "type": "tool_use",
                        "id": "tu-ep-s",
                        "name": "ExitPlanMode",
                        "input": {"plan": "Step 1"},
                    },
                    {
                        "type": "tool_use",
                        "id": "tu-bg-s",
                        "name": "Bash",
                        "input": {"command": "sleep 60", "description": "Long wait"},
                    },
                ],
            },
        },
        session_id="cs-1",
        state=st,
    )
    assert [e["type"] for e in sm_evs] == ["agent_message", "plan_review", "tool_start"]

    res_evs = translate_claude_message(
        {
            "type": "user",
            "toolUseResult": {"backgroundTaskId": "bg_stream_9"},
            "message": {
                "role": "user",
                "content": [
                    {"type": "tool_result", "tool_use_id": "tu-sm-s", "content": "ok"},
                    {"type": "tool_result", "tool_use_id": "tu-ep-s", "content": "Approved"},
                    {
                        "type": "tool_result",
                        "tool_use_id": "tu-bg-s",
                        "content": "Command running in background with ID: bg_stream_9",
                    },
                ],
            },
        },
        session_id="cs-1",
        state=st,
    )
    assert [e["type"] for e in res_evs] == ["plan_review", "background_task"]
    assert res_evs[0]["status"] == "approved"
    assert res_evs[1]["task_id"] == "bg_stream_9"
    assert res_evs[1]["state"] == "working"

    stop_evs = translate_claude_message(
        {
            "type": "assistant",
            "message": {
                "id": "m-stop-s",
                "content": [{"type": "tool_use", "id": "tu-stop-s", "name": "TaskStop", "input": {"task_id": "bg_stream_9"}}],
            },
        },
        session_id="cs-1",
        state=st,
    )
    assert len(stop_evs) == 1
    assert stop_evs[0]["type"] == "background_task"
    assert stop_evs[0]["task_id"] == "bg_stream_9"
    assert stop_evs[0]["state"] == "stopped"


def test_claude_send_message_full_body_not_truncated_preview() -> None:
    full_body = (
        "Please audit all API handlers across auth, billing, and webhooks.\n"
        + "Detail line with concrete verification requirements. " * 10
    ).strip()
    assert len(full_body) > 500
    preview_50 = full_body[:49] + "…"

    records = [
        {
            "type": "assistant",
            "uuid": "a-sm-full",
            "timestamp": "2026-12-06T11:00:00Z",
            "message": {
                "id": "m-sm-full",
                "content": [
                    {
                        "type": "tool_use",
                        "id": "tu-sm-full",
                        "name": "SendMessage",
                        "input": {
                            "recipient": "worker-1",
                            "content": preview_50,
                            "message": full_body,
                        },
                    },
                ],
            },
        },
        {
            "type": "user",
            "uuid": "u-sm-full-ack",
            "message": {
                "role": "user",
                "content": [{"type": "tool_result", "tool_use_id": "tu-sm-full", "content": "sent"}],
            },
        },
    ]

    adapter = ClaudeTranscriptAdapter()
    events = adapter.parse_records(records, session_id="s-sm-full")
    assert len(events) == 1
    assert validate_event(events[0])
    assert events[0]["type"] == "agent_message"
    assert events[0]["direction"] == "outbound"
    assert events[0]["target"] == "worker-1"
    assert events[0]["text"] == full_body
    assert len(events[0]["text"]) > 500

    # Stream parity for SendMessage full body preference
    st = _ClaudeStreamState()
    stream_evs = translate_claude_message(records[0], session_id="s-sm-full", state=st)
    assert len(stream_evs) == 1
    assert stream_evs[0]["type"] == "agent_message"
    assert stream_evs[0]["text"] == full_body


def test_claude_scheduled_task_fire_and_agents_killed_preserve_multiline_detail() -> None:
    long_prompt = "\n".join(
        [
            "Step 1: Verify all database migrations and schema integrity.",
            "Step 2: Run smoke tests across every public endpoint and inspect latency percentiles.",
            "Step 3: " + ("Check background worker queues and alert thresholds. " * 12).strip(),
        ]
    )
    assert len(long_prompt) > 500
    assert "\n" in long_prompt

    long_kill_detail = "Terminated workers:\n" + "\n".join(
        f"- worker-{i}: exceeded timeout while processing batch shard {i}" for i in range(1, 12)
    )
    assert len(long_kill_detail) > 500

    records = [
        {
            "type": "system",
            "subtype": "scheduled_task_fire",
            "uuid": "sys-sched-long",
            "timestamp": "2026-12-06T11:05:00Z",
            "taskName": "deep-audit",
            "prompt": long_prompt,
        },
        {
            "type": "system",
            "subtype": "agents_killed",
            "uuid": "sys-ak-long",
            "timestamp": "2026-12-06T11:06:00Z",
            "content": long_kill_detail,
        },
    ]

    adapter = ClaudeTranscriptAdapter()
    events = adapter.parse_records(records, session_id="s-sched-long")
    assert len(events) == 2
    assert all(validate_event(ev) for ev in events)
    assert events[0]["kind"] == "scheduled_run"
    assert events[0]["detail"] == long_prompt
    assert "\n" in events[0]["detail"]

    assert events[1]["kind"] == "system"
    assert events[1]["detail"] == long_kill_detail
    assert "\n" in events[1]["detail"]


def test_claude_teammate_protocol_json_messages_and_turn_duration() -> None:
    idle_payload = json.dumps(
        {
            "type": "idle_notification",
            "from": "land-2",
            "timestamp": "2026-12-06T11:10:00Z",
            "idleReason": "available",
            "result": "Completed indexing 42 modules with zero warnings.",
        }
    )
    idle_empty_payload = json.dumps(
        {
            "type": "idle_notification",
            "from": "land-3",
            "idleReason": "available",
        }
    )
    shutdown_req_payload = json.dumps(
        {"type": "shutdown_request", "reason": "All assigned tasks finished"}
    )
    shutdown_resp_payload = json.dumps(
        {"type": "shutdown_response", "approve": True, "content": "Clean exit"}
    )
    plan_req_payload = json.dumps(
        {
            "type": "plan_approval_request",
            "summary": "Refactor storage adapter",
            "planContent": "1. Split reader\n2. Add caching",
        }
    )

    records = [
        {
            "type": "user",
            "uuid": "u-tm-idle",
            "timestamp": "2026-12-06T11:10:01Z",
            "message": {
                "role": "user",
                "content": (
                    f'<teammate-message teammate_id="land-2" color="green">{idle_payload}</teammate-message>\n'
                    f'<teammate-message teammate_id="land-3" color="blue">{idle_empty_payload}</teammate-message>'
                ),
            },
        },
        {
            "type": "user",
            "uuid": "u-tm-proto",
            "timestamp": "2026-12-06T11:10:02Z",
            "message": {
                "role": "user",
                "content": (
                    f'<teammate-message teammate_id="lead-1">{shutdown_req_payload}</teammate-message>\n'
                    f'<teammate-message teammate_id="land-2">{shutdown_resp_payload}</teammate-message>\n'
                    f'<teammate-message teammate_id="planner-1">{plan_req_payload}</teammate-message>'
                ),
            },
        },
        {
            "type": "system",
            "subtype": "turn_duration",
            "uuid": "sys-td-pos",
            "timestamp": "2026-12-06T11:10:30Z",
            "durationMs": 84200,
        },
        {
            "type": "system",
            "subtype": "turn_duration",
            "uuid": "sys-td-zero",
            "durationMs": 0,
        },
    ]

    adapter = ClaudeTranscriptAdapter()
    events = adapter.parse_records(records, session_id="s-proto")
    assert all(validate_event(ev) for ev in events)
    assert [ev["type"] for ev in events] == [
        "agent_message",   # land-2 idle_notification
        "subagent_update", # land-2 state="idle"
        "agent_message",   # land-3 idle_notification fallback
        "subagent_update", # land-3 state="idle"
        "agent_message",   # shutdown_request
        "agent_message",   # shutdown_response
        "agent_message",   # plan_approval_request
        "turn_end",        # durationMs=84200 (zero is skipped)
    ]

    m_idle = events[0]
    assert m_idle["sender_id"] == "land-2"
    assert m_idle["color"] == "green"
    assert m_idle["text"] == "Completed indexing 42 modules with zero warnings."
    assert not m_idle["text"].startswith("{")

    su_idle = events[1]
    assert su_idle["agent_id"] == "land-2"
    assert su_idle["label"] == "land-2"
    assert su_idle["state"] == "idle"
    assert su_idle["color"] == "green"
    assert "Completed indexing" in su_idle["summary"]

    m_idle_empty = events[2]
    assert m_idle_empty["text"] == "已进入空闲状态"
    assert events[3]["state"] == "idle"
    assert events[3]["agent_id"] == "land-3"

    m_sreq = events[4]
    assert "请求关闭" in m_sreq["text"]
    assert "All assigned tasks finished" in m_sreq["text"]
    assert not m_sreq["text"].startswith("{")

    m_sresp = events[5]
    assert "已确认关闭" in m_sresp["text"]
    assert "Clean exit" in m_sresp["text"]
    assert not m_sresp["text"].startswith("{")

    m_plan = events[6]
    assert "Refactor storage adapter" in m_plan["text"]
    assert "1. Split reader" in m_plan["text"]
    assert not m_plan["text"].startswith("{")

    td = events[7]
    assert td["type"] == "turn_end"
    assert td["duration_ms"] == 84200

    # Stream parity for idle_notification
    stream_evs = translate_claude_message(records[0], session_id="s-proto")
    assert [ev["type"] for ev in stream_evs] == [
        "agent_message",
        "subagent_update",
        "agent_message",
        "subagent_update",
    ]
    assert stream_evs[0]["text"] == "Completed indexing 42 modules with zero warnings."
    assert stream_evs[1]["state"] == "idle"
    assert stream_evs[1]["agent_id"] == "land-2"
    assert stream_evs[1]["color"] == "green"


def test_claude_event_text_cap_raised_to_32000() -> None:
    long_report = "R" * 12000
    huge_report = "H" * 40000
    records = [
        {
            "type": "assistant",
            "uuid": "a-sub-cap",
            "message": {
                "id": "m-sub-cap",
                "content": [
                    {
                        "type": "tool_use",
                        "id": "tu-sub-cap",
                        "name": "Agent",
                        "input": {"description": "Long report worker"},
                    }
                ],
            },
        },
        {
            "type": "user",
            "uuid": "u-sub-cap",
            "message": {
                "role": "user",
                "content": [
                    {"type": "tool_result", "tool_use_id": "tu-sub-cap", "content": long_report}
                ],
            },
        },
        {
            "type": "user",
            "uuid": "u-tn-huge",
            "message": {
                "role": "user",
                "content": (
                    "<task-notification>"
                    "<task-id>bg-huge-1</task-id>"
                    "<status>completed</status>"
                    "<summary>Huge log task</summary>"
                    f"<result>{huge_report}</result>"
                    "</task-notification>"
                ),
            },
        },
    ]

    adapter = ClaudeTranscriptAdapter()
    events = adapter.parse_records(records, session_id="s-cap")
    sub_done = [ev for ev in events if ev["type"] == "subagent_update" and ev["state"] == "completed"][0]
    assert len(sub_done["result"]) == 12000

    bg_done = [ev for ev in events if ev["type"] == "background_task"][0]
    assert len(bg_done["output"]) == 32000

    # Stream parity for 32000 cap
    st = _ClaudeStreamState()
    stream_bg = translate_claude_message(
        {
            "type": "system",
            "subtype": "task_notification",
            "task_id": "bg-s-1",
            "status": "completed",
            "output": long_report,
        },
        session_id="s-cap",
        state=st,
    )
    assert len(stream_bg) == 1
    assert len(stream_bg[0]["output"]) == 12000
