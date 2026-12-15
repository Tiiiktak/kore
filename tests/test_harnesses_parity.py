"""Comprehensive unit tests for Kore 1:1 T3 Code harness & runtime parity.

Pure Python 3.10+ stdlib (`unittest`) — runs cleanly via:
    PYTHONPATH=src python3 -m unittest tests/test_harnesses_parity.py
"""
from __future__ import annotations

import importlib.util
import json
import os
import sys
import tempfile
import textwrap
import threading
import time
import unittest
from pathlib import Path
from typing import Any
from unittest import mock

ROOT = Path(__file__).resolve().parent.parent
SRC = ROOT / "src"
if str(SRC) not in sys.path:
    sys.path.insert(0, str(SRC))

from kore.backends.base import AGENT_PROVIDERS, build_provider_command
from kore.chat.runtime.acp import AcpClient, AcpSession, _resolve_permission_outcome
from kore.chat.runtime.claude_stream import (
    ClaudeStreamSession,
    map_claude_permission_mode,
    translate_claude_message,
)
from kore.chat.runtime.codex_app_server import (
    CodexAppServerSession,
    _build_user_input_response,
    _resolve_approval_decision,
    map_codex_runtime_mode,
    translate_codex_notification,
)
from kore.chat.runtime.manager import StructuredSessionManager, _canonical_provider
from kore.providers.drivers import create_default_registry
from kore import node_runtime
from kore import koreops


def _load_bridge_module() -> Any:
    bridge_path = SRC / "kore" / "kore-bridge.py"
    spec = importlib.util.spec_from_file_location("test_kore_bridge_parity", str(bridge_path))
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


# ---------------------------------------------------------------------------
# Mock subprocess scripts for Claude, Codex app-server, and ACP
# ---------------------------------------------------------------------------

MOCK_CLAUDE_SCRIPT = textwrap.dedent(
    r'''
    import json, os, sys

    def emit(obj):
        sys.stdout.write(json.dumps(obj, separators=(",", ":")) + "\n")
        sys.stdout.flush()

    log_path = os.environ.get("MOCK_CLAUDE_LOG", "")
    def record(obj):
        if log_path:
            with open(log_path, "a", encoding="utf-8") as fh:
                fh.write(json.dumps(obj, separators=(",", ":")) + "\n")

    emit({
        "type": "system",
        "subtype": "init",
        "session_id": "claude-sid-100",
        "model": "claude-sonnet-4-5",
        "permissionMode": "default",
        "tools": ["Bash", "Read", "Edit"],
        "claudecode_leaked": "CLAUDECODE" in os.environ,
    })

    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        msg = json.loads(line)
        record(msg)
        mtype = msg.get("type")

        if mtype == "control_request":
            req = msg.get("request") or {}
            sub = req.get("subtype")
            emit({
                "type": "control_response",
                "response": {"subtype": "success", "request_id": msg.get("request_id"), "response": {"subtype": sub}},
            })
            if sub == "interrupt":
                emit({"type": "result", "subtype": "interrupted", "is_error": False, "result": "interrupted"})
            continue

        if mtype == "user":
            content = (msg.get("message") or {}).get("content", "")
            text = content if isinstance(content, str) else " ".join(
                b.get("text", "") for b in content if isinstance(b, dict)
            )
            if "ask_question" in text:
                emit({
                    "type": "control_request",
                    "request_id": "req-q-1",
                    "request": {
                        "subtype": "can_use_tool",
                        "tool_name": "AskUserQuestion",
                        "tool_use_id": "tu-q-1",
                        "input": {
                            "questions": [
                                {"id": "q1", "question": "Which DB?", "options": [{"label": "SQLite"}, {"label": "Postgres"}]}
                            ]
                        },
                    },
                })
                continue
            if "exit_plan" in text:
                emit({
                    "type": "control_request",
                    "request_id": "req-plan-1",
                    "request": {
                        "subtype": "can_use_tool",
                        "tool_name": "ExitPlanMode",
                        "tool_use_id": "tu-plan-1",
                        "input": {"title": "Refactor Plan", "plan": "1. Edit\n2. Test"},
                    },
                })
                continue
            if "need_perm" in text:
                emit({
                    "type": "control_request",
                    "request_id": "req-perm-1",
                    "request": {
                        "subtype": "can_use_tool",
                        "tool_name": "Bash",
                        "input": {"command": "pytest"},
                        "permission_suggestions": [{"type": "addRules", "rules": ["Bash(pytest*)"]}],
                    },
                })
                continue
            if "stay_busy" in text:
                emit({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "working..."}}})
                continue

            emit({
                "type": "assistant",
                "message": {
                    "id": "msg-1",
                    "content": [{"type": "text", "text": f"echo:{text}"}],
                    "usage": {"input_tokens": 50000, "output_tokens": 500, "cache_read_input_tokens": 10000},
                },
            })
            emit({
                "type": "result",
                "subtype": "success",
                "is_error": False,
                "result": f"echo:{text}",
                "usage": {"input_tokens": 50000, "output_tokens": 500, "cache_read_input_tokens": 10000},
            })
            continue

        if mtype == "control_response":
            resp = (msg.get("response") or {}).get("response") or {}
            emit({
                "type": "assistant",
                "message": {"id": "msg-after-ctrl", "content": [{"type": "text", "text": json.dumps(resp, sort_keys=True)}]},
            })
            emit({"type": "result", "subtype": "success", "is_error": False, "result": json.dumps(resp, sort_keys=True)})
    '''
)

