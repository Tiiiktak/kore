"""Unit tests for Kore's Structured Agent Runtime (ACP v1 + Claude stream-json + Manager)."""
from __future__ import annotations

import json
import os
import shutil
import sys
import threading
import time
from pathlib import Path

import pytest

SRC_DIR = str(Path(__file__).resolve().parent.parent / "src")
if SRC_DIR not in sys.path:
    sys.path.insert(0, SRC_DIR)

from kore.chat.events import PROTOCOL_VERSION, validate_event
from kore.chat.runtime import (
    AcpClient,
    AcpSession,
    ClaudeStreamSession,
    OwnershipConflictError,
    StructuredSessionManager,
    default_runtime_dir,
    probe_agy_acp,
)


MOCK_ACP_SERVER = r'''
import json
import sys
import threading
import time

write_lock = threading.Lock()
cancel_events = {}
pending_client_resps = {}
next_server_req_id = 1000
sessions = {}
seq_counter = 0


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


def handle_prompt(rpc_id, params):
    sid = params.get("sessionId", "")
    blocks = params.get("prompt") or []
    text = " ".join(b.get("text", "") for b in blocks if isinstance(b, dict))
    cancel_ev = cancel_events.setdefault(sid, threading.Event())
    cancel_ev.clear()

    if "slow_turn" in text:
        notify("session/update", {
            "sessionId": sid,
            "update": {"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "waiting..."}},
        })
        if cancel_ev.wait(timeout=5.0):
            send({"jsonrpc": "2.0", "id": rpc_id, "result": {"stopReason": "cancelled"}})
            return
        send({"jsonrpc": "2.0", "id": rpc_id, "result": {"stopReason": "end_turn"}})
        return

    if "need_permission" in text:
        notify("session/update", {
            "sessionId": sid,
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "tc-perm-1",
                "title": "Run shell command",
                "kind": "execute",
                "status": "pending",
                "rawInput": {"command": "echo hi"},
            },
        })
        resp = server_call("session/request_permission", {
            "sessionId": sid,
            "toolCall": {
                "toolCallId": "tc-perm-1",
                "title": "Run shell command",
                "kind": "execute",
                "rawInput": {"command": "echo hi"},
            },
            "options": [
                {"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"},
                {"optionId": "reject_once", "name": "Reject", "kind": "reject_once"},
            ],
        })
        outcome = (resp or {}).get("outcome") or {}
        chosen = outcome.get("optionId") or outcome.get("outcome") or "unknown"
        status = "completed" if chosen == "allow_once" else "failed"
        notify("session/update", {
            "sessionId": sid,
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tc-perm-1",
                "title": "Run shell command",
                "status": status,
                "rawOutput": f"decision={chosen}",
            },
        })
        notify("session/update", {
            "sessionId": sid,
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": f"permission outcome: {chosen}"},
            },
        })
        send({"jsonrpc": "2.0", "id": rpc_id, "result": {"stopReason": "end_turn"}})
        return

    notify("session/update", {
        "sessionId": sid,
        "update": {"sessionUpdate": "plan", "entries": [{"content": "Inspect code", "status": "in_progress"}]},
    })
    notify("session/update", {
        "sessionId": sid,
        "update": {"sessionUpdate": "current_mode_update", "currentModeId": "auto"},
    })
    notify("session/update", {
        "sessionId": sid,
        "update": {"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "thinking step"}},
    })
    notify("session/update", {
        "sessionId": sid,
        "update": {
            "sessionUpdate": "tool_call",
            "toolCallId": "tc-1",
            "title": "Edit app.py",
            "kind": "edit",
            "status": "pending",
            "rawInput": {"path": "src/app.py"},
        },
    })
    notify("session/update", {
        "sessionId": sid,
        "update": {
            "sessionUpdate": "tool_call_update",
            "toolCallId": "tc-1",
            "title": "Edit app.py",
            "status": "in_progress",
        },
    })
    notify("session/update", {
        "sessionId": sid,
        "update": {
            "sessionUpdate": "tool_call_update",
            "toolCallId": "tc-1",
            "title": "Edit app.py",
            "status": "completed",
            "content": [{"type": "diff", "path": "src/app.py", "oldText": "a", "newText": "b"}],
            "rawOutput": "updated src/app.py",
        },
    })
    notify("session/update", {
        "sessionId": sid,
        "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Hello "}},
    })
    notify("session/update", {
        "sessionId": sid,
        "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"echo:{text}"}},
    })
    notify("session/update", {
        "sessionId": sid,
        "update": {
            "sessionUpdate": "usage_update",
            "used": 120,
            "size": 100000,
            "usage": {"inputTokens": 80, "outputTokens": 40, "totalTokens": 120},
            "cost": {"amount": 0.002, "currency": "USD"},
        },
    })
    send({"jsonrpc": "2.0", "id": rpc_id, "result": {"stopReason": "end_turn"}})


for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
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

    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "result": {
                "protocolVersion": 1,
                "agentInfo": {"name": "mock-agy", "version": "1.5.24-mock"},
                "agentCapabilities": {
                    "loadSession": True,
                    "promptCapabilities": {"image": True},
                    "sessionCapabilities": {
                        "resume": True,
                        "close": True,
                        "load": True,
                        "list": True,
                        "fork": True,
                        "additionalDirectories": True,
                    },
                },
                "authMethods": [],
            },
        })
    elif method == "session/new":
        seq_counter += 1
        sid = f"acp-sess-{seq_counter}"
        sessions[sid] = {"sessionId": sid, "cwd": params.get("cwd", "")}
        send({"jsonrpc": "2.0", "id": rpc_id, "result": {"sessionId": sid}})
    elif method == "session/resume":
        sid = params.get("sessionId") or "acp-resumed-1"
        sessions[sid] = {"sessionId": sid, "cwd": params.get("cwd", "")}
        send({"jsonrpc": "2.0", "id": rpc_id, "result": {"sessionId": sid, "resumed": True}})
    elif method == "session/load":
        sid = params.get("sessionId") or "acp-loaded-1"
        sessions[sid] = {"sessionId": sid, "cwd": params.get("cwd", "")}
        notify("session/update", {
            "sessionId": sid,
            "update": {"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "prior prompt"}},
        })
        send({"jsonrpc": "2.0", "id": rpc_id, "result": {"sessionId": sid, "loaded": True}})
    elif method == "session/fork":
        seq_counter += 1
        src = params.get("sessionId", "")
        sid = f"{src}-fork-{seq_counter}"
        sessions[sid] = {"sessionId": sid, "cwd": params.get("cwd", ""), "forkedFrom": src}
        send({"jsonrpc": "2.0", "id": rpc_id, "result": {"sessionId": sid, "forkedFrom": src}})
    elif method == "session/list":
        send({"jsonrpc": "2.0", "id": rpc_id, "result": {"sessions": list(sessions.values())}})
    elif method == "session/close":
        sessions.pop(params.get("sessionId", ""), None)
        send({"jsonrpc": "2.0", "id": rpc_id, "result": {"closed": True}})
    elif method == "session/cancel":
        sid = params.get("sessionId", "")
        ev = cancel_events.get(sid)
        if ev:
            ev.set()
    elif method == "session/prompt":
        threading.Thread(target=handle_prompt, args=(rpc_id, params), daemon=True).start()
'''


