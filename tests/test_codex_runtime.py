"""Unit tests for Kore's Codex Native App-Server Runtime and Manager integration."""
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

from kore.chat.events import PROTOCOL_VERSION, validate_event
from kore.chat.runtime.codex_app_server import (
    CodexAppServerClient,
    CodexAppServerSession,
    probe_codex_app_server,
    translate_codex_notification,
)
from kore.chat.runtime.manager import (
    OwnershipConflictError,
    StructuredRuntimeManager,
    StructuredSessionManager,
    _pid_alive,
    detect_capabilities,
)


MOCK_CODEX_APP_SERVER = r'''
import json
import os
import sys
import threading
import time

write_lock = threading.Lock()
pending_client_resps = {}
next_server_req_id = 5000
thread_counter = 0
turn_counter = 0
interrupt_events = {}
initialized_notified = False
threads = {}


def send(obj):
    with write_lock:
        sys.stdout.write(json.dumps(obj, separators=(",", ":")) + "\n")
        sys.stdout.flush()


def notify(method, params):
    send({"jsonrpc": "2.0", "method": method, "params": params})


def server_call(method, params, timeout=10.0):
    global next_server_req_id
    next_server_req_id += 1
    rid = next_server_req_id
    ev = threading.Event()
    box = {}
    pending_client_resps[rid] = (ev, box)
    send({"jsonrpc": "2.0", "id": rid, "method": method, "params": params})
    ev.wait(timeout=timeout)
    pending_client_resps.pop(rid, None)
    return box.get("result")


def run_turn(thread_id, turn_id, text):
    cancel_ev = interrupt_events.setdefault(thread_id, threading.Event())
    cancel_ev.clear()

    notify("turn/started", {"threadId": thread_id, "turn": {"id": turn_id, "status": "inProgress"}})

    if "check_env" in text:
        env_info = {
            "leaked": {k: os.environ.get(k) for k in ("TMUX", "TMUX_PANE", "KORE_SESSION") if k in os.environ},
            "http_proxy": os.environ.get("http_proxy", ""),
            "https_proxy": os.environ.get("https_proxy", ""),
            "initialized": initialized_notified,
        }
        notify("item/agentMessage/delta", {
            "threadId": thread_id,
            "turnId": turn_id,
            "itemId": "msg-env",
            "delta": json.dumps(env_info),
        })
        notify("item/completed", {
            "threadId": thread_id,
            "turnId": turn_id,
            "completedAtMs": 1000,
            "item": {"id": "msg-env", "type": "agentMessage", "text": json.dumps(env_info)},
        })
        notify("turn/completed", {
            "threadId": thread_id,
            "turn": {"id": turn_id, "status": "completed"},
        })
        return

    if "slow_turn" in text:
        notify("item/reasoning/summaryTextDelta", {
            "threadId": thread_id,
            "turnId": turn_id,
            "itemId": "rs-slow",
            "summaryIndex": 0,
            "delta": "working slowly...",
        })
        if cancel_ev.wait(timeout=5.0):
            notify("turn/completed", {
                "threadId": thread_id,
                "turn": {"id": turn_id, "status": "interrupted"},
            })
            return
        notify("turn/completed", {
            "threadId": thread_id,
            "turn": {"id": turn_id, "status": "completed"},
        })
        return

    if "need_cmd_approval" in text:
        notify("item/started", {
            "threadId": thread_id,
            "turnId": turn_id,
            "startedAtMs": 1000,
            "item": {
                "id": "cmd-perm-1",
                "type": "commandExecution",
                "command": "rm -rf /tmp/demo-cache",
                "cwd": "/tmp",
                "commandActions": [],
                "status": "inProgress",
            },
        })
        resp = server_call("item/commandExecution/requestApproval", {
            "threadId": thread_id,
            "turnId": turn_id,
            "itemId": "cmd-perm-1",
            "command": "rm -rf /tmp/demo-cache",
            "cwd": "/tmp",
            "reason": "Clean cache directory",
            "startedAtMs": 1001,
        })
        decision = (resp or {}).get("decision", "decline")
        feedback = (resp or {}).get("feedback", "")
        ok = decision in ("accept", "acceptForSession")
        notify("item/completed", {
            "threadId": thread_id,
            "turnId": turn_id,
            "completedAtMs": 1050,
            "item": {
                "id": "cmd-perm-1",
                "type": "commandExecution",
                "command": "rm -rf /tmp/demo-cache",
                "cwd": "/tmp",
                "commandActions": [],
                "status": "completed" if ok else "declined",
                "exitCode": 0 if ok else 1,
                "durationMs": 49,
                "aggregatedOutput": f"decision={decision};feedback={feedback}",
            },
        })
        notify("item/completed", {
            "threadId": thread_id,
            "turnId": turn_id,
            "completedAtMs": 1060,
            "item": {
                "id": "msg-perm-1",
                "type": "agentMessage",
                "text": f"cmd_approval:{decision}:{feedback}",
            },
        })
        notify("turn/completed", {
            "threadId": thread_id,
            "turn": {"id": turn_id, "status": "completed"},
        })
        return

    if "need_file_approval" in text:
        resp = server_call("item/fileChange/requestApproval", {
            "threadId": thread_id,
            "turnId": turn_id,
            "itemId": "fc-perm-1",
            "reason": "Write outside workspace",
            "grantRoot": "/tmp/extra",
            "startedAtMs": 1002,
        })
        decision = (resp or {}).get("decision", "decline")
        notify("item/completed", {
            "threadId": thread_id,
            "turnId": turn_id,
            "completedAtMs": 1060,
            "item": {
                "id": "msg-fc-perm",
                "type": "agentMessage",
                "text": f"file_approval:{decision}",
            },
        })
        notify("turn/completed", {
            "threadId": thread_id,
            "turn": {"id": turn_id, "status": "completed"},
        })
        return

    if "need_user_input" in text:
        resp = server_call("item/tool/requestUserInput", {
            "threadId": thread_id,
            "turnId": turn_id,
            "itemId": "ui-1",
            "isBlocking": True,
            "questions": [
                {
                    "id": "env_choice",
                    "header": "Target",
                    "question": "Which target environment?",
                    "isOther": True,
                    "isSecret": False,
                    "options": [
                        {"label": "staging", "description": "Staging cluster"},
                        {"label": "prod", "description": "Production cluster"},
                    ],
                }
            ],
        })
        answers = (resp or {}).get("answers") or {}
        notify("item/completed", {
            "threadId": thread_id,
            "turnId": turn_id,
            "completedAtMs": 1080,
            "item": {
                "id": "msg-ui-1",
                "type": "agentMessage",
                "text": f"user_input:{json.dumps(answers, sort_keys=True)}",
            },
        })
        notify("turn/completed", {
            "threadId": thread_id,
            "turn": {"id": turn_id, "status": "completed"},
        })
        return

    if "trigger_rate_limit" in text:
        notify("error", {
            "threadId": thread_id,
            "turnId": turn_id,
            "willRetry": False,
            "error": {
                "message": "HTTP 429 rate limit exceeded, retry after 30s",
                "codexErrorInfo": "usageLimitExceeded",
            },
        })
        notify("turn/completed", {
            "threadId": thread_id,
            "turn": {
                "id": turn_id,
                "status": "failed",
                "error": {
                    "message": "HTTP 429 rate limit exceeded, retry after 30s",
                    "codexErrorInfo": "usageLimitExceeded",
                },
            },
        })
        return

    # Full rich turn exercising streaming deltas, reasoning, tools, diffs, plan, subagent, compaction, usage
    notify("turn/plan/updated", {
        "threadId": thread_id,
        "turnId": turn_id,
        "explanation": "Executing plan",
        "plan": [
            {"step": "Run test suite", "status": "inProgress"},
            {"step": "Update source file", "status": "pending"},
        ],
    })
    notify("item/reasoning/delta", {
        "threadId": thread_id,
        "turnId": turn_id,
        "itemId": "rs-1",
        "delta": "Inspecting workspace ",
    })
    notify("item/reasoning/summaryTextDelta", {
        "threadId": thread_id,
        "turnId": turn_id,
        "itemId": "rs-1",
        "summaryIndex": 0,
        "delta": "and planning edits",
    })
    notify("item/completed", {
        "threadId": thread_id,
        "turnId": turn_id,
        "completedAtMs": 1010,
        "item": {
            "id": "rs-1",
            "type": "reasoning",
            "summary": ["Inspecting workspace and planning edits"],
            "content": [],
        },
    })
    notify("item/started", {
        "threadId": thread_id,
        "turnId": turn_id,
        "startedAtMs": 1015,
        "item": {
            "id": "cmd-1",
            "type": "commandExecution",
            "command": "pytest -q",
            "cwd": "/repo",
            "commandActions": [],
            "status": "inProgress",
        },
    })
    notify("item/completed", {
        "threadId": thread_id,
        "turnId": turn_id,
        "completedAtMs": 1150,
        "item": {
            "id": "cmd-1",
            "type": "commandExecution",
            "command": "pytest -q",
            "cwd": "/repo",
            "commandActions": [],
            "status": "completed",
            "exitCode": 0,
            "durationMs": 135,
            "aggregatedOutput": "4 passed in 0.13s",
        },
    })
    notify("item/started", {
        "threadId": thread_id,
        "turnId": turn_id,
        "startedAtMs": 1160,
        "item": {
            "id": "fc-1",
            "type": "fileChange",
            "status": "inProgress",
            "changes": [{"path": "src/app.py", "kind": {"type": "update"}, "diff": ""}],
        },
    })
    notify("item/completed", {
        "threadId": thread_id,
        "turnId": turn_id,
        "completedAtMs": 1190,
        "item": {
            "id": "fc-1",
            "type": "fileChange",
            "status": "completed",
            "changes": [
                {
                    "path": "src/app.py",
                    "kind": {"type": "update"},
                    "oldText": "x = 1\n",
                    "newText": "x = 2\n",
                },
                {
                    "path": "src/new_helper.py",
                    "kind": {"type": "add"},
                    "diff": "@@ -0,0 +1,1 @@\n+def ok(): return True",
                },
            ],
        },
    })
    notify("item/started", {
        "threadId": thread_id,
        "turnId": turn_id,
        "startedAtMs": 1195,
        "item": {
            "id": "mcp-1",
            "type": "mcpToolCall",
            "server": "docs",
            "tool": "search",
            "arguments": {"q": "jsonrpc"},
            "status": "inProgress",
        },
    })
    notify("item/completed", {
        "threadId": thread_id,
        "turnId": turn_id,
        "completedAtMs": 1200,
        "item": {
            "id": "mcp-1",
            "type": "mcpToolCall",
            "server": "docs",
            "tool": "search",
            "arguments": {"q": "jsonrpc"},
            "status": "completed",
            "durationMs": 5,
            "result": {"text": "found 3 hits"},
        },
    })
    notify("item/started", {
        "threadId": thread_id,
        "turnId": turn_id,
        "startedAtMs": 1205,
        "item": {
            "id": "ws-1",
            "type": "webSearch",
            "query": "python difflib",
        },
    })
    notify("item/completed", {
        "threadId": thread_id,
        "turnId": turn_id,
        "completedAtMs": 1210,
        "item": {
            "id": "ws-1",
            "type": "webSearch",
            "query": "python difflib",
            "results": [{"title": "difflib docs", "url": "https://docs.python.org/3/library/difflib.html"}],
        },
    })
    notify("item/started", {
        "threadId": thread_id,
        "turnId": turn_id,
        "startedAtMs": 1215,
        "item": {
            "id": "collab-1",
            "type": "collabAgentToolCall",
            "tool": "spawnAgent",
            "senderThreadId": thread_id,
            "receiverThreadIds": ["sub-thr-9"],
            "prompt": "Audit edge cases",
            "model": "gpt-5.3-codex",
            "status": "inProgress",
            "agentsStates": {"sub-thr-9": {"status": "running"}},
        },
    })
    notify("item/completed", {
        "threadId": thread_id,
        "turnId": turn_id,
        "completedAtMs": 1230,
        "item": {
            "id": "collab-1",
            "type": "collabAgentToolCall",
            "tool": "spawnAgent",
            "senderThreadId": thread_id,
            "receiverThreadIds": ["sub-thr-9"],
            "prompt": "Audit edge cases",
            "model": "gpt-5.3-codex",
            "status": "completed",
            "agentsStates": {"sub-thr-9": {"status": "completed", "message": "All clean"}},
        },
    })
    notify("item/completed", {
        "threadId": thread_id,
        "turnId": turn_id,
        "completedAtMs": 1235,
        "item": {
            "id": "plan-1",
            "type": "plan",
            "text": "1. Fix bug\n2. Add tests",
        },
    })
    notify("item/completed", {
        "threadId": thread_id,
        "turnId": turn_id,
        "completedAtMs": 1240,
        "item": {
            "id": "cmp-1",
            "type": "contextCompaction",
        },
    })
    notify("item/agentMessage/delta", {
        "threadId": thread_id,
        "turnId": turn_id,
        "itemId": "msg-1",
        "delta": "Hello ",
    })
    notify("agentMessage/delta", {
        "threadId": thread_id,
        "turnId": turn_id,
        "itemId": "msg-1",
        "delta": f"codex:{text}",
    })
    notify("item/completed", {
        "threadId": thread_id,
        "turnId": turn_id,
        "completedAtMs": 1250,
        "item": {
            "id": "msg-1",
            "type": "agentMessage",
            "text": f"Hello codex:{text}",
        },
    })
    notify("thread/tokenUsage/updated", {
        "threadId": thread_id,
        "turnId": turn_id,
        "tokenUsage": {
            "modelContextWindow": 200000,
            "total": {
                "inputTokens": 12000,
                "cachedInputTokens": 4000,
                "outputTokens": 2000,
                "reasoningOutputTokens": 500,
                "totalTokens": 14000,
            },
            "last": {
                "inputTokens": 12000,
                "cachedInputTokens": 4000,
                "outputTokens": 2000,
                "reasoningOutputTokens": 500,
                "totalTokens": 14000,
            },
        },
    })
    notify("turn/completed", {
        "threadId": thread_id,
        "turn": {"id": turn_id, "status": "completed"},
    })


for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)

    # Response from client to server-initiated request
    if "id" in msg and "method" not in msg:
        rid = msg["id"]
        entry = pending_client_resps.get(rid)
        if entry:
            ev, box = entry
            box["result"] = msg.get("result")
            ev.set()
        continue

    method = msg.get("method")
    params = msg.get("params") or {}
    rpc_id = msg.get("id")

    if method == "initialized":
        initialized_notified = True
        continue

    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "result": {
                "userAgent": "codex-mock/0.172.0",
                "codexHome": "/tmp/mock-codex",
                "platformFamily": "unix",
                "platformOs": "linux",
            },
        })
    elif method == "thread/start":
        thread_counter += 1
        tid = f"thr-{thread_counter}"
        model = params.get("model") or "gpt-5.3-codex"
        policy = params.get("approvalPolicy") or "on-request"
        threads[tid] = {"id": tid, "cwd": params.get("cwd", ""), "model": model, "approvalPolicy": policy}
        send({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "result": {
                "thread": {"id": tid},
                "cwd": params.get("cwd", ""),
                "model": model,
                "modelProvider": "openai",
                "approvalPolicy": policy,
                "approvalsReviewer": "user",
                "sandbox": {"type": "workspaceWrite"},
            },
        })
    elif method == "thread/resume":
        tid = params.get("threadId") or "thr-resumed"
        model = params.get("model") or "gpt-5.3-codex"
        policy = params.get("approvalPolicy") or "on-request"
        threads[tid] = {"id": tid, "cwd": params.get("cwd", ""), "resumed": True}
        send({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "result": {
                "thread": {"id": tid},
                "cwd": params.get("cwd", ""),
                "model": model,
                "approvalPolicy": policy,
                "resumed": True,
            },
        })
    elif method == "thread/fork":
        thread_counter += 1
        src = params.get("threadId", "")
        tid = f"{src}-fork-{thread_counter}"
        threads[tid] = {"id": tid, "cwd": params.get("cwd", ""), "forkedFrom": src}
        send({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "result": {
                "thread": {"id": tid},
                "cwd": params.get("cwd", ""),
                "model": params.get("model") or "gpt-5.3-codex",
                "approvalPolicy": params.get("approvalPolicy") or "on-request",
                "forkedFrom": src,
            },
        })
    elif method == "turn/start":
        turn_counter += 1
        tid = params.get("threadId", "")
        turn_id = f"turn-{turn_counter}"
        blocks = params.get("input") or []
        text = " ".join(b.get("text", "") for b in blocks if isinstance(b, dict))
        send({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "result": {"turn": {"id": turn_id, "status": "inProgress"}},
        })
        threading.Thread(target=run_turn, args=(tid, turn_id, text), daemon=True).start()
    elif method == "turn/interrupt":
        tid = params.get("threadId", "")
        ev = interrupt_events.get(tid)
        if ev:
            ev.set()
        send({"jsonrpc": "2.0", "id": rpc_id, "result": {}})
    else:
        if rpc_id is not None:
            send({
                "jsonrpc": "2.0",
                "id": rpc_id,
                "error": {"code": -32601, "message": f"unknown method: {method}"},
            })
'''