MOCK_CODEX_SCRIPT = textwrap.dedent(
    r'''
    import json, os, sys

    def send(obj):
        sys.stdout.write(json.dumps(obj, separators=(",", ":")) + "\n")
        sys.stdout.flush()

    def reply(rid, result=None, error=None):
        msg = {"jsonrpc": "2.0", "id": rid}
        if error is not None:
            msg["error"] = error
        else:
            msg["result"] = result
        send(msg)

    def notify(method, params):
        send({"jsonrpc": "2.0", "method": method, "params": params})

    log_path = os.environ.get("MOCK_CODEX_LOG", "")
    fail_steer = os.environ.get("MOCK_CODEX_FAIL_STEER", "") == "1"
    fail_compact = os.environ.get("MOCK_CODEX_FAIL_COMPACT", "") == "1"
    fail_models = os.environ.get("MOCK_CODEX_FAIL_MODELS", "") == "1"

    def record(obj):
        if log_path:
            with open(log_path, "a", encoding="utf-8") as fh:
                fh.write(json.dumps(obj, separators=(",", ":")) + "\n")

    turn_seq = 0
    pending_server_id = 1000
    pending_map = {}

    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        msg = json.loads(line)
        record(msg)

        # Response to server->client request
        if "id" in msg and "method" not in msg:
            rid = msg["id"]
            kind = pending_map.pop(rid, None)
            if kind:
                tid, turn_id = kind
                notify("item/completed", {"threadId": tid, "item": {"type": "agentMessage", "id": f"m-{rid}", "text": json.dumps(msg.get("result"), sort_keys=True)}})
                notify("turn/completed", {"threadId": tid, "turn": {"id": turn_id, "status": "completed"}})
            continue

        method = msg.get("method")
        rid = msg.get("id")
        params = msg.get("params") or {}

        if method == "initialize":
            reply(rid, {"serverInfo": {"name": "mock-codex", "version": "1.0"}})
        elif method == "initialized":
            pass
        elif method == "thread/start":
            reply(rid, {"thread": {"id": "thr-100"}, "model": params.get("model") or "gpt-5.3-codex", "approvalPolicy": params.get("approvalPolicy") or "on-request"})
        elif method == "thread/resume":
            reply(rid, {"thread": {"id": params.get("threadId") or "thr-resumed"}, "model": params.get("model") or "gpt-5.3-codex"})
        elif method == "thread/fork":
            reply(rid, {"thread": {"id": "thr-forked-200"}})
        elif method == "model/list":
            if fail_models:
                reply(rid, error={"code": -32601, "message": "model/list unsupported"})
            else:
                reply(rid, {"data": [{"id": "gpt-5.3-codex", "displayName": "GPT-5.3 Codex"}, {"id": "o3", "displayName": "o3"}]})
        elif method == "thread/compact/start":
            if fail_compact:
                reply(rid, error={"code": -32601, "message": "compact unsupported"})
            else:
                reply(rid, {"ok": True, "compacted": True})
                notify("thread/compacted", {"threadId": params.get("threadId")})
        elif method == "turn/steer":
            if fail_steer:
                reply(rid, error={"code": -32000, "message": "cannot steer"})
            else:
                reply(rid, {"ok": True, "steered": True, "expectedTurnId": params.get("expectedTurnId")})
                notify("turn/completed", {"threadId": params.get("threadId"), "turn": {"id": params.get("expectedTurnId") or "turn-1", "status": "completed"}})
        elif method == "turn/interrupt":
            reply(rid, {"ok": True})
            notify("turn/completed", {"threadId": params.get("threadId"), "turn": {"id": params.get("turnId") or "turn-1", "status": "interrupted"}})
        elif method == "turn/start":
            turn_seq += 1
            tid = params.get("threadId") or "thr-100"
            turn_id = f"turn-{turn_seq}"
            reply(rid, {"turn": {"id": turn_id, "status": "inProgress"}})
            notify("turn/started", {"threadId": tid, "turn": {"id": turn_id, "status": "inProgress"}})
            inp = params.get("input") or []
            text = " ".join(b.get("text", "") for b in inp if isinstance(b, dict) and b.get("type") == "text")

            if "stay_busy" in text:
                continue
            if "emit_plan" in text:
                notify("item/completed", {"threadId": tid, "item": {"type": "plan", "id": "plan-1", "title": "Build Plan", "text": "Step 1 -> Step 2"}})
                notify("turn/completed", {"threadId": tid, "turn": {"id": turn_id, "status": "completed"}})
                continue
            if "ask_user" in text:
                pending_server_id += 1
                pending_map[pending_server_id] = (tid, turn_id)
                send({
                    "jsonrpc": "2.0",
                    "id": pending_server_id,
                    "method": "item/tool/requestUserInput",
                    "params": {
                        "threadId": tid,
                        "turnId": turn_id,
                        "itemId": "item-ui-1",
                        "questions": [{"id": "env", "question": "Target env?", "options": [{"label": "dev"}, {"label": "prod"}]}],
                    },
                })
                continue

            notify("item/completed", {"threadId": tid, "item": {"type": "agentMessage", "id": f"am-{turn_seq}", "text": f"done:{text}"}})
            notify("turn/completed", {"threadId": tid, "turn": {"id": turn_id, "status": "completed"}})
        else:
            if rid is not None:
                reply(rid, error={"code": -32601, "message": f"unknown method: {method}"})
    '''
)