MOCK_CLAUDE_SERVER = r'''
import json
import signal
import sys
import threading
import time

write_lock = threading.Lock()
cancel_flag = threading.Event()
pending_perm = {}
args = sys.argv[1:]
resume_id = ""
fork_mode = False
for i, a in enumerate(args):
    if a == "--resume" and i + 1 < len(args):
        resume_id = args[i + 1]
    if a == "--fork-session":
        fork_mode = True

if resume_id and fork_mode:
    session_id = f"{resume_id}-forked"
elif resume_id:
    session_id = resume_id
else:
    session_id = "claude-sess-001"


def emit(obj):
    with write_lock:
        sys.stdout.write(json.dumps(obj, separators=(",", ":")) + "\n")
        sys.stdout.flush()


def on_sigint(signum, frame):
    cancel_flag.set()


signal.signal(signal.SIGINT, on_sigint)

emit({
    "type": "system",
    "subtype": "init",
    "session_id": session_id,
    "model": "claude-mock-4",
    "tools": ["Read", "Edit", "Bash"],
    "permissionMode": "default",
})

turn_num = 0


def run_turn(text):
    global turn_num
    turn_num += 1
    cancel_flag.clear()

    if "slow_claude" in text:
        emit({
            "type": "stream_event",
            "session_id": session_id,
            "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "working..."}},
        })
        cancel_flag.wait(timeout=5.0)
        return

    if "need_perm" in text:
        ev = threading.Event()
        box = {}
        pending_perm["creq-1"] = (ev, box)
        emit({
            "type": "control_request",
            "session_id": session_id,
            "request_id": "creq-1",
            "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "ls"}},
        })
        ev.wait(timeout=5.0)
        pending_perm.pop("creq-1", None)
        behavior = ((box.get("response") or {}).get("response") or {}).get("behavior", "deny")
        emit({
            "type": "assistant",
            "session_id": session_id,
            "message": {"id": f"msg-{turn_num}", "content": [{"type": "text", "text": f"perm:{behavior}"}]},
        })
        emit({
            "type": "result",
            "subtype": "success",
            "session_id": session_id,
            "is_error": False,
            "result": f"perm:{behavior}",
            "total_cost_usd": 0.001,
            "usage": {"input_tokens": 10, "output_tokens": 5},
        })
        return

    emit({
        "type": "stream_event",
        "session_id": session_id,
        "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "pondering"}},
    })
    emit({
        "type": "stream_event",
        "session_id": session_id,
        "event": {"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": f"delta-{turn_num}:"}},
    })
    emit({
        "type": "assistant",
        "session_id": session_id,
        "message": {
            "id": f"msg-{turn_num}",
            "content": [
                {"type": "thinking", "thinking": "full thought"},
                {"type": "tool_use", "id": f"tu-{turn_num}", "name": "Edit", "input": {"file_path": "src/demo.py"}},
                {"type": "text", "text": f"reply-{turn_num}:{text}"},
            ],
            "usage": {"input_tokens": 40, "output_tokens": 20},
        },
    })
    emit({
        "type": "user",
        "session_id": session_id,
        "message": {
            "role": "user",
            "content": [{"type": "tool_result", "tool_use_id": f"tu-{turn_num}", "content": "edit ok", "is_error": False}],
        },
    })
    emit({
        "type": "result",
        "subtype": "success",
        "session_id": session_id,
        "is_error": False,
        "result": f"reply-{turn_num}:{text}",
        "total_cost_usd": 0.003,
        "duration_ms": 42,
        "num_turns": 1,
        "usage": {"input_tokens": 40, "output_tokens": 20},
    })


for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    if msg.get("type") == "control_response":
        resp = msg.get("response") or {}
        rid = resp.get("request_id")
        entry = pending_perm.get(rid)
        if entry:
            ev, box = entry
            box["response"] = resp
            ev.set()
        continue
    if msg.get("type") == "user":
        content = (msg.get("message") or {}).get("content", "")
        text = content if isinstance(content, str) else json.dumps(content)
        threading.Thread(target=run_turn, args=(text,), daemon=True).start()
'''