@pytest.fixture()
def mock_codex_script(tmp_path: Path) -> Path:
    script = tmp_path / "mock_codex_app_server.py"
    script.write_text(MOCK_CODEX_APP_SERVER, encoding="utf-8")
    return script


# ---------------------------------------------------------------------------
# CodexAppServerSession & Notification Translation Tests
# ---------------------------------------------------------------------------


def test_codex_handshake_streaming_tools_diffs_plan_usage_and_resume(
    tmp_path: Path, mock_codex_script: Path
) -> None:
    events: list[dict] = []
    sess = CodexAppServerSession(
        str(tmp_path),
        command=[sys.executable, str(mock_codex_script)],
        model="gpt-5.3-codex",
        approval_policy="on-request",
        on_event=events.append,
    )
    try:
        started = sess.start()
        assert started["thread_id"] == "thr-1"
        assert started["session_id"] == "thr-1"
        assert sess.pid is not None and sess.pid > 0
        assert sess.alive is True

        res = sess.send("hello world", wait=True, timeout=5.0)
        assert res["status"] == "completed"
        assert all(validate_event(ev) for ev in events)

        ev_types = [ev["type"] for ev in events]
        for expected in (
            "task_list",
            "thinking",
            "tool_start",
            "tool_result",
            "file_change",
            "subagent_update",
            "plan_review",
            "notice",
            "assistant_delta",
            "assistant_message",
            "usage",
            "turn_end",
            "status",
        ):
            assert expected in ev_types, f"missing event type {expected} in {ev_types}"

        # Assistant streaming deltas + final message
        deltas = "".join(e["text"] for e in events if e["type"] == "assistant_delta")
        assert deltas == "Hello codex:hello world"
        asst_msg = next(e for e in events if e["type"] == "assistant_message")
        assert asst_msg["text"] == "Hello codex:hello world"

        # Reasoning deltas + completed reasoning
        thinking_deltas = [e for e in events if e["type"] == "thinking" and e.get("delta") is True]
        assert "".join(e["text"] for e in thinking_deltas) == "Inspecting workspace and planning edits"
        thinking_final = next(e for e in events if e["type"] == "thinking" and e.get("delta") is False)
        assert "Inspecting workspace" in thinking_final["text"]

        # Command execution tool_start + tool_result with exit_code & duration_ms
        cmd_start = next(e for e in events if e["type"] == "tool_start" and e["tool_id"] == "cmd-1")
        assert cmd_start["name"] == "commandExecution"
        assert cmd_start["summary"] == "pytest -q"
        cmd_res = next(e for e in events if e["type"] == "tool_result" and e["tool_id"] == "cmd-1")
        assert cmd_res["exit_code"] == 0
        assert cmd_res["duration_ms"] == 135
        assert cmd_res["is_error"] is False
        assert "4 passed" in cmd_res["output"]

        # File changes with unified diffs (both difflib-built and patch-provided)
        fcs = [e for e in events if e["type"] == "file_change"]
        assert len(fcs) == 2
        fc_edit = next(e for e in fcs if e["path"] == "src/app.py")
        assert fc_edit["kind"] == "edit"
        assert "-x = 1" in fc_edit["diff"] and "+x = 2" in fc_edit["diff"]
        fc_add = next(e for e in fcs if e["path"] == "src/new_helper.py")
        assert fc_add["kind"] == "create"
        assert "+def ok(): return True" in fc_add["diff"]

        # Task list from turn/plan/updated (camelCase inProgress -> in_progress)
        tl = next(e for e in events if e["type"] == "task_list")
        assert tl["explanation"] == "Executing plan"
        assert tl["tasks"] == [
            {"content": "Run test suite", "status": "in_progress"},
            {"content": "Update source file", "status": "pending"},
        ]

        # Plan review from completed plan item
        pr = next(e for e in events if e["type"] == "plan_review")
        assert "1. Fix bug" in pr["plan_text"]

        # Subagent lifecycle
        subs = [e for e in events if e["type"] == "subagent_update" and e["agent_id"] == "sub-thr-9"]
        assert len(subs) == 2
        assert subs[0]["state"] == "working"
        assert subs[1]["state"] == "completed"
        assert subs[1]["result"] == "All clean"

        # Context compaction notice
        assert any(e["type"] == "notice" and e["kind"] == "compaction" for e in events)

        # Token usage + context_pct
        usage = next(e for e in events if e["type"] == "usage")
        assert usage["input_tokens"] == 12000
        assert usage["output_tokens"] == 2000
        assert usage["cache_read_tokens"] == 4000
        assert usage["size"] == 200000
        assert usage["context_pct"] == 7

        # Turn end + idle status
        assert any(e["type"] == "turn_end" and e["stop_reason"] == "completed" for e in events)
        assert any(e["type"] == "status" and e["state"] == "idle" for e in events)
    finally:
        sess.stop()
    assert sess.alive is False

    # Verify thread/resume path when resume_session_id is supplied
    resumed = CodexAppServerSession(
        str(tmp_path),
        command=[sys.executable, str(mock_codex_script)],
        resume_session_id="thr-existing-42",
    )
    try:
        info = resumed.start()
        assert info["thread_id"] == "thr-existing-42"
        assert info["thread_info"].get("resumed") is True
    finally:
        resumed.stop()