MOCK_ACP_SCRIPT = textwrap.dedent(
    r'''
    import json, os, sys

    def send(obj):
        sys.stdout.write(json.dumps(obj, separators=(",", ":")) + "\n")
        sys.stdout.flush()

    def reply(rid, result=None, error=None):
        msg = {"jsonrpc": "2.0", "id": rid}
        if error is not None:
            msg["error"] = error
        else:
            msg["result"] = result
        send(msg)

    def notify(method, params):
        send({"jsonrpc": "2.0", "method": method, "params": params})

    log_path = os.environ.get("MOCK_ACP_LOG", "")
    use_config_fallback = os.environ.get("MOCK_ACP_CONFIG_FALLBACK", "") == "1"

    def record(obj):
        if log_path:
            with open(log_path, "a", encoding="utf-8") as fh:
                fh.write(json.dumps(obj, separators=(",", ":")) + "\n")

    perm_id = 500
    waiting_perm = {}

    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        msg = json.loads(line)
        record(msg)

        if "id" in msg and "method" not in msg:
            rid = msg["id"]
            prompt_rid = waiting_perm.pop(rid, None)
            if prompt_rid is not None:
                outcome = (msg.get("result") or {}).get("outcome")
                notify("session/update", {"sessionId": "acp-1", "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": json.dumps(outcome, sort_keys=True)}}})
                reply(prompt_rid, {"stopReason": "end_turn"})
            continue

        method = msg.get("method")
        rid = msg.get("id")
        params = msg.get("params") or {}

        if method == "initialize":
            reply(rid, {
                "protocolVersion": 1,
                "agentInfo": {"name": "mock-acp-agent", "version": "2.0"},
                "agentCapabilities": {"sessionCapabilities": {"fork": True}},
            })
        elif method in ("session/new", "session/load", "session/resume"):
            sid = params.get("sessionId") or "acp-1"
            reply(rid, {
                "sessionId": sid,
                "modes": {
                    "currentModeId": "ask",
                    "availableModes": [
                        {"id": "ask", "name": "Ask"},
                        {"id": "code", "name": "Code"},
                        {"id": "plan", "name": "Plan"},
                        {"id": "yolo", "name": "Yolo"},
                    ],
                },
                "models": {
                    "currentModelId": "model-a",
                    "availableModels": [
                        {"modelId": "model-a", "name": "Model A"},
                        {"modelId": "model-b", "name": "Model B"},
                    ],
                },
                "configOptions": [
                    {"id": "mode", "category": "mode", "name": "Mode", "currentValue": "ask"},
                    {"id": "model", "category": "model", "name": "Model", "currentValue": "model-a"},
                ],
                "availableCommands": [{"name": "/compact", "description": "Compact context"}],
            })
        elif method == "session/fork":
            reply(rid, {"sessionId": "acp-forked-9"})
        elif method == "session/set_mode":
            if use_config_fallback:
                reply(rid, error={"code": -32601, "message": "not implemented"})
            else:
                reply(rid, {"ok": True})
                notify("session/update", {"sessionId": params.get("sessionId"), "update": {"sessionUpdate": "current_mode_update", "currentModeId": params.get("modeId")}})
        elif method == "session/set_model":
            if use_config_fallback:
                reply(rid, error={"code": -32601, "message": "not implemented"})
            else:
                reply(rid, {"ok": True})
        elif method == "session/set_config_option":
            reply(rid, {"configOptions": [{"id": params.get("configId"), "category": params.get("configId"), "currentValue": params.get("value")}]})
            notify("session/update", {"sessionId": params.get("sessionId"), "update": {"sessionUpdate": "config_option_update", "configOptions": [{"id": params.get("configId"), "category": params.get("configId"), "currentValue": params.get("value")}]}})
        elif method == "session/prompt":
            blocks = params.get("prompt") or []
            text = " ".join(b.get("text", "") for b in blocks if isinstance(b, dict) and b.get("type") == "text")
            if "emit_updates" in text:
                notify("session/update", {"sessionId": "acp-1", "update": {"sessionUpdate": "available_commands_update", "availableCommands": [{"name": "/review"}]}})
                notify("session/update", {"sessionId": "acp-1", "update": {"sessionUpdate": "session_info_update", "title": "Updated Title"}})
                notify("session/update", {"sessionId": "acp-1", "update": {"sessionUpdate": "plan", "entries": [{"content": "Do A", "status": "in_progress"}]}})
                reply(rid, {"stopReason": "end_turn"})
                continue
            if "need_perm" in text:
                perm_id += 1
                waiting_perm[perm_id] = rid
                send({
                    "jsonrpc": "2.0",
                    "id": perm_id,
                    "method": "session/request_permission",
                    "params": {
                        "sessionId": "acp-1",
                        "toolCall": {"toolCallId": "tc-1", "title": "Bash", "kind": "execute", "rawInput": {"command": "ls"}},
                        "options": [
                            {"optionId": "opt-once", "name": "Allow once", "kind": "allow_once"},
                            {"optionId": "opt-always", "name": "Allow always", "kind": "allow_always"},
                            {"optionId": "opt-reject", "name": "Reject", "kind": "reject_once"},
                        ],
                    },
                })
                continue
            notify("session/update", {"sessionId": "acp-1", "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"acp:{text}"}}})
            reply(rid, {"stopReason": "end_turn"})
        elif method == "session/cancel":
            pass
        elif method == "session/close":
            reply(rid, {"ok": True})
        else:
            if rid is not None:
                reply(rid, error={"code": -32601, "message": f"unknown: {method}"})
    '''
)


def _read_jsonl(path: Path) -> list[dict[str, Any]]:
    if not path.is_file():
        return []
    return [json.loads(ln) for ln in path.read_text(encoding="utf-8").splitlines() if ln.strip()]


class TestProviderCapabilitiesAndBackends(unittest.TestCase):
    def test_all_five_drivers_t3_capabilities(self) -> None:
        reg = create_default_registry()

        claude = reg.capabilities_for("claude")
        self.assertEqual(claude.supported_runtime_modes, ("approval-required", "auto-accept-edits", "auto", "full-access"))
        self.assertTrue(claude.supports_plan_mode)
        self.assertTrue(claude.supports_fork)
        self.assertFalse(claude.supports_active_steering)
        self.assertTrue(claude.supports_feedback)
        self.assertTrue(claude.supports_compact)
        self.assertTrue(claude.supports_model_switch)
        self.assertTrue(claude.supports_effort)
        self.assertTrue(claude.supports_attachments)
        self.assertTrue(claude.supports_questions)
        self.assertEqual(claude.reasoning_efforts, ("low", "medium", "high", "max"))
        self.assertEqual(claude.service_tiers, ("default", "fast"))
        self.assertEqual(claude.default_models, ("claude-sonnet-4-5", "claude-opus-4-1", "claude-haiku-4-5"))

        codex = reg.capabilities_for("codex")
        self.assertTrue(codex.supports_fork)
        self.assertTrue(codex.supports_plan_mode)
        self.assertTrue(codex.supports_active_steering)
        self.assertTrue(codex.supports_feedback)
        self.assertTrue(codex.supports_compact)
        self.assertTrue(codex.supports_model_switch)
        self.assertTrue(codex.supports_effort)
        self.assertTrue(codex.supports_attachments)
        self.assertTrue(codex.supports_questions)
        self.assertEqual(codex.supported_runtime_modes, ("approval-required", "auto-accept-edits", "auto", "full-access"))
        self.assertEqual(codex.reasoning_efforts, ("minimal", "low", "medium", "high", "xhigh"))
        self.assertEqual(codex.service_tiers, ("default", "fast"))
        self.assertEqual(codex.default_models, ("gpt-5.3-codex", "gpt-5.2-codex", "o3"))

        agy = reg.capabilities_for("agy")
        self.assertEqual(agy.supported_runtime_modes, ("approval-required", "auto-accept-edits", "auto", "full-access"))
        self.assertTrue(agy.supports_plan_mode)
        self.assertTrue(agy.supports_fork)
        self.assertFalse(agy.supports_active_steering)
        self.assertTrue(agy.supports_feedback)
        self.assertTrue(agy.supports_compact)
        self.assertTrue(agy.supports_model_switch)
        self.assertFalse(agy.supports_effort)
        self.assertTrue(agy.supports_attachments)
        self.assertTrue(agy.supports_questions)

        acp = reg.capabilities_for("acp")
        self.assertEqual(acp.supported_runtime_modes, ("approval-required", "auto-accept-edits", "auto", "full-access"))
        self.assertTrue(acp.supports_plan_mode)
        self.assertFalse(acp.supports_fork)
        self.assertFalse(acp.supports_active_steering)
        self.assertTrue(acp.supports_feedback)
        self.assertTrue(acp.supports_compact)
        self.assertTrue(acp.supports_model_switch)
        self.assertFalse(acp.supports_effort)
        self.assertTrue(acp.supports_attachments)
        self.assertTrue(acp.supports_questions)

        shell = reg.capabilities_for("shell")
        for attr in (
            "supports_structured", "supports_handoff", "supports_fork", "supports_permissions",
            "supports_subagents", "supports_plan_mode", "supports_acp", "supports_active_steering",
            "supports_feedback", "supports_compact", "supports_model_switch", "supports_effort",
            "supports_attachments", "supports_questions",
        ):
            self.assertFalse(getattr(shell, attr), f"shell.{attr} should be False")

    def test_manifest_propagates_all_capabilities_to_custom_profiles(self) -> None:
        reg = create_default_registry()
        manifest = reg.manifest(
            profiles=[
                {"id": "custom-codex", "name": "Custom Codex", "driver": "codex", "binary": "/usr/local/bin/custom-codex"},
                {"id": "opencode-acp", "name": "OpenCode", "driver": "acp", "binary": "opencode", "args": ["acp"]},
            ]
        ).to_dict()

        cc = manifest["providers"]["custom-codex"]
        self.assertTrue(cc["supports_active_steering"])
        self.assertTrue(cc["supports_plan_mode"])
        self.assertTrue(cc["supports_fork"])
        self.assertEqual(cc["reasoning_efforts"], ["minimal", "low", "medium", "high", "xhigh"])
        self.assertEqual(cc["service_tiers"], ["default", "fast"])
        self.assertEqual(cc["default_models"], ["gpt-5.3-codex", "gpt-5.2-codex", "o3"])

        oc = manifest["providers"]["opencode-acp"]
        self.assertTrue(oc["supports_acp"])
        self.assertTrue(oc["supports_plan_mode"])
        self.assertTrue(oc["supports_questions"])
        self.assertEqual(oc["supported_runtime_modes"], ["approval-required", "auto-accept-edits", "auto", "full-access"])

    def test_backends_base_acp_and_codex_resume(self) -> None:
        self.assertIn("acp", AGENT_PROVIDERS)
        self.assertEqual(build_provider_command("acp", binary="opencode", extra_args=["acp"]), ["opencode", "acp"])
        self.assertEqual(build_provider_command("acp", extra_args=["kiro-cli", "acp"]), ["kiro-cli", "acp"])
        self.assertEqual(build_provider_command("acp"), ["acp"])
        self.assertEqual(build_provider_command("codex"), ["codex"])
        self.assertEqual(
            build_provider_command("codex", resume_id="thr-9", model="gpt-5.3-codex"),
            ["codex", "resume", "thr-9", "--model", "gpt-5.3-codex"],
        )
        self.assertEqual(build_provider_command("claude"), ["claude", "--dangerously-skip-permissions"])
        self.assertEqual(
            build_provider_command("claude", permission_mode="auto-accept-edits", model="claude-opus-4-1"),
            ["claude", "--permission-mode", "acceptEdits", "--model", "claude-opus-4-1"],
        )