@pytest.fixture()
def mock_acp_script(tmp_path: Path) -> Path:
    script = tmp_path / "mock_acp.py"
    script.write_text(MOCK_ACP_SERVER, encoding="utf-8")
    return script


@pytest.fixture()
def mock_claude_script(tmp_path: Path) -> Path:
    script = tmp_path / "mock_claude.py"
    script.write_text(MOCK_CLAUDE_SERVER, encoding="utf-8")
    return script


# ---------------------------------------------------------------------------
# ACP Client & Session Tests
# ---------------------------------------------------------------------------


def test_acp_handshake_streaming_resume_fork(tmp_path: Path, mock_acp_script: Path) -> None:
    events: list[dict] = []
    client = AcpClient([sys.executable, str(mock_acp_script)], cwd=str(tmp_path), on_event=events.append)
    try:
        init = client.initialize(timeout=5.0)
        assert init["protocolVersion"] == 1
        assert init["agentInfo"]["name"] == "mock-agy"
        assert client.capabilities["loadSession"] is True
        assert client.capabilities["sessionCapabilities"]["fork"] is True

        created = client.session_new(str(tmp_path), additional_dirs=[str(tmp_path)])
        sid = created["sessionId"]
        assert sid.startswith("acp-sess-")

        prompt_res = client.session_prompt(sid, "hello world", timeout=5.0)
        assert prompt_res["stopReason"] == "end_turn"

        # Verify all expected normalized ChatEvent types arrived and validate cleanly.
        assert all(validate_event(e) for e in events)
        types = [e["type"] for e in events]
        assert "status" in types
        assert "thinking" in types
        assert "tool_start" in types
        assert "tool_result" in types
        assert "file_change" in types
        assert "assistant_delta" in types
        assert "usage" in types

        deltas = "".join(e["text"] for e in events if e["type"] == "assistant_delta")
        assert deltas == "Hello echo:hello world"

        thinking_ev = next(e for e in events if e["type"] == "thinking")
        assert thinking_ev["delta"] is True
        assert thinking_ev["text"] == "thinking step"

        usage_ev = next(e for e in events if e["type"] == "usage")
        assert usage_ev["input_tokens"] == 80
        assert usage_ev["output_tokens"] == 40
        assert usage_ev["cost_usd"] == 0.002

        # session/resume, session/fork, session/load, session/list
        resumed = client.session_resume(sid, str(tmp_path))
        assert resumed["sessionId"] == sid

        forked = client.session_fork(sid, str(tmp_path))
        assert forked["sessionId"] != sid
        assert forked["forkedFrom"] == sid

        loaded = client.session_load(sid, str(tmp_path))
        assert loaded["loaded"] is True
        assert any(e["type"] == "user_message" and e["text"] == "prior prompt" for e in events)

        listed = client.session_list(str(tmp_path))
        assert len(listed["sessions"]) >= 2

        client.session_close(sid)
    finally:
        client.close()
    assert not client.alive


