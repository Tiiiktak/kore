"""Unit tests for Kore wire contracts, capabilities, and payload validation."""
from __future__ import annotations

import os
import sys
import unittest
from typing import Any

_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
_SRC = os.path.join(_ROOT, "src")
if _SRC not in sys.path:
    sys.path.insert(0, _SRC)

from kore.contracts.schema import (  # noqa: E402
    ACTIVITY_PRIORITY_RANK,
    ACTIVITY_STATES,
    API_REVISION,
    BINARY_FRAME_TYPES,
    BINARY_WIRE_VERSION,
    BINDING_CONFIDENCES,
    COMMAND_STATUSES,
    COMMAND_TYPES,
    CONTROL_FRAME_TYPES,
    DEFAULT_KEYBINDINGS,
    DEFAULT_KEY_MODES,
    EFFECT_STATUSES,
    INTERACTION_MODES,
    OWN_BLOCK_ACTIONS,
    PERMISSION_DECISIONS,
    PROTOCOL_VERSION,
    RESIZE_KEY_MODE,
    RESPONSE_CAPABILITIES,
    RUNTIME_MODES,
    SUPPORTED_PROTOCOL_VERSIONS,
    TITLE_SOURCES,
    TUNNEL_STATES,
    UI_PROMPT_MODES,
    ActivityRecord,
    KeyModeSpec,
    KeybindingSpec,
    ProviderCapabilities,
    ServerCapabilities,
    SessionProjection,
    TunnelSpec,
    UiPromptOption,
    UiPromptSpec,
    UndoableEntry,
    WorkspaceLayoutSync,
    render_typescript_contracts,
    validate_command_payload,
)