class TestClaudeStreamParity(unittest.TestCase):
    def setUp(self) -> None:
        self.td = tempfile.TemporaryDirectory()
        self.tmp = Path(self.td.name)
        self.script = self.tmp / "mock_claude.py"
        self.script.write_text(MOCK_CLAUDE_SCRIPT, encoding="utf-8")
        self.log_path = self.tmp / "claude.log.jsonl"

    def tearDown(self) -> None:
        self.td.cleanup()

    def test_launch_args_and_mode_mapping(self) -> None:
        self.assertEqual(map_claude_permission_mode("approval-required"), "default")
        self.assertEqual(map_claude_permission_mode("auto-accept-edits"), "acceptEdits")
        self.assertEqual(map_claude_permission_mode("auto"), "acceptEdits")
        self.assertEqual(map_claude_permission_mode("full-access"), "bypassPermissions")
        self.assertEqual(map_claude_permission_mode("full-access", "plan"), "plan")

        sess = ClaudeStreamSession(
            str(self.tmp),
            binary="/opt/bin/claude",
            runtime_mode="auto-accept-edits",
            interaction_mode="plan",
            model="claude-opus-4-1",
            effort="high",
            additional_dirs=["/tmp/dir-a", "/tmp/dir-b"],
            resume_id="sid-prev",
            fork=True,
            extra_args=["--max-turns", "10"],
        )
        cmd = sess.command
        self.assertEqual(cmd[0], "/opt/bin/claude")
        self.assertIn("--permission-prompt-tool", cmd)
        self.assertEqual(cmd[cmd.index("--permission-prompt-tool") + 1], "stdio")
        self.assertEqual(cmd[cmd.index("--permission-mode") + 1], "plan")
        self.assertEqual(cmd[cmd.index("--model") + 1], "claude-opus-4-1")
        self.assertEqual(cmd[cmd.index("--effort") + 1], "high")
        self.assertIn("--fork-session", cmd)
        self.assertEqual(cmd[cmd.index("--resume") + 1], "sid-prev")
        self.assertEqual(cmd.count("--add-dir"), 2)
        self.assertIn("--max-turns", cmd)

        bypass_sess = ClaudeStreamSession(str(self.tmp), runtime_mode="full-access")
        self.assertNotIn("--permission-prompt-tool", bypass_sess.command)
        self.assertEqual(bypass_sess.command[bypass_sess.command.index("--permission-mode") + 1], "bypassPermissions")

    def test_control_requests_questions_plan_review_and_steering(self) -> None:
        events: list[dict[str, Any]] = []
        q_seen = threading.Event()
        plan_seen = threading.Event()
        perm_seen = threading.Event()
        busy_seen = threading.Event()

        def on_ev(ev: dict[str, Any]) -> None:
            events.append(ev)
            if ev["type"] == "question" and ev.get("request_id"):
                q_seen.set()
            elif ev["type"] == "plan_review" and ev.get("request_id"):
                plan_seen.set()
            elif ev["type"] == "permission_request":
                perm_seen.set()
            elif ev["type"] == "thinking":
                busy_seen.set()

        sess = ClaudeStreamSession(
            str(self.tmp),
            command=[sys.executable, str(self.script)],
            env={"MOCK_CLAUDE_LOG": str(self.log_path)},
            on_event=on_ev,
        )
        try:
            with mock.patch.dict(os.environ, {"CLAUDECODE": "1"}):
                sess.start()

            # 1) set_mode & set_model send live control_requests + status events
            m_res = sess.set_mode(runtime_mode="auto-accept-edits", interaction_mode="plan")
            self.assertTrue(m_res["applied"])
            self.assertEqual(m_res["permission_mode"], "plan")
            mod_res = sess.set_model("claude-opus-4-1", effort="high", service_tier="fast")
            self.assertTrue(mod_res["applied"])
            self.assertEqual(mod_res["model"], "claude-opus-4-1")

            # 2) AskUserQuestion via control_request -> question event with request_id -> respond with answers
            sess.send("ask_question now", wait=False)
            self.assertTrue(q_seen.wait(timeout=5.0))
            q_ev = next(e for e in events if e["type"] == "question" and e.get("request_id"))
            self.assertEqual(q_ev["request_id"], "req-q-1")
            self.assertTrue(sess.respond_permission("req-q-1", "accept", answers={"q1": "SQLite"}))
            self.assertTrue(sess.wait_turn(timeout=5.0))
            q_result = json.loads(sess._last_result["result"])
            self.assertEqual(q_result["behavior"], "allow")
            self.assertEqual(q_result["updatedInput"]["answers"], {"q1": "SQLite"})

            # 3) ExitPlanMode via control_request -> plan_review with request_id -> decline with feedback
            sess.send("exit_plan now", wait=False)
            self.assertTrue(plan_seen.wait(timeout=5.0))
            p_ev = next(e for e in events if e["type"] == "plan_review" and e.get("request_id"))
            self.assertEqual(p_ev["request_id"], "req-plan-1")
            self.assertTrue(sess.respond_permission("req-plan-1", "decline", feedback="Add rollback step"))
            self.assertTrue(sess.wait_turn(timeout=5.0))
            p_result = json.loads(sess._last_result["result"])
            self.assertEqual(p_result["behavior"], "deny")
            self.assertEqual(p_result["message"], "Add rollback step")

            # 4) acceptAlways carries updatedPermissions
            sess.send("need_perm now", wait=False)
            self.assertTrue(perm_seen.wait(timeout=5.0))
            self.assertTrue(sess.respond_permission("req-perm-1", "acceptAlways"))
            self.assertTrue(sess.wait_turn(timeout=5.0))
            perm_result = json.loads(sess._last_result["result"])
            self.assertEqual(perm_result["behavior"], "allow")
            self.assertIn("updatedPermissions", perm_result)

            # 5) send with attachments + usage context_pct
            res = sess.send("review", attachments=[{"path": "/tmp/sample.txt"}], wait=True, timeout=5.0)
            self.assertIn("review", res["result"])
            self.assertEqual(sess.context_pct, 30)  # (50000 + 10000) / 200000 = 30%

            # 6) compact + steer (interrupt + send) + list_models
            comp = sess.compact("keep errors", wait=True, timeout=5.0)
            self.assertIn("/compact keep errors", comp["result"])
            self.assertTrue(any(m["id"] == "claude-opus-4-1" for m in sess.list_models()))

            sess.send("stay_busy", wait=False)
            self.assertTrue(busy_seen.wait(timeout=5.0))
            st_res = sess.steer("pivot now", wait=True, timeout=5.0)
            self.assertEqual(st_res["mode"], "interrupt_and_send")
            self.assertTrue(st_res["interrupted"])

            logged = _read_jsonl(self.log_path)
            ctrl_subtypes = [
                (m.get("request") or {}).get("subtype")
                for m in logged
                if m.get("type") == "control_request"
            ]
            self.assertIn("set_permission_mode", ctrl_subtypes)
            self.assertIn("set_model", ctrl_subtypes)
            self.assertIn("interrupt", ctrl_subtypes)
        finally:
            sess.close()