def test_acp_permission_approve_and_deny(tmp_path: Path, mock_acp_script: Path) -> None:
    perm_seen = threading.Event()
    last_perm: list[dict] = []
    events: list[dict] = []

    def on_ev(ev: dict) -> None:
        events.append(ev)
        if ev["type"] == "permission_request":
            last_perm.append(ev)
            perm_seen.set()

    session = AcpSession(str(tmp_path), command=[sys.executable, str(mock_acp_script)], on_event=on_ev)
    try:
        session.start()

        # 1. Approve flow
        def approve_worker() -> None:
            assert perm_seen.wait(timeout=5.0)
            req_id = last_perm[-1]["request_id"]
            assert session.respond_permission(req_id, "approve") is True

        t1 = threading.Thread(target=approve_worker, daemon=True)
        t1.start()
        res1 = session.prompt("need_permission approve", timeout=5.0)
        t1.join(timeout=5.0)
        assert res1["stopReason"] == "end_turn"
        assert any(
            e["type"] == "assistant_delta" and "allow_once" in e["text"]
            for e in events
        )

        # 2. Deny flow
        perm_seen.clear()
        events.clear()

        def deny_worker() -> None:
            assert perm_seen.wait(timeout=5.0)
            req_id = last_perm[-1]["request_id"]
            assert session.respond_permission(req_id, "deny") is True

        t2 = threading.Thread(target=deny_worker, daemon=True)
        t2.start()
        res2 = session.prompt("need_permission deny", timeout=5.0)
        t2.join(timeout=5.0)
        assert res2["stopReason"] == "end_turn"
        assert any(
            e["type"] == "assistant_delta" and "reject_once" in e["text"]
            for e in events
        )
        assert any(e["type"] == "tool_result" and e["is_error"] is True for e in events)
    finally:
        session.close()