def test_codex_command_and_file_approval_roundtrip(
    tmp_path: Path, mock_codex_script: Path
) -> None:
    events: list[dict] = []
    perm_ev = threading.Event()
    last_perm: list[dict] = []

    def on_ev(ev: dict) -> None:
        events.append(ev)
        if ev["type"] == "permission_request":
            last_perm.append(ev)
            perm_ev.set()

    sess = CodexAppServerSession(
        str(tmp_path),
        command=[sys.executable, str(mock_codex_script)],
        on_event=on_ev,
    )
    try:
        sess.start()

        # 1. Command execution approval -> accept
        def accept_worker() -> None:
            assert perm_ev.wait(timeout=5.0)
            req = last_perm[-1]
            assert req["tool_name"] == "commandExecution"
            assert "rm -rf /tmp/demo-cache" in req["description"]
            opt_ids = [o["id"] for o in req["options"]]
            assert opt_ids == ["accept", "acceptForSession", "decline", "cancel"]
            assert sess.respond_permission(req["request_id"], "accept", feedback="looks safe") is True

        t1 = threading.Thread(target=accept_worker, daemon=True)
        t1.start()
        sess.send("need_cmd_approval please", wait=True, timeout=5.0)
        t1.join(timeout=5.0)
        assert any(
            e["type"] == "assistant_message" and e["text"] == "cmd_approval:accept:looks safe"
            for e in events
        )
        assert any(
            e["type"] == "tool_result" and e["tool_id"] == "cmd-perm-1" and e["exit_code"] == 0 and e["is_error"] is False
            for e in events
        )

        # 2. Command execution approval -> decline
        perm_ev.clear()
        events.clear()

        def decline_worker() -> None:
            assert perm_ev.wait(timeout=5.0)
            req = last_perm[-1]
            assert sess.respond_permission(req["request_id"], "decline") is True

        t2 = threading.Thread(target=decline_worker, daemon=True)
        t2.start()
        sess.send("need_cmd_approval deny", wait=True, timeout=5.0)
        t2.join(timeout=5.0)
        assert any(
            e["type"] == "assistant_message" and e["text"].startswith("cmd_approval:decline:")
            for e in events
        )
        assert any(
            e["type"] == "tool_result" and e["tool_id"] == "cmd-perm-1" and e["is_error"] is True
            for e in events
        )

        # 3. File change approval -> acceptForSession
        perm_ev.clear()
        events.clear()

        def session_accept_worker() -> None:
            assert perm_ev.wait(timeout=5.0)
            req = last_perm[-1]
            assert req["tool_name"] == "fileChange"
            assert sess.respond_permission(req["request_id"], "acceptForSession") is True

        t3 = threading.Thread(target=session_accept_worker, daemon=True)
        t3.start()
        sess.send("need_file_approval allow", wait=True, timeout=5.0)
        t3.join(timeout=5.0)
        assert any(
            e["type"] == "assistant_message" and e["text"] == "file_approval:acceptForSession"
            for e in events
        )
    finally:
        sess.stop()