class TestCodexAppServerParity(unittest.TestCase):
    def setUp(self) -> None:
        self.td = tempfile.TemporaryDirectory()
        self.tmp = Path(self.td.name)
        self.script = self.tmp / "mock_codex.py"
        self.script.write_text(MOCK_CODEX_SCRIPT, encoding="utf-8")
        self.log_path = self.tmp / "codex.log.jsonl"

    def tearDown(self) -> None:
        self.td.cleanup()

    def test_runtime_mode_and_decision_mappings(self) -> None:
        self.assertEqual(map_codex_runtime_mode("approval-required"), ("on-request", "workspace-write"))
        self.assertEqual(map_codex_runtime_mode("auto-accept-edits"), ("on-request", "workspace-write"))
        self.assertEqual(map_codex_runtime_mode("auto"), ("on-failure", "workspace-write"))
        self.assertEqual(map_codex_runtime_mode("full-access"), ("never", "danger-full-access"))
        self.assertEqual(map_codex_runtime_mode("full-auto"), ("never", "danger-full-access"))
        self.assertEqual(map_codex_runtime_mode("suggest"), ("on-request", "workspace-write"))

        self.assertEqual(_resolve_approval_decision("accept"), "accept")
        self.assertEqual(_resolve_approval_decision("acceptForSession"), "acceptForSession")
        self.assertEqual(_resolve_approval_decision("acceptAlways"), "acceptForSession")
        self.assertEqual(_resolve_approval_decision("decline"), "decline")
        self.assertEqual(_resolve_approval_decision("cancel"), "cancel")

        ui_resp = _build_user_input_response([{"id": "env"}], answers={"env": "prod"})
        self.assertEqual(ui_resp, {"answers": {"env": {"answers": ["prod"]}}})

    def test_turn_params_steer_compact_models_fork_and_plan_review(self) -> None:
        events: list[dict[str, Any]] = []
        q_seen = threading.Event()
        compacted_seen = threading.Event()

        def on_ev(ev: dict[str, Any]) -> None:
            events.append(ev)
            if ev["type"] == "question" and ev.get("request_id"):
                q_seen.set()
            elif ev["type"] == "notice" and ev.get("kind") == "compaction":
                compacted_seen.set()

        sess = CodexAppServerSession(
            str(self.tmp),
            command=[sys.executable, str(self.script)],
            runtime_mode="auto",
            interaction_mode="plan",
            effort="high",
            service_tier="fast",
            env={"MOCK_CODEX_LOG": str(self.log_path)},
            on_event=on_ev,
        )
        try:
            sess.start()
            # 1) Turn with plan collaborationMode, effort, serviceTier, attachments
            sess.send(
                "emit_plan",
                attachments=[{"path": "/tmp/img.png"}, {"path": "/tmp/notes.md", "mimeType": "text/markdown"}],
                wait=True,
                timeout=5.0,
            )
            plan_evs = [e for e in events if e["type"] == "plan_review"]
            self.assertTrue(plan_evs)
            self.assertEqual(plan_evs[-1]["interaction_mode"], "plan")
            self.assertEqual(plan_evs[-1]["plan_text"], "Step 1 -> Step 2")

            # 2) model/list RPC + caching
            models = sess.list_models()
            self.assertEqual([m["id"] for m in models], ["gpt-5.3-codex", "o3"])

            # 3) Native turn/steer when busy
            sess.send("stay_busy", wait=False)
            time.sleep(0.15)
            steer_res = sess.steer("adjust approach")
            self.assertEqual(steer_res["mode"], "turn_steer")
            self.assertTrue(sess.wait_turn(timeout=5.0))

            # 4) Native thread/compact/start
            comp = sess.compact("summarize logs")
            self.assertEqual(comp["mode"], "rpc")
            self.assertTrue(compacted_seen.wait(timeout=5.0))

            # 5) set_mode & set_model emit status
            sess.set_mode(runtime_mode="full-access", interaction_mode="default")
            self.assertEqual(sess.approval_policy, "never")
            self.assertEqual(sess.sandbox, "danger-full-access")
            sess.set_model("o3", effort="xhigh", service_tier="default")
            self.assertEqual(sess.model, "o3")
            self.assertEqual(sess.effort, "xhigh")

            # 6) thread/fork
            forked = sess.fork_thread()
            self.assertEqual(forked["thread_id"], "thr-forked-200")

            # 7) requestUserInput answers formatting
            sess.send("ask_user", wait=False)
            self.assertTrue(q_seen.wait(timeout=5.0))
            q_ev = next(e for e in events if e["type"] == "question" and e.get("request_id"))
            self.assertTrue(sess.respond_permission(q_ev["request_id"], "accept", answers={"env": "prod"}))
            self.assertTrue(sess.wait_turn(timeout=5.0))
            msgs = [e["text"] for e in events if e["type"] == "assistant_message"]
            self.assertIn('"prod"', msgs[-1])

            logged = _read_jsonl(self.log_path)
            turn_starts = [m["params"] for m in logged if m.get("method") == "turn/start"]
            first_ts = turn_starts[0]
            self.assertEqual(first_ts["effort"], "high")
            self.assertEqual(first_ts["serviceTier"], "fast")
            self.assertEqual(first_ts["approvalPolicy"], "on-failure")
            self.assertEqual(first_ts["sandboxPolicy"], {"type": "workspaceWrite"})
            self.assertEqual(first_ts["collaborationMode"]["mode"], "plan")
            self.assertTrue(any(b.get("type") == "localImage" for b in first_ts["input"]))
        finally:
            sess.close()

    def test_steer_and_compact_and_models_fallbacks(self) -> None:
        sess = CodexAppServerSession(
            str(self.tmp),
            command=[sys.executable, str(self.script)],
            env={
                "MOCK_CODEX_LOG": str(self.log_path),
                "MOCK_CODEX_FAIL_STEER": "1",
                "MOCK_CODEX_FAIL_COMPACT": "1",
                "MOCK_CODEX_FAIL_MODELS": "1",
            },
        )
        try:
            sess.start()
            # model/list fallback returns default Codex models
            models = sess.list_models()
            self.assertIn("gpt-5.3-codex", [m["id"] for m in models])

            # turn/steer failure falls back to interrupt + turn/start
            sess.send("stay_busy", wait=False)
            time.sleep(0.15)
            st = sess.steer("fallback steer")
            self.assertEqual(st["mode"], "interrupt_and_send")
            self.assertTrue(sess.wait_turn(timeout=5.0))

            # thread/compact/start failure falls back to /compact turn
            cp = sess.compact("focus on api")
            self.assertEqual(cp["mode"], "slash_fallback")
            self.assertEqual(cp["command"], "/compact focus on api")
            self.assertTrue(sess.wait_turn(timeout=5.0))
        finally:
            sess.close()