def test_acp_cancel_turn(tmp_path: Path, mock_acp_script: Path) -> None:
    thought_seen = threading.Event()
    events: list[dict] = []

    def on_ev(ev: dict) -> None:
        events.append(ev)
        if ev["type"] == "thinking":
            thought_seen.set()

    session = AcpSession(str(tmp_path), command=[sys.executable, str(mock_acp_script)], on_event=on_ev)
    try:
        session.start()

        def cancel_worker() -> None:
            assert thought_seen.wait(timeout=5.0)
            session.cancel()

        t = threading.Thread(target=cancel_worker, daemon=True)
        t.start()
        res = session.prompt("slow_turn please", timeout=5.0)
        t.join(timeout=5.0)
        assert res["stopReason"] == "cancelled"
        assert any(e["type"] == "turn_end" and e["stop_reason"] == "cancelled" for e in events)
    finally:
        session.close()


# ---------------------------------------------------------------------------
# Claude stream-json Tests
# ---------------------------------------------------------------------------


def test_claude_stream_multiturn_tools_usage_and_permission(
    tmp_path: Path, mock_claude_script: Path
) -> None:
    events: list[dict] = []
    perm_seen = threading.Event()
    perm_req: list[dict] = []

    def on_ev(ev: dict) -> None:
        events.append(ev)
        if ev["type"] == "permission_request":
            perm_req.append(ev)
            perm_seen.set()

    sess = ClaudeStreamSession(
        str(tmp_path),
        command=[sys.executable, str(mock_claude_script)],
        on_event=on_ev,
    )
    try:
        sess.start()
        r1 = sess.send_prompt("first question", wait=True, timeout=5.0)
        assert r1["result"] == "reply-1:first question"
        assert sess.provider_session_id == "claude-sess-001"
        assert sess.model == "claude-mock-4"

        r2 = sess.send_prompt("second question", wait=True, timeout=5.0)
        assert r2["result"] == "reply-2:second question"

        assert all(validate_event(e) for e in events)
        ev_types = {e["type"] for e in events}
        assert {"status", "thinking", "assistant_delta", "assistant_message", "tool_start", "file_change", "tool_result", "usage", "turn_end"} <= ev_types

        # Permission control_request roundtrip
        def allow_worker() -> None:
            assert perm_seen.wait(timeout=5.0)
            assert sess.respond_permission(perm_req[-1]["request_id"], "allow") is True

        t = threading.Thread(target=allow_worker, daemon=True)
        t.start()
        r3 = sess.send_prompt("need_perm check", wait=True, timeout=5.0)
        t.join(timeout=5.0)
        assert r3["result"] == "perm:allow"
    finally:
        sess.close()
    assert not sess.alive


def test_claude_stream_cancel(tmp_path: Path, mock_claude_script: Path) -> None:
    events: list[dict] = []
    thinking_seen = threading.Event()

    def on_ev(ev: dict) -> None:
        events.append(ev)
        if ev["type"] == "thinking":
            thinking_seen.set()

    sess = ClaudeStreamSession(
        str(tmp_path),
        command=[sys.executable, str(mock_claude_script)],
        on_event=on_ev,
    )
    try:
        sess.start()
        sess.send_prompt("slow_claude task", wait=False)
        assert thinking_seen.wait(timeout=5.0)
        assert sess.cancel() is True
        assert any(
            e["type"] == "status" and e["state"] == "idle" and e["detail"] == "cancelled"
            for e in events
        )
    finally:
        sess.close()


# ---------------------------------------------------------------------------
# StructuredSessionManager Tests
# ---------------------------------------------------------------------------