class TestContracts(unittest.TestCase):
    def test_contract_enums_and_command_types(self) -> None:
        self.assertEqual(PROTOCOL_VERSION, 3)
        self.assertIn(2, SUPPORTED_PROTOCOL_VERSIONS)
        self.assertIn(3, SUPPORTED_PROTOCOL_VERSIONS)
        self.assertGreaterEqual(API_REVISION, 42)
        self.assertEqual(BINDING_CONFIDENCES, ("hook", "fd", "cmdline", "correlated", "none"))
        self.assertEqual(TITLE_SOURCES, ("user", "llm", "first_prompt", "cwd"))
        self.assertEqual(BINARY_WIRE_VERSION, 1)
        self.assertEqual(BINARY_FRAME_TYPES["TERM_DATA"], 0x01)
        self.assertEqual(BINARY_FRAME_TYPES["TERM_SNAPSHOT"], 0x02)
        self.assertEqual(BINARY_FRAME_TYPES["TERM_INPUT"], 0x03)
        self.assertEqual(BINARY_FRAME_TYPES["TERM_RESUME_REQ"], 0x04)
        self.assertEqual(BINARY_FRAME_TYPES["TERM_RESUME_ACK"], 0x05)
        self.assertEqual(BINARY_FRAME_TYPES["TERM_SEQ_GAP"], 0x06)
        self.assertEqual(BINARY_FRAME_TYPES["TERM_APC_EVENT"], 0x07)
        self.assertEqual(BINARY_FRAME_TYPES["AUDIO_PCM"], 0x08)
        self.assertEqual(ACTIVITY_STATES, ("blocked", "error", "done", "working", "idle"))
        self.assertGreater(ACTIVITY_PRIORITY_RANK["blocked"], ACTIVITY_PRIORITY_RANK["error"])
        self.assertGreater(ACTIVITY_PRIORITY_RANK["error"], ACTIVITY_PRIORITY_RANK["done"])
        self.assertGreater(ACTIVITY_PRIORITY_RANK["done"], ACTIVITY_PRIORITY_RANK["working"])
        self.assertGreater(ACTIVITY_PRIORITY_RANK["working"], ACTIVITY_PRIORITY_RANK["idle"])
        self.assertEqual(UI_PROMPT_MODES, ("input", "pick", "confirm"))
        self.assertEqual(TUNNEL_STATES, ("active", "away", "orphaned", "stopped"))
        self.assertEqual(OWN_BLOCK_ACTIONS, ("take", "request", "disown"))
        self.assertEqual(
            RUNTIME_MODES,
            ("approval-required", "auto-accept-edits", "auto", "full-access"),
        )
        self.assertEqual(INTERACTION_MODES, ("default", "plan"))
        self.assertEqual(
            PERMISSION_DECISIONS,
            ("accept", "acceptForSession", "acceptAlways", "decline", "cancel"),
        )
        self.assertEqual(RESPONSE_CAPABILITIES, ("live", "message", "not_resumable"))
        self.assertEqual(len(COMMAND_TYPES), 18)
        for cmd in (
            "chat.send",
            "chat.cancel",
            "chat.permission",
            "chat.handoff",
            "chat.set_mode",
            "chat.set_model",
            "chat.compact",
            "chat.steer",
            "queue.enqueue",
            "queue.update",
            "queue.delete",
            "queue.move",
            "queue.clear",
            "queue.steer_now",
            "session.start",
            "session.stop",
            "session.adopt",
            "session.promote",
        ):
            self.assertIn(cmd, COMMAND_TYPES)
        self.assertIn("retired", COMMAND_STATUSES)
        self.assertIn("retired", EFFECT_STATUSES)
        self.assertIn("projection_update", CONTROL_FRAME_TYPES)
        # v2 frames preserved verbatim for backward compatibility
        for v2_frame in (
            "hello",
            "roster_snapshot",
            "roster_update",
            "projection_update",
            "queue_update",
            "command_receipt",
            "capabilities",
        ):
            self.assertIn(v2_frame, CONTROL_FRAME_TYPES)
        # v3 frames present
        for v3_frame in (
            "welcome",
            "pong",
            "session.bootstrap_ok",
            "term_input_ack",
            "seq_gap",
            "own_block_update",
            "undo_close_update",
            "activity_update",
            "ui_prompt",
            "ui_prompt_resolved",
            "layout_sync",
            "open_url",
            "term_pause",
            "term_resume",
        ):
            self.assertIn(v3_frame, CONTROL_FRAME_TYPES)

    def test_v42_session_projection_metadata_fields(self) -> None:
        proj = SessionProjection(
            session_key="10.0.0.1/kore-t-deadbeef",
            node_ip="10.0.0.1",
            name="kore-t-deadbeef",
            provider="claude",
            runtime="native-pty",
            live_cwd="/tmp/repo",
            detected_provider="claude",
            fg_process="claude",
            fg_pid=4242,
            bound_session_id="sess-abc",
            bound_transcript_path="/tmp/sess-abc.jsonl",
            binding_confidence="fd",
            first_prompt="Fix WebSocket disconnects",
            generated_title="WS Outbox Rebuild",
            title_source="llm",
        ).to_dict()
        self.assertEqual(proj["live_cwd"], "/tmp/repo")
        self.assertEqual(proj["detected_provider"], "claude")
        self.assertEqual(proj["fg_process"], "claude")
        self.assertEqual(proj["fg_pid"], 4242)
        self.assertEqual(proj["bound_session_id"], "sess-abc")
        self.assertEqual(proj["bound_transcript_path"], "/tmp/sess-abc.jsonl")
        self.assertEqual(proj["binding_confidence"], "fd")
        self.assertEqual(proj["first_prompt"], "Fix WebSocket disconnects")
        self.assertEqual(proj["generated_title"], "WS Outbox Rebuild")
        self.assertEqual(proj["title_source"], "llm")

    def test_v3_dataclasses_serialization(self) -> None:
        caps = ServerCapabilities().to_dict()
        self.assertTrue(caps["binary_frames"])
        self.assertTrue(caps["ws_term_input"])
        self.assertTrue(caps["since_seq_resume"])
        self.assertTrue(caps["audio_pcm"])

        act = ActivityRecord(
            session_key="10.0.0.1/kore-a",
            node_ip="10.0.0.1",
            name="kore-a",
            id="build/test",
            state="blocked",
            kind="permission",
            progress=50,
            app="claude",
            title="Allow?",
            msg="run tests",
            priority=100,
            updated_at=123.4,
        ).to_dict()
        self.assertEqual(act["state"], "blocked")
        self.assertEqual(act["priority"], 100)

        undo = UndoableEntry(undo_id="undo_1", node_ip="10.0.0.1", name="kore-a").to_dict()
        self.assertEqual(undo["undoable_for_secs"], 60)

        lay = WorkspaceLayoutSync(profile="default", revision=3, payload={"themeId": "merino-dark"}).to_dict()
        self.assertEqual(lay["revision"], 3)

        prm = UiPromptSpec(
            prompt_id="prm_1",
            mode="pick",
            title="Choose",
            options=[UiPromptOption(value="a", label="A")],
        ).to_dict()
        self.assertEqual(prm["options"][0]["value"], "a")

        tun = TunnelSpec(
            tunnel_id="tun_1",
            node_ip="10.0.0.2",
            direction="L",
            bind_host="127.0.0.1",
            bind_port=8080,
            target_host="127.0.0.1",
            target_port=3000,
        ).to_dict()
        self.assertEqual(tun["state"], "active")

    def test_provider_capabilities_serialization(self) -> None:
        caps = ProviderCapabilities(
            id="claude",
            label="Claude Code",
            supports_structured=True,
            supports_permissions=True,
            supports_feedback=True,
            supports_compact=True,
            supports_model_switch=True,
            supports_effort=True,
            supports_attachments=True,
            supports_questions=True,
            supported_runtime_modes=RUNTIME_MODES,
            reasoning_efforts=("low", "medium", "high", "max"),
            default_models=("claude-sonnet",),
        )
        d = caps.to_dict()
        self.assertTrue(d["supports_compact"])
        self.assertTrue(d["supports_model_switch"])
        self.assertTrue(d["supports_effort"])
        self.assertTrue(d["supports_attachments"])
        self.assertTrue(d["supports_questions"])
        self.assertEqual(d["supported_runtime_modes"], list(RUNTIME_MODES))
        self.assertEqual(d["reasoning_efforts"], ["low", "medium", "high", "max"])
        self.assertEqual(d["default_models"], ["claude-sonnet"])

    def test_validate_extended_command_payloads(self) -> None:
        send_p = validate_command_payload(
            "chat.send",
            {
                "text": "hello",
                "attachments": [{"kind": "image", "path": "/tmp/a.png"}],
                "model": "claude-sonnet",
                "effort": "high",
                "runtime_mode": "auto-accept-edits",
                "interaction_mode": "plan",
                "service_tier": "fast",
                "pane": "%1",
            },
        )
        self.assertEqual(send_p["text"], "hello")
        self.assertEqual(len(send_p["attachments"]), 1)
        self.assertEqual(send_p["model"], "claude-sonnet")
        self.assertEqual(send_p["effort"], "high")
        self.assertEqual(send_p["runtime_mode"], "auto-accept-edits")
        self.assertEqual(send_p["interaction_mode"], "plan")
        self.assertEqual(send_p["service_tier"], "fast")

        # Attachments alone are valid for chat.send
        att_only = validate_command_payload("chat.send", {"attachments": [{"path": "/tmp/img.png"}]})
        self.assertEqual(att_only["text"], "")
        self.assertEqual(len(att_only["attachments"]), 1)

        with self.assertRaises(ValueError):
            validate_command_payload("chat.send", {"text": "   "})

        perm_p = validate_command_payload(
            "chat.permission",
            {
                "request_id": "req-1",
                "decision": "accept",
                "feedback": "looks good",
                "answers": {"q1": "yes"},
                "interrupt": False,
                "pane": "%2",
            },
        )
        self.assertEqual(perm_p["feedback"], "looks good")
        self.assertEqual(perm_p["answers"], {"q1": "yes"})
        self.assertFalse(perm_p["interrupt"])
        self.assertEqual(perm_p["pane"], "%2")

        mode_p = validate_command_payload(
            "chat.set_mode",
            {"runtime_mode": "full-access", "interaction_mode": "plan"},
        )
        self.assertEqual(mode_p, {"runtime_mode": "full-access", "interaction_mode": "plan"})
        with self.assertRaises(ValueError):
            validate_command_payload("chat.set_mode", {})

        model_p = validate_command_payload(
            "chat.set_model",
            {"model": "gpt-5", "effort": "high", "service_tier": "priority"},
        )
        self.assertEqual(model_p, {"model": "gpt-5", "effort": "high", "service_tier": "priority"})
        with self.assertRaises(ValueError):
            validate_command_payload("chat.set_model", {})

        compact_p = validate_command_payload("chat.compact", {"instructions": "keep tests"})
        self.assertEqual(compact_p, {"instructions": "keep tests"})

        steer_p = validate_command_payload("chat.steer", {"text": "change course", "interrupt": True, "pane": "%3"})
        self.assertEqual(steer_p, {"text": "change course", "interrupt": True, "pane": "%3"})
        with self.assertRaises(ValueError):
            validate_command_payload("chat.steer", {"text": "   "})

        start_p = validate_command_payload(
            "session.start",
            {
                "cwd": "/tmp/work",
                "provider": "acp",
                "runtime": "structured",
                "binary": "/usr/local/bin/custom-agent",
                "extra_args": ["--flag", "1"],
                "env": {"CUSTOM_VAR": "abc"},
                "model": "m1",
                "effort": "medium",
                "runtime_mode": "auto",
                "interaction_mode": "default",
                "sandbox": "workspace-write",
                "profile_id": "prof-1",
            },
        )
        self.assertEqual(start_p["binary"], "/usr/local/bin/custom-agent")
        self.assertEqual(start_p["extra_args"], ["--flag", "1"])
        self.assertEqual(start_p["env"], {"CUSTOM_VAR": "abc"})
        self.assertEqual(start_p["profile_id"], "prof-1")

    def test_typescript_contracts_in_sync(self) -> None:
        ts_path = os.path.join(
            _ROOT, "src", "kore", "workbench", "web", "src", "lib", "contracts.generated.ts"
        )
        self.assertTrue(os.path.isfile(ts_path), "contracts.generated.ts missing")
        with open(ts_path, encoding="utf-8") as fh:
            current = fh.read()
        self.assertEqual(current, render_typescript_contracts())

    def test_default_keybindings_synced_with_web_ts(self) -> None:
        import re

        kb_path = os.path.join(
            _ROOT, "src", "kore", "workbench", "web", "src", "lib", "keybindings.ts"
        )
        self.assertTrue(os.path.isfile(kb_path), "keybindings.ts missing")
        with open(kb_path, encoding="utf-8") as fh:
            src = fh.read()

        # Extract DEFAULT_KEYBINDINGS array body
        m_arr = re.search(
            r"export const DEFAULT_KEYBINDINGS:\s*KeybindingDef\[\]\s*=\s*\[(.*?)\n\]",
            src,
            re.DOTALL,
        )
        self.assertIsNotNone(m_arr, "DEFAULT_KEYBINDINGS not found in keybindings.ts")
        arr_body = m_arr.group(1)

        ts_entries: list[dict[str, Any]] = []
        for obj_m in re.finditer(r"\{([^{}]+)\}", arr_body):
            block = obj_m.group(1)
            fields: dict[str, Any] = {}
            for km in re.finditer(r"(\w+)\s*:\s*(?:'((?:\\.|[^'])*)'|(true|false))", block):
                k = km.group(1)
                if km.group(2) is not None:
                    fields[k] = km.group(2).replace("\\'", "'")
                else:
                    fields[k] = km.group(3) == "true"
            if "id" in fields:
                ts_entries.append(fields)

        self.assertEqual(len(DEFAULT_KEYBINDINGS), 43)
        self.assertEqual(len(ts_entries), len(DEFAULT_KEYBINDINGS))
        for spec, ts_obj in zip(DEFAULT_KEYBINDINGS, ts_entries):
            self.assertIsInstance(spec, KeybindingSpec)
            self.assertEqual(spec.id, ts_obj["id"])
            self.assertEqual(spec.label, ts_obj["label"])
            self.assertEqual(spec.category, ts_obj["category"])
            self.assertEqual(spec.default_binding, ts_obj["defaultBinding"])
            self.assertEqual(spec.non_mac_default_binding, ts_obj.get("nonMacDefaultBinding", ""))
            self.assertEqual(spec.allow_in_input, bool(ts_obj.get("allowInInput", False)))
            self.assertEqual(spec.mode, ts_obj.get("mode", "normal"))

        # Verify RESIZE_KEY_MODE sync
        m_mode = re.search(
            r"export const RESIZE_KEY_MODE:\s*KeyModeDef\s*=\s*\{(.*?)\n\}",
            src,
            re.DOTALL,
        )
        self.assertIsNotNone(m_mode, "RESIZE_KEY_MODE not found in keybindings.ts")
        mode_body = m_mode.group(1)
        m_bindings = re.search(r"bindings:\s*\{([^{}]+)\}", mode_body, re.DOTALL)
        self.assertIsNotNone(m_bindings, "RESIZE_KEY_MODE.bindings not found")
        ts_resize_bindings: dict[str, str] = {}
        for bm in re.finditer(r"(?:'([^']+)'|(\w+))\s*:\s*'([^']+)'", m_bindings.group(1)):
            key = bm.group(1) if bm.group(1) is not None else bm.group(2)
            ts_resize_bindings[key] = bm.group(3)

        self.assertIsInstance(RESIZE_KEY_MODE, KeyModeSpec)
        self.assertIn(RESIZE_KEY_MODE, DEFAULT_KEY_MODES)
        self.assertEqual(RESIZE_KEY_MODE.id, "resize")
        self.assertEqual(RESIZE_KEY_MODE.label, "RESIZE MODE")
        self.assertTrue(RESIZE_KEY_MODE.exclusive)
        self.assertFalse(RESIZE_KEY_MODE.once)
        self.assertEqual(dict(RESIZE_KEY_MODE.bindings), ts_resize_bindings)


if __name__ == "__main__":
    unittest.main()
