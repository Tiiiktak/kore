#!/usr/bin/env python3
"""L2 E2E tests for Kore 1:1 T3 parity architecture on a real isolated board."""
from __future__ import annotations

import os
import sys
import unittest
import uuid

E2E_DIR = os.path.dirname(os.path.abspath(__file__))
if E2E_DIR not in sys.path:
    sys.path.insert(0, E2E_DIR)

from sandbox import PREFIX, WS, board  # noqa: E402

sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(E2E_DIR)), "src"))
from kore.contracts.schema import PROTOCOL_VERSION  # noqa: E402

NODE = "127.0.0.1"


def confirm(verb: str, name: str) -> str:
    return f"{verb}:{NODE}:{PREFIX}{name}"


class TestArchitectureE2E(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls._ctx = board(extra_env={})
        cls.b = cls._ctx.__enter__()
        os.makedirs(os.path.join(cls.b.tmp, "work", "proj"), exist_ok=True)

    @classmethod
    def tearDownClass(cls) -> None:
        cls._ctx.__exit__(None, None, None)

    def test_01_capabilities_manifest_matches_t3_parity(self) -> None:
        status, data = self.b.get("/api/kore/capabilities")
        self.assertEqual(status, 200, data)
        self.assertEqual(data.get("protocol_version"), PROTOCOL_VERSION)
        providers = data.get("providers") or {}
        for pid in ("claude", "codex", "agy", "acp", "shell"):
            self.assertIn(pid, providers, f"missing provider {pid}")

        codex = providers["codex"]
        self.assertTrue(codex["supports_fork"])
        self.assertTrue(codex["supports_plan_mode"])
        self.assertTrue(codex["supports_active_steering"])
        self.assertTrue(codex["supports_compact"])
        self.assertIn("approval-required", codex["supported_runtime_modes"])
        self.assertIn("full-access", codex["supported_runtime_modes"])

        acp = providers["acp"]
        self.assertTrue(acp["supports_structured"])
        self.assertTrue(acp["supports_acp"])
        self.assertTrue(acp["supports_permissions"])

        claude = providers["claude"]
        self.assertTrue(claude["supports_plan_mode"])
        self.assertTrue(claude["supports_feedback"])
        self.assertTrue(claude["supports_questions"])
        self.assertFalse(claude["supports_active_steering"])

    def test_02_ws_control_handshake_and_idempotent_command_gateway(self) -> None:
        self.b.new_session("cmdsess", cwd=os.path.join(self.b.tmp, "work"), cmd="cat")
        ws = WS(self.b)
        self.assertEqual(ws.status, 101)
        try:
            ws.send_json({"t": "roster_sub", "after_seq": 0})
            frames = ws.collect(
                lambda fr: any(f.get("t") == "roster_snapshot" for f in fr)
                and any(f.get("t") == "capabilities" for f in fr),
                15,
            )
            types = {f.get("t") for f in frames}
            self.assertIn("roster_snapshot", types, frames)
            self.assertIn("capabilities", types, frames)

            cmd_id = f"e2e-{uuid.uuid4().hex}"
            full_name = PREFIX + "cmdsess"
            payload = {
                "command_id": cmd_id,
                "command_type": "queue.enqueue",
                "node_ip": NODE,
                "ip": NODE,
                "name": full_name,
                "confirm": f"command:queue.enqueue:{NODE}:{full_name}",
                "payload": {"text": "first queued prompt", "mode": "queue"},
            }
            s1, d1 = self.b.post("/api/kore/command", payload)
            self.assertEqual(s1, 200, d1)
            self.assertTrue(d1.get("ok"), d1)
            receipt1 = d1.get("receipt") or {}
            self.assertEqual(receipt1.get("command_id"), cmd_id)
            self.assertFalse(receipt1.get("idempotent_hit"))

            # Exact duplicate command_id must be idempotent
            s2, d2 = self.b.post("/api/kore/command", payload)
            self.assertEqual(s2, 200, d2)
            receipt2 = d2.get("receipt") or {}
            self.assertEqual(receipt2.get("command_id"), cmd_id)
            self.assertTrue(receipt2.get("idempotent_hit"), d2)

            # Queue should have exactly 1 item, not 2
            sq, dq = self.b.get(
                f"/api/kore/chat/queue?ip={NODE}&name={PREFIX}cmdsess"
            )
            self.assertEqual(sq, 200, dq)
            self.assertEqual(len(dq.get("items") or []), 1, dq)

            # Commands log endpoint should surface the command
            sc, dc = self.b.get(f"/api/kore/commands?ip={NODE}&name={PREFIX}cmdsess")
            self.assertEqual(sc, 200, dc)
            cmd_ids = [c.get("command_id") for c in (dc.get("commands") or [])]
            self.assertIn(cmd_id, cmd_ids, dc)

            # WS control stream should receive command_receipt / queue_update
            live = ws.collect(
                lambda fr: any(f.get("t") in ("command_receipt", "queue_update") for f in fr),
                10,
            )
            self.assertTrue(
                any(f.get("t") in ("command_receipt", "queue_update") for f in live),
                live,
            )
        finally:
            ws.close()

    def test_03_start_forwards_custom_binary_args_env_and_supports_acp(self) -> None:
        fake_acp = os.path.join(self.b.tmp, "bin", "custom-acp-agent")
        with open(fake_acp, "w", encoding="utf-8") as fh:
            fh.write(
                "#!/bin/sh\n"
                "echo \"ACP_READY FLAG=$CUSTOM_E2E_FLAG ARGS=$*\"\n"
                "exec cat\n"
            )
        os.chmod(fake_acp, 0o755)

        work = os.path.join(self.b.tmp, "work")
        s, d = self.b.post(
            "/api/kore/start",
            {
                "node_ip": NODE,
                "name": "acpcustom",
                "cwd": work,
                "provider": "acp",
                "runtime": "tmux",
                "binary": fake_acp,
                "extra_args": ["--mode", "stdio-test"],
                "env": {"CUSTOM_E2E_FLAG": "green42"},
                "confirm": confirm("start", "acpcustom"),
            },
        )
        self.assertIn(s, (200, 202), d)
        # kore_start in tmux mode types the launch command without pressing Enter
        self.b.wait_for(
            lambda: "CUSTOM_E2E_FLAG=green42" in self.b.capture("acpcustom")
            and "custom-acp-agent" in self.b.capture("acpcustom")
            and "--mode stdio-test" in self.b.capture("acpcustom"),
            timeout=15,
            what="typed custom ACP binary with extra_args and env in tmux pane",
        )
        # Send Enter to execute it and verify the live process sees the env + args
        si, di = self.b.post(
            "/api/kore/input",
            {
                "node_ip": NODE,
                "name": "acpcustom",
                "hex": "0d",
                "confirm": confirm("input", "acpcustom"),
                "echo": False,
            },
        )
        self.assertEqual(si, 200, di)
        self.b.wait_for(
            lambda: "ACP_READY FLAG=green42 ARGS=--mode stdio-test"
            in self.b.capture("acpcustom"),
            timeout=15,
            what="executed custom ACP binary output in tmux pane",
        )

    def test_04_t3_runtime_control_and_permission_endpoints_wired(self) -> None:
        self.b.new_session("ctrlsess", cwd=os.path.join(self.b.tmp, "work"), cmd="cat")

        # Permission endpoint accepts T3 canonical decisions + answers + feedback (must NOT 403)
        for decision in ("accept", "acceptForSession", "decline", "cancel"):
            sp, dp = self.b.post(
                "/api/kore/chat/permission",
                {
                    "ip": NODE,
                    "name": PREFIX + "ctrlsess",
                    "request_id": f"req-{decision}",
                    "decision": decision,
                    "feedback": "looks good",
                    "answers": {"q1": "Option A"},
                },
            )
            self.assertNotEqual(sp, 403, f"decision {decision} rejected with 403: {dp}")
            self.assertNotEqual(sp, 404, f"permission endpoint missing: {dp}")

        # Runtime control endpoints are mounted & do not 404
        s_mode, d_mode = self.b.post(
            "/api/kore/chat/set_mode",
            {
                "ip": NODE,
                "name": PREFIX + "ctrlsess",
                "runtime_mode": "auto-accept-edits",
                "interaction_mode": "plan",
            },
        )
        self.assertNotEqual(s_mode, 404, d_mode)
        self.assertIn(s_mode, (200, 202, 400, 502), d_mode)

        s_model, d_model = self.b.post(
            "/api/kore/chat/set_model",
            {
                "ip": NODE,
                "name": PREFIX + "ctrlsess",
                "model": "gpt-5.3-codex",
                "effort": "high",
            },
        )
        self.assertNotEqual(s_model, 404, d_model)

        s_compact, d_compact = self.b.post(
            "/api/kore/chat/compact",
            {"ip": NODE, "name": PREFIX + "ctrlsess"},
        )
        self.assertNotEqual(s_compact, 404, d_compact)

        s_models, d_models = self.b.get(
            f"/api/kore/chat/models?ip={NODE}&name={PREFIX}ctrlsess"
        )
        self.assertEqual(s_models, 200, d_models)

        s_proj, d_proj = self.b.get("/api/kore/projections")
        self.assertEqual(s_proj, 200, d_proj)
        self.assertIn("projections", d_proj)


if __name__ == "__main__":
    unittest.main()