def test_manager_persistence_reload_and_subscription_fanout(
    tmp_path: Path, mock_acp_script: Path
) -> None:
    rt_dir = tmp_path / "runtime" / "structured"
    mgr = StructuredSessionManager(
        str(rt_dir),
        acp_cmd_factory=lambda: [sys.executable, str(mock_acp_script)],
    )
    sub1_events: list[dict] = []
    sub2_events: list[dict] = []
    unsub1 = mgr.subscribe("demo-acp", sub1_events.append)
    unsub2 = mgr.subscribe("demo-acp", sub2_events.append)
    try:
        meta = mgr.create_session("demo-acp", "agy", str(tmp_path), role="coder")
        assert meta["provider"] == "antigravity"
        assert meta["runtime"] == "structured"
        assert meta["provider_session_id"].startswith("acp-sess-")

        res = mgr.send_prompt("demo-acp", "build feature", wait=True, timeout=5.0)
        assert res["ok"] is True
        assert len(sub1_events) > 0
        assert len(sub1_events) == len(sub2_events)

        # Unsubscribe sub2 and verify only sub1 gets further events.
        unsub2()
        count2_before = len(sub2_events)
        mgr.send_prompt("demo-acp", "second turn", wait=True, timeout=5.0)
        assert len(sub1_events) > count2_before
        assert len(sub2_events) == count2_before

        # Verify files written strictly inside rt_dir.
        assert (rt_dir / "demo-acp.meta.json").is_file()
        assert (rt_dir / "demo-acp.events.jsonl").is_file()
        mgr.stop_session("demo-acp")
    finally:
        unsub1()
        mgr.close_all()

    # Reload via a brand-new manager instance (simulating server restart / reload).
    mgr2 = StructuredSessionManager(str(rt_dir))
    sessions = mgr2.list_sessions()
    assert len(sessions) == 1
    assert sessions[0]["name"] == "demo-acp"
    assert sessions[0]["state"] == "ended"

    hist = mgr2.get_history("demo-acp", after_seq=0, limit=200)
    assert hist["session"] == "demo-acp"
    assert len(hist["events"]) >= 5
    assert all(ev["v"] == PROTOCOL_VERSION for ev in hist["events"])
    assert any(ev["type"] == "user_message" and ev["text"] == "build feature" for ev in hist["events"])

    # Incremental pagination via after_seq
    mid_seq = hist["events"][2]["seq"]
    tail = mgr2.get_history("demo-acp", after_seq=mid_seq, limit=200)
    assert all(ev["seq"] > mid_seq for ev in tail["events"])


def test_manager_exclusive_handoff_and_terminal_cmd(
    tmp_path: Path, mock_acp_script: Path, mock_claude_script: Path
) -> None:
    rt_dir = tmp_path / "runtime" / "structured"

    def claude_factory(resume_id: str = "", fork_session: bool = False):
        cmd = [sys.executable, str(mock_claude_script)]
        if resume_id:
            cmd.extend(["--resume", resume_id])
            if fork_session:
                cmd.append("--fork-session")
        return cmd

    mgr = StructuredSessionManager(
        str(rt_dir),
        acp_cmd_factory=lambda: [sys.executable, str(mock_acp_script)],
        claude_cmd_factory=claude_factory,
    )
    try:
        # 1. Handoff from terminal (resume) acquires exclusive lock.
        m1 = mgr.handoff_from_terminal(
            "agy-owner",
            "agy",
            str(tmp_path),
            "conv-shared-42",
            mode="resume",
        )
        assert m1["provider_session_id"] == "conv-shared-42"
        assert m1["owner_lock"]["provider_session_id"] == "conv-shared-42"

        # 2. Second concurrent resume on the same conversation MUST fail.
        with pytest.raises(OwnershipConflictError):
            mgr.handoff_from_terminal(
                "agy-duplicate",
                "agy",
                str(tmp_path),
                "conv-shared-42",
                mode="resume",
            )

        # 3. Forking from the same conversation succeeds without conflict.
        forked = mgr.handoff_from_terminal(
            "agy-fork",
            "agy",
            str(tmp_path),
            "conv-shared-42",
            mode="fork",
        )
        assert forked["provider_session_id"] != "conv-shared-42"

        # 4. Handoff back to terminal closes session, releases lock, returns exact CLI command.
        to_term = mgr.handoff_to_terminal_cmd("agy-owner", mode="resume")
        assert to_term["ok"] is True
        assert to_term["command"] == ["agy", "--resume", "conv-shared-42"]
        assert to_term["shell_command"] == "agy --resume conv-shared-42"
        assert to_term["released_lock"] is True

        # 5. Now that lock was released, another structured session can cleanly resume it.
        m2 = mgr.handoff_from_terminal(
            "agy-reacquired",
            "agy",
            str(tmp_path),
            "conv-shared-42",
            mode="resume",
        )
        assert m2["provider_session_id"] == "conv-shared-42"

        # 6. Claude handoff to terminal (resume & fork commands).
        mgr.handoff_from_terminal(
            "claude-owner",
            "claude",
            str(tmp_path),
            "claude-conv-99",
            mode="resume",
        )
        # Wait briefly for init frame
        time.sleep(0.15)
        c_term_fork = mgr.handoff_to_terminal_cmd("claude-owner", mode="fork")
        assert c_term_fork["command"] == ["claude", "--resume", "claude-conv-99", "--fork-session"]

        mgr.handoff_from_terminal(
            "claude-owner-2",
            "claude",
            str(tmp_path),
            "claude-conv-99",
            mode="resume",
        )
        c_term_resume = mgr.handoff_to_terminal_cmd("claude-owner-2", mode="resume")
        assert c_term_resume["command"] == ["claude", "--resume", "claude-conv-99"]
    finally:
        mgr.close_all()