class TestAcpParity(unittest.TestCase):
    def setUp(self) -> None:
        self.td = tempfile.TemporaryDirectory()
        self.tmp = Path(self.td.name)
        self.script = self.tmp / "mock_acp.py"
        self.script.write_text(MOCK_ACP_SCRIPT, encoding="utf-8")
        self.log_path = self.tmp / "acp.log.jsonl"

    def tearDown(self) -> None:
        self.td.cleanup()

    def test_command_resolution_for_generic_acp_vs_agy(self) -> None:
        c1 = AcpClient(provider="acp", binary="opencode", args=["acp"])
        self.assertEqual(c1.command, ["opencode", "acp"])

        c2 = AcpClient(provider="acp", binary="kiro-cli")
        self.assertEqual(c2.command, ["kiro-cli", "acp"])

        c3 = AcpClient(provider="acp")
        self.assertEqual(c3.command, ["acp"])

        c4 = AcpClient(provider="antigravity")
        self.assertEqual(c4.command, ["agy", "acp", "--stdio"])

        c5 = AcpClient(provider="antigravity", binary="/opt/agy", args=["acp", "--custom"])
        self.assertEqual(c5.command, ["/opt/agy", "acp", "--custom"])

    def test_permission_outcome_t3_and_legacy_decisions(self) -> None:
        opts = [
            {"optionId": "o-once", "name": "Allow once", "kind": "allow_once"},
            {"optionId": "o-always", "name": "Allow always", "kind": "allow_always"},
            {"optionId": "o-deny", "name": "Reject", "kind": "reject_once"},
        ]
        self.assertEqual(_resolve_permission_outcome(opts, decision="accept")["optionId"], "o-once")
        self.assertEqual(_resolve_permission_outcome(opts, decision="acceptForSession")["optionId"], "o-always")
        self.assertEqual(_resolve_permission_outcome(opts, decision="acceptAlways")["optionId"], "o-always")
        self.assertEqual(_resolve_permission_outcome(opts, decision="decline")["optionId"], "o-deny")
        self.assertEqual(_resolve_permission_outcome(opts, decision="cancel")["outcome"], "cancelled")

    def test_acp_metadata_modes_models_updates_and_config_fallback(self) -> None:
        events: list[dict[str, Any]] = []
        perm_seen = threading.Event()

        def on_ev(ev: dict[str, Any]) -> None:
            events.append(ev)
            if ev["type"] == "permission_request":
                perm_seen.set()

        sess = AcpSession(
            str(self.tmp),
            command=[sys.executable, str(self.script)],
            provider="acp",
            env={"MOCK_ACP_LOG": str(self.log_path)},
            on_event=on_ev,
        )
        try:
            started = sess.start()
            self.assertEqual(started["session_id"], "acp-1")
            self.assertEqual(len(sess.available_modes), 4)
            self.assertEqual([m["id"] for m in sess.list_models()], ["model-a", "model-b"])
            self.assertEqual(len(sess.available_commands), 1)

            # set_mode matches advertised "yolo" and "plan"
            r1 = sess.set_mode(runtime_mode="full-access")
            self.assertTrue(r1["applied"])
            self.assertEqual(r1["mode_id"], "yolo")

            r2 = sess.set_mode(interaction_mode="plan")
            self.assertEqual(r2["mode_id"], "plan")

            # set_model calls session/set_model
            r3 = sess.set_model("model-b")
            self.assertTrue(r3["applied"])
            self.assertEqual(sess.current_model_id, "model-b")

            # Updates: available_commands_update, session_info_update, plan
            sess.send("emit_updates", attachments=[{"data": "AAAA", "mimeType": "image/png"}])
            self.assertEqual(sess.available_commands[0]["name"], "/review")
            self.assertEqual(sess.session_info.get("title"), "Updated Title")
            self.assertTrue(any(e["type"] == "task_list" for e in events))

            # Permission response via acceptForSession -> opt-always
            t = threading.Thread(target=sess.prompt, args=("need_perm",), daemon=True)
            t.start()
            self.assertTrue(perm_seen.wait(timeout=5.0))
            p_ev = next(e for e in events if e["type"] == "permission_request")
            self.assertTrue(sess.respond_permission(p_ev["request_id"], "acceptForSession"))
            t.join(timeout=5.0)
            self.assertTrue(any("opt-always" in str(e.get("text", "")) for e in events if e["type"] == "assistant_delta"))

            # compact + steer
            c_res = sess.compact()
            self.assertEqual(c_res["command"], "/compact")
            s_res = sess.steer("new direction", interrupt=True)
            self.assertEqual(s_res["mode"], "cancel_and_send")
            self.assertTrue(s_res["cancelled"])
        finally:
            sess.close()

        # Config option fallback when session/set_mode & session/set_model fail
        sess_fb = AcpSession(
            str(self.tmp),
            command=[sys.executable, str(self.script)],
            provider="acp",
            env={"MOCK_ACP_CONFIG_FALLBACK": "1"},
        )
        try:
            sess_fb.start()
            self.assertTrue(sess_fb.set_mode(runtime_mode="full-access")["applied"])
            self.assertTrue(sess_fb.set_model("model-b")["applied"])
        finally:
            sess_fb.close()