def test_codex_request_user_input_roundtrip(
    tmp_path: Path, mock_codex_script: Path
) -> None:
    events: list[dict] = []
    q_ev = threading.Event()
    questions_seen: list[dict] = []

    def on_ev(ev: dict) -> None:
        events.append(ev)
        if ev["type"] == "question":
            questions_seen.append(ev)
            q_ev.set()

    sess = CodexAppServerSession(
        str(tmp_path),
        command=[sys.executable, str(mock_codex_script)],
        on_event=on_ev,
    )
    try:
        sess.start()

        # 1. Explicit answers dict via respond_user_input
        def answer_worker() -> None:
            assert q_ev.wait(timeout=5.0)
            q = questions_seen[-1]
            assert q["request_id"]
            assert q["answered"] is False
            assert len(q["questions"]) == 1
            assert q["questions"][0]["id"] == "env_choice"
            assert [o["label"] for o in q["questions"][0]["options"]] == ["staging", "prod"]
            assert sess.respond_user_input(q["request_id"], {"env_choice": ["staging"]}) is True

        t1 = threading.Thread(target=answer_worker, daemon=True)
        t1.start()
        sess.send("need_user_input first", wait=True, timeout=5.0)
        t1.join(timeout=5.0)
        msg1 = next(e for e in events if e["type"] == "assistant_message")
        assert json.loads(msg1["text"].split("user_input:", 1)[1]) == {
            "env_choice": {"answers": ["staging"]}
        }

        # 2. Answering via respond_permission(request_id, "prod")
        q_ev.clear()
        events.clear()

        def answer_via_perm() -> None:
            assert q_ev.wait(timeout=5.0)
            q = questions_seen[-1]
            assert sess.respond_permission(q["request_id"], "prod") is True

        t2 = threading.Thread(target=answer_via_perm, daemon=True)
        t2.start()
        sess.send("need_user_input second", wait=True, timeout=5.0)
        t2.join(timeout=5.0)
        msg2 = next(e for e in events if e["type"] == "assistant_message")
        assert json.loads(msg2["text"].split("user_input:", 1)[1]) == {
            "env_choice": {"answers": ["prod"]}
        }
    finally:
        sess.stop()


