"""Unit tests for host-local client telemetry store and secret scrubbing."""
from __future__ import annotations

import os
import tempfile
import unittest

from kore.telemetry import ClientTelemetryStore


class TestClientTelemetryStore(unittest.TestCase):
    def test_ingest_query_summary_and_secret_scrubbing(self) -> None:
        with tempfile.TemporaryDirectory(prefix="kore-tel-") as td:
            log_path = os.path.join(td, "telemetry.jsonl")
            store = ClientTelemetryStore(log_path=log_path, max_ring=100, max_log_bytes=256 * 1024)

            res = store.ingest_batch(
                {
                    "tab_id": "tab-mobile-1",
                    "client_id": "cli-1",
                    "app_version": "0.8.1",
                    "env": {
                        "is_mobile": True,
                        "viewport": "390x844",
                        "mobile_display_mode": "fit",
                        "ws_api": True,
                        "wb_token": "MUST_BE_STRIPPED",
                        "secret_key": "ALSO_STRIPPED",
                    },
                    "events": [
                        {"type": "client_boot", "ts": 1000, "data": {"online": True}},
                        {
                            "type": "ws_close",
                            "ts": 1500,
                            "data": {
                                "code": 1006,
                                "reason": "Disconnected Bearer abcdef1234567890",
                                "was_open": False,
                                "authorization": "strip-me",
                            },
                        },
                        {
                            "type": "term_fallback_sse",
                            "ts": 1600,
                            "data": {"reason": "ws_degraded", "wait_ms": 1200, "fast_path": False},
                        },
                        {
                            "type": "term_first_frame",
                            "ts": 1750,
                            "data": {"wire": "screen", "ttff_ms": 150},
                        },
                    ],
                },
                remote_addr="192.0.2.10",
                user_agent="Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)",
            )
            self.assertEqual(res, {"ok": True, "accepted": 4})
            self.assertTrue(os.path.isfile(log_path))
            self.assertEqual(os.stat(log_path).st_mode & 0o777, 0o600)

            with open(log_path, encoding="utf-8") as fh:
                raw_disk = fh.read()
            self.assertNotIn("MUST_BE_STRIPPED", raw_disk)
            self.assertNotIn("ALSO_STRIPPED", raw_disk)
            self.assertNotIn("strip-me", raw_disk)
            self.assertNotIn("abcdef1234567890", raw_disk)
            self.assertIn("<redacted>", raw_disk)

            q = store.query(limit=10, include_summary=True)
            self.assertTrue(q["ok"])
            self.assertEqual(q["count"], 4)
            summary = q["summary"]
            self.assertEqual(summary["by_type"]["term_fallback_sse"], 1)
            self.assertEqual(summary["avg_fallback_wait_ms"], 1200.0)
            self.assertEqual(summary["avg_ttff_ms_by_wire"]["screen"], 150.0)
            self.assertEqual(len(summary["clients"]), 1)
            self.assertTrue(summary["clients"][0]["mobile"])
            self.assertEqual(summary["clients"][0]["mobile_display_mode"], "fit")

            # Hydrate a fresh store instance from disk JSONL
            store2 = ClientTelemetryStore(log_path=log_path, max_ring=100)
            q2 = store2.query(event_type="term_fallback_sse", tab_id="tab-mobile-1")
            self.assertEqual(q2["count"], 1)
            self.assertEqual(q2["events"][0]["data"]["reason"], "ws_degraded")

    def test_rotation_at_max_log_bytes(self) -> None:
        with tempfile.TemporaryDirectory(prefix="kore-tel-rot-") as td:
            log_path = os.path.join(td, "telemetry.jsonl")
            store = ClientTelemetryStore(log_path=log_path, max_ring=50, max_log_bytes=64 * 1024)
            big_msg = "x" * 400
            for i in range(12):
                store.ingest_batch(
                    {
                        "tab_id": "t1",
                        "events": [{"type": "ws_error", "data": {"msg": f"{i}:{big_msg}"}} for _ in range(25)],
                    }
                )
            self.assertTrue(os.path.isfile(log_path + ".prev"))


if __name__ == "__main__":
    unittest.main()