def test_manager_permission_and_cancel_roundtrip(
    tmp_path: Path, mock_acp_script: Path
) -> None:
    rt_dir = tmp_path / "runtime" / "structured"
    mgr = StructuredSessionManager(
        str(rt_dir),
        acp_cmd_factory=lambda: [sys.executable, str(mock_acp_script)],
    )
    perm_ev = threading.Event()
    thinking_ev = threading.Event()
    captured: list[dict] = []

    def on_ev(ev: dict) -> None:
        captured.append(ev)
        if ev["type"] == "permission_request":
            perm_ev.set()
        elif ev["type"] == "thinking":
            thinking_ev.set()

    unsub = mgr.subscribe("perm-demo", on_ev)
    try:
        mgr.create_session("perm-demo", "antigravity", str(tmp_path))

        # Async send_prompt -> permission_request -> waiting -> respond_permission -> idle
        mgr.send_prompt("perm-demo", "need_permission please", wait=False)
        assert perm_ev.wait(timeout=5.0)
        assert mgr.get_session("perm-demo")["state"] == "waiting"
        req = next(e for e in captured if e["type"] == "permission_request")
        resp = mgr.respond_permission("perm-demo", req["request_id"], "approve")
        assert resp["ok"] is True
        assert mgr.wait_idle("perm-demo", timeout=5.0) is True
        assert mgr.get_session("perm-demo")["state"] == "idle"
        assert any(
            e["type"] == "assistant_delta" and "allow_once" in e["text"]
            for e in captured
        )

        # Cancel an in-flight slow turn
        thinking_ev.clear()
        mgr.send_prompt("perm-demo", "slow_turn please", wait=False)
        assert thinking_ev.wait(timeout=5.0)
        cancel_res = mgr.cancel_turn("perm-demo")
        assert cancel_res["ok"] is True
        assert mgr.wait_idle("perm-demo", timeout=5.0) is True
    finally:
        unsub()
        mgr.close_all()


def test_default_runtime_dir_honors_env(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    custom = tmp_path / "local-kore"
    monkeypatch.setenv("KORE_RUNTIME_DIR", str(custom))
    assert default_runtime_dir() == str(custom / "structured")


# ---------------------------------------------------------------------------
# Live & Negative ACP Probe Tests
# ---------------------------------------------------------------------------


def test_probe_agy_acp_missing_binary() -> None:
    res = probe_agy_acp(binary="nonexistent-agy-binary-xyz")
    assert res["available"] is False
    assert "not found" in res["error"]


@pytest.mark.skipif(shutil.which("agy") is None, reason="agy CLI not installed on PATH")
def test_probe_agy_acp_live_smoke() -> None:
    res = probe_agy_acp(binary="agy", timeout=10.0)
    assert res["available"] is True, f"probe failed: {res}"
    assert res["protocol_version"] == 1
    assert isinstance(res["capabilities"], dict)
    assert res["version"]