def test_codex_cancel_turn_interrupts_and_emits_notice(
    tmp_path: Path, mock_codex_script: Path
) -> None:
    events: list[dict] = []
    thinking_seen = threading.Event()

    def on_ev(ev: dict) -> None:
        events.append(ev)
        if ev["type"] == "thinking":
            thinking_seen.set()

    sess = CodexAppServerSession(
        str(tmp_path),
        command=[sys.executable, str(mock_codex_script)],
        on_event=on_ev,
    )
    try:
        sess.start()

        def cancel_worker() -> None:
            assert thinking_seen.wait(timeout=5.0)
            assert sess.cancel() is True

        t = threading.Thread(target=cancel_worker, daemon=True)
        t.start()
        res = sess.send("slow_turn please", wait=True, timeout=5.0)
        t.join(timeout=5.0)

        assert res["status"] == "interrupted"
        assert any(e["type"] == "notice" and e["kind"] == "interrupted" for e in events)
        assert any(e["type"] == "turn_end" and e["stop_reason"] == "interrupted" for e in events)
        assert any(e["type"] == "status" and e["state"] == "idle" for e in events)
    finally:
        sess.stop()


def test_codex_rate_limit_and_error_classification(
    tmp_path: Path, mock_codex_script: Path
) -> None:
    events: list[dict] = []
    sess = CodexAppServerSession(
        str(tmp_path),
        command=[sys.executable, str(mock_codex_script)],
        on_event=events.append,
    )
    try:
        sess.start()
        res = sess.send("trigger_rate_limit", wait=True, timeout=5.0)
        assert res["status"] == "failed"
        limits = [e for e in events if e["type"] == "notice" and e["kind"] == "usage_limit"]
        assert limits
        assert limits[0]["can_continue"] is True
        assert limits[0]["retry_after_s"] == 30
    finally:
        sess.stop()

    # Non-quota error translates to ChatEvent error
    err_evs = translate_codex_notification(
        "turn/failed",
        {"threadId": "t1", "error": {"message": "internal server failure", "code": 500}},
    )
    assert any(e["type"] == "error" and "internal server failure" in e["message"] for e in err_evs)
    assert any(e["type"] == "turn_end" and e["is_error"] is True for e in err_evs)


