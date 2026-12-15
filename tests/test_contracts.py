"""Unit tests for Kore wire contracts, capabilities, and payload validation."""
from __future__ import annotations

import os
import sys
import unittest

_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
_SRC = os.path.join(_ROOT, "src")
if _SRC not in sys.path:
    sys.path.insert(0, _SRC)

from kore.contracts.schema import (  # noqa: E402
    COMMAND_STATUSES,
    COMMAND_TYPES,
    CONTROL_FRAME_TYPES,
    EFFECT_STATUSES,
    INTERACTION_MODES,
    PERMISSION_DECISIONS,
    PROTOCOL_VERSION,
    RESPONSE_CAPABILITIES,
    RUNTIME_MODES,
    ProviderCapabilities,
    render_typescript_contracts,
    validate_command_payload,
)


class TestContracts(unittest.TestCase):
    def test_contract_enums_and_command_types(self) -> None:
        self.assertEqual(PROTOCOL_VERSION, 2)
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


if __name__ == "__main__":
    unittest.main()