class TestManagerNodeRuntimeKoreOpsBridge(unittest.TestCase):
    def setUp(self) -> None:
        self.td = tempfile.TemporaryDirectory()
        self.tmp = Path(self.td.name)
        self.acp_script = self.tmp / "mock_acp.py"
        self.acp_script.write_text(MOCK_ACP_SCRIPT, encoding="utf-8")
        self.codex_script = self.tmp / "mock_codex.py"
        self.codex_script.write_text(MOCK_CODEX_SCRIPT, encoding="utf-8")
        self.claude_script = self.tmp / "mock_claude.py"
        self.claude_script.write_text(MOCK_CLAUDE_SCRIPT, encoding="utf-8")

    def tearDown(self) -> None:
        self.td.cleanup()

    def test_manager_preserves_acp_meta_and_custom_handoff(self) -> None:
        self.assertEqual(_canonical_provider("acp"), "acp")
        self.assertEqual(_canonical_provider("agy"), "antigravity")
        self.assertEqual(_canonical_provider("ducx"), "codex")

        mgr = StructuredSessionManager(
            runtime_dir=str(self.tmp / "rt"),
            acp_cmd_factory=lambda: [sys.executable, str(self.acp_script)],
            codex_cmd_factory=lambda: [sys.executable, str(self.codex_script)],
            claude_cmd_factory=lambda: [sys.executable, str(self.claude_script)],
        )
        try:
            # 1) Generic ACP stays "acp" (not coerced to "antigravity") and persists meta
            acp_meta = mgr.create_session(
                "kore-oc",
                "acp",
                str(self.tmp),
                command=[sys.executable, str(self.acp_script)],
                binary="/usr/local/bin/opencode",
                extra_args=["acp", "--port", "0"],
                env={"CUSTOM_FLAG": "1"},
                runtime_mode="auto",
                interaction_mode="plan",
            )
            self.assertEqual(acp_meta["provider"], "acp")
            self.assertEqual(acp_meta["owner_pid"], os.getpid())
            self.assertEqual(acp_meta["interaction_mode"], "plan")
            self.assertTrue(acp_meta["available_models"])

            # Manager operations: set_mode, set_model, list_models, compact, steer
            self.assertTrue(mgr.set_mode("kore-oc", runtime_mode="full-access", interaction_mode="default")["ok"])
            self.assertTrue(mgr.set_model("kore-oc", model="model-b")["ok"])
            self.assertEqual(len(mgr.list_models("kore-oc")["models"]), 2)
            self.assertTrue(mgr.compact("kore-oc", wait=True)["ok"])
            self.assertTrue(mgr.steer("kore-oc", "follow up", wait=True)["ok"])

            # handoff_to_terminal_cmd preserves binary, extra_args, env for ACP
            acp_ho = mgr.handoff_to_terminal_cmd("kore-oc", mode="resume")
            self.assertEqual(acp_ho["provider"], "acp")
            self.assertEqual(acp_ho["command"], ["/usr/local/bin/opencode", "acp", "--port", "0"])
            self.assertEqual(acp_ho["env"], {"CUSTOM_FLAG": "1"})
            self.assertIn("CUSTOM_FLAG=1", acp_ho["shell_command"])

            # 2) Codex with custom binary (e.g. custom-codex) preserves binary & env on handoff
            mgr.create_session(
                "kore-cx",
                "codex",
                str(self.tmp),
                command=[sys.executable, str(self.codex_script)],
                binary="/opt/bin/custom-codex",
                extra_args=["--profile", "fast"],
                env={"CODEX_HOME": "/tmp/cx-home"},
            )
            cx_ho = mgr.handoff_to_terminal_cmd("kore-cx", mode="fork")
            self.assertEqual(cx_ho["command"], ["/opt/bin/custom-codex", "resume", "thr-forked-200", "--profile", "fast"])
            self.assertEqual(cx_ho["env"], {"CODEX_HOME": "/tmp/cx-home"})
        finally:
            mgr.close_all()

    def test_node_runtime_dispatch_new_actions(self) -> None:
        mgr = StructuredSessionManager(
            runtime_dir=str(self.tmp / "nr"),
            codex_cmd_factory=lambda: [sys.executable, str(self.codex_script)],
        )
        try:
            with mock.patch.object(node_runtime, "get_structured_manager", return_value=mgr):
                created = node_runtime.dispatch("chat_create", {
                    "name": "kore-nr1",
                    "provider": "codex",
                    "cwd": str(self.tmp),
                    "model": "gpt-5.3-codex",
                    "effort": "high",
                    "runtime_mode": "auto",
                    "interaction_mode": "plan",
                })
                self.assertTrue(created["ok"])

                self.assertTrue(node_runtime.dispatch("chat_set_mode", {
                    "session": "kore-nr1", "runtime_mode": "full-access", "interaction_mode": "default"
                })["ok"])
                self.assertTrue(node_runtime.dispatch("chat_set_model", {
                    "session": "kore-nr1", "model": "o3", "effort": "xhigh", "service_tier": "fast"
                })["ok"])
                models_res = node_runtime.dispatch("chat_models", {"session": "kore-nr1"})
                self.assertTrue(models_res["ok"])
                self.assertTrue(models_res["models"])
                self.assertTrue(node_runtime.dispatch("chat_compact", {"session": "kore-nr1"})["ok"])
                self.assertTrue(node_runtime.dispatch("chat_steer", {"session": "kore-nr1", "text": "go"})["ok"])
                # Attachment-only send allowed
                self.assertTrue(node_runtime.dispatch("chat_send", {
                    "session": "kore-nr1", "text": "", "attachments": [{"path": "/tmp/a.png"}]
                })["ok"])
        finally:
            mgr.close_all()

    def test_koreops_validation_and_forwarding(self) -> None:
        pol = dict(koreops.DEFAULT_POLICY)
        # _validate_params allows acp + new fields
        clean = koreops._validate_params(pol, "start", {
            "cwd": "/tmp",
            "provider": "acp",
            "runtime": "structured",
            "binary": "opencode",
            "extra_args": ["acp"],
            "env": {"FOO": "bar"},
            "model": "model-a",
            "effort": "high",
            "runtime_mode": "auto",
            "interaction_mode": "plan",
            "service_tier": "fast",
            "sandbox": "workspace-write",
            "profile_id": "opencode-acp",
        })
        self.assertEqual(clean["provider"], "acp")
        self.assertEqual(clean["runtime_mode"], "auto")
        self.assertEqual(clean["interaction_mode"], "plan")
        self.assertEqual(clean["profile_id"], "opencode-acp")

        # chat_permission accepts all T3 + legacy decisions and forwards answers/feedback/pane/interrupt
        captured: list[tuple[str, str, str, dict[str, Any]]] = []

        def fake_agent_call(verb: str, ip: str, name: str, params: dict[str, Any]) -> dict[str, Any]:
            captured.append((verb, ip, name, dict(params)))
            return {"ok": True}

        with (
            mock.patch.object(koreops, "alive_ips", return_value=["127.0.0.1"]),
            mock.patch.object(koreops, "_agent_call", side_effect=fake_agent_call),
            mock.patch.object(koreops, "_audit_input"),
            mock.patch.object(koreops, "_read_call", return_value={"ok": True, "data": {"ok": True, "models": []}}),
        ):
            for dec in (
                "accept", "acceptForSession", "acceptAlways", "decline", "cancel",
                "allow", "deny", "approve", "reject",
                "allow_once", "allow_always", "reject_once", "reject_always",
                "pick", "key",
            ):
                res = koreops.chat_permission(
                    "127.0.0.1", "demo", "req-1", dec,
                    feedback="looks good", answers={"q1": "A"}, pane="%2", interrupt=(dec == "cancel"),
                )
                self.assertTrue(res["ok"])
            self.assertEqual(captured[0][3]["feedback"], "looks good")
            self.assertEqual(captured[0][3]["answers"], {"q1": "A"})
            self.assertEqual(captured[0][3]["pane"], "%2")

            with self.assertRaises(koreops.KoreOpsError):
                koreops.chat_permission("127.0.0.1", "demo", "req-1", "invalid_decision")

            self.assertTrue(koreops.chat_set_mode("127.0.0.1", "demo", runtime_mode="auto", interaction_mode="plan")["ok"])
            self.assertTrue(koreops.chat_set_model("127.0.0.1", "demo", model="o3", effort="high")["ok"])
            self.assertTrue(koreops.chat_compact("127.0.0.1", "demo", instructions="keep diff")["ok"])
            self.assertTrue(koreops.chat_steer("127.0.0.1", "demo", "focus on tests", interrupt=True)["ok"])
            self.assertTrue(koreops.chat_models("127.0.0.1", "demo")["ok"])

    def test_bridge_acp_preservation_and_non_claude_status(self) -> None:
        br = _load_bridge_module()
        calls: list[tuple[str, dict[str, Any]]] = []

        def fake_nr(node_ip: str, op: str, params: dict[str, Any] | None = None, timeout: int = 30) -> dict[str, Any]:
            calls.append((op, dict(params or {})))
            return {"ok": True, "session": {"name": "kore-acp1", "provider": "acp"}}

        with (
            mock.patch.object(br, "node_runtime_call", side_effect=fake_nr),
            mock.patch.object(br, "register"),
        ):
            res = br.kore_start(
                "127.0.0.1",
                "acp1",
                cwd="/tmp",
                provider="acp",
                runtime="structured",
                binary="opencode",
                extra_args=["acp"],
                runtime_mode="auto",
            )
            self.assertTrue(res["ok"])
            self.assertEqual(res["provider"], "acp")
            self.assertEqual(calls[0][0], "chat_create")
            self.assertEqual(calls[0][1]["provider"], "acp")
            self.assertEqual(calls[0][1]["runtime_mode"], "auto")

        # kore_status detects codex / agy / acp without misclassifying as tmux_only
        with (
            mock.patch.object(br, "has_session", return_value=True),
            mock.patch.object(br, "sh", return_value={"stdout": "CMD:bash\n12345 /usr/local/bin/codex\n", "stderr": "", "rc": 0}),
            mock.patch.object(br, "load_registry", return_value={"kore-cx": {"provider": "codex"}}),
            mock.patch.object(br, "capture", return_value="> ready\n"),
            mock.patch.object(br, "session_state", return_value="idle"),
            mock.patch.object(br, "summarize", return_value="> ready"),
        ):
            st = br.kore_status("127.0.0.1", "cx")
            self.assertTrue(st["ok"])
            self.assertEqual(st["provider"], "codex")
            self.assertTrue(st["agent_alive"])
            self.assertFalse(st["claude"])
            self.assertEqual(st["state"], "idle")


if __name__ == "__main__":
    unittest.main()