def test_codex_env_proxy_preservation_and_tmux_strip(
    tmp_path: Path, mock_codex_script: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("TMUX", "/tmp/tmux-0/default,1,0")
    monkeypatch.setenv("TMUX_PANE", "%7")
    monkeypatch.setenv("KORE_SESSION", "parent-kore")
    monkeypatch.delenv("http_proxy", raising=False)
    monkeypatch.delenv("https_proxy", raising=False)
    monkeypatch.setenv("KORE_ORIG_HTTP_PROXY", "http://proxy.internal:8080")
    monkeypatch.setenv("KORE_ORIG_HTTPS_PROXY", "http://proxy.internal:8443")

    events: list[dict] = []
    sess = CodexAppServerSession(
        str(tmp_path),
        command=[sys.executable, str(mock_codex_script)],
        on_event=events.append,
    )
    try:
        sess.start()
        sess.send("check_env", wait=True, timeout=5.0)
        msg = next(e for e in events if e["type"] == "assistant_message")
        info = json.loads(msg["text"])
        assert info["leaked"] == {}
        assert info["http_proxy"] == "http://proxy.internal:8080"
        assert info["https_proxy"] == "http://proxy.internal:8443"
        assert info["initialized"] is True
    finally:
        sess.stop()


# ---------------------------------------------------------------------------
# StructuredSessionManager Integration Tests for provider="codex"
# ---------------------------------------------------------------------------


def test_manager_codex_lifecycle_permission_cancel_and_cleanup(
    tmp_path: Path, mock_codex_script: Path
) -> None:
    rt_dir = tmp_path / "runtime" / "structured"
    mgr = StructuredRuntimeManager(
        str(rt_dir),
        codex_cmd_factory=lambda: [sys.executable, str(mock_codex_script)],
    )
    assert isinstance(mgr, StructuredSessionManager)

    captured: list[dict] = []
    perm_ev = threading.Event()
    thinking_ev = threading.Event()

    def on_ev(ev: dict) -> None:
        captured.append(ev)
        if ev["type"] == "permission_request":
            perm_ev.set()
        elif ev["type"] == "thinking":
            thinking_ev.set()

    unsub = mgr.subscribe("codex-demo", on_ev)
    child_pid: int | None = None
    try:
        meta = mgr.create_session("codex-demo", "codex", str(tmp_path), role="coder")
        assert meta["provider"] == "codex"
        assert meta["runtime"] == "structured"
        assert meta["provider_session_id"] == "thr-1"
        assert meta["state"] == "idle"
        child_pid = meta.get("child_pid")
        assert isinstance(child_pid, int) and child_pid > 0
        assert _pid_alive(child_pid) is True

        # 1. Normal synchronous turn
        res = mgr.send_prompt("codex-demo", "build feature", wait=True, timeout=5.0)
        assert res["ok"] is True
        assert mgr.get_session("codex-demo")["state"] == "idle"
        hist = mgr.get_history("codex-demo", after_seq=0, limit=200)
        assert hist["provider"] == "codex"
        assert hist["context_pct"] == 7
        assert all(ev["v"] == PROTOCOL_VERSION for ev in hist["events"])
        assert any(ev["type"] == "assistant_message" and "build feature" in ev["text"] for ev in hist["events"])

        # 2. Approval roundtrip through manager
        perm_ev.clear()
        mgr.send_prompt("codex-demo", "need_cmd_approval via manager", wait=False)
        assert perm_ev.wait(timeout=5.0)
        assert mgr.get_session("codex-demo")["state"] == "waiting"
        perm_req = next(e for e in reversed(captured) if e["type"] == "permission_request")
        resp = mgr.respond_permission("codex-demo", perm_req["request_id"], "accept")
        assert resp["ok"] is True
        assert mgr.wait_idle("codex-demo", timeout=5.0) is True
        assert mgr.get_session("codex-demo")["state"] == "idle"

        # 3. Cancel turn through manager
        thinking_ev.clear()
        mgr.send_prompt("codex-demo", "slow_turn cancel me", wait=False)
        assert thinking_ev.wait(timeout=5.0)
        cancel_res = mgr.cancel_turn("codex-demo")
        assert cancel_res["ok"] is True
        assert mgr.wait_idle("codex-demo", timeout=5.0) is True
        assert any(e["type"] == "notice" and e["kind"] == "interrupted" for e in captured)

        # 4. Stop session -> child_pid terminated cleanly & state persisted as ended
        stop_res = mgr.stop_session("codex-demo", remove=False)
        assert stop_res["ok"] is True
        assert stop_res["state"] == "ended"
        assert stop_res["removed"] is False
        time.sleep(0.1)
        assert _pid_alive(child_pid) is False

        disk_meta = json.loads((rt_dir / "codex-demo.meta.json").read_text(encoding="utf-8"))
        assert disk_meta["state"] == "ended"
        assert disk_meta["child_pid"] is None

        # 5. Remove session -> runtime files deleted cleanly
        rm_res = mgr.stop_session("codex-demo", remove=True)
        assert rm_res["ok"] is True
        assert rm_res["removed"] is True
        assert not (rt_dir / "codex-demo.meta.json").exists()
        assert not (rt_dir / "codex-demo.events.jsonl").exists()
        assert mgr.list_sessions(include_ended=True) == []
    finally:
        unsub()
        mgr.close_all()


def test_manager_codex_handoff_and_detect_capabilities(
    tmp_path: Path, mock_codex_script: Path
) -> None:
    rt_dir = tmp_path / "runtime" / "structured"
    mgr = StructuredSessionManager(
        str(rt_dir),
        codex_cmd_factory=lambda: [sys.executable, str(mock_codex_script)],
    )
    try:
        m1 = mgr.handoff_from_terminal("cdx-1", "codex", str(tmp_path), "thr-shared-77", mode="resume")
        assert m1["provider_session_id"] == "thr-shared-77"

        with pytest.raises(OwnershipConflictError):
            mgr.handoff_from_terminal("cdx-dup", "codex", str(tmp_path), "thr-shared-77", mode="resume")

        to_term = mgr.handoff_to_terminal_cmd("cdx-1", mode="resume")
        assert to_term["ok"] is True
        assert to_term["command"] == ["codex", "resume", "thr-shared-77"]
        assert to_term["shell_command"] == "codex resume thr-shared-77"
        assert to_term["released_lock"] is True
    finally:
        mgr.close_all()

    # Capability detection reports codex structured availability cleanly
    caps_missing = detect_capabilities(
        agy_bin="nonexistent-agy-xyz",
        claude_bin="nonexistent-claude-xyz",
        codex_bin="nonexistent-codex-xyz",
    )
    assert caps_missing["codex"]["available"] is False
    assert caps_missing["codex"]["structured"] is False
    assert caps_missing["codex"]["protocol"] == "app-server"

    caps_present = mgr.detect_capabilities(codex_bin=sys.executable)
    assert caps_present["codex"]["available"] is True
    assert caps_present["codex"]["structured"] is True
    assert caps_present["codex"]["protocol"] == "app-server"

    probe_missing = probe_codex_app_server(binary="nonexistent-codex-xyz")
    assert probe_missing["available"] is False
    assert "not found" in probe_missing["error"]
