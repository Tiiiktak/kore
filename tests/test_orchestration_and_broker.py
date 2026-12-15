"""Comprehensive tests for ProjectionBroker, EventStore, Orchestrator, and Workbench Server."""
from __future__ import annotations

import http.client
import json
import os
import sqlite3
import sys
import tempfile
import threading
import time
import unittest
from unittest import mock

_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
_SRC = os.path.join(_ROOT, "src")
if _SRC not in sys.path:
    sys.path.insert(0, _SRC)

from kore.chat.event_store import (  # noqa: E402
    EventStore,
    _detect_fs_type,
    _is_network_fs,
    default_backup_path,
    default_db_path,
)
from kore.orchestration.broker import ProjectionBroker  # noqa: E402
from kore.orchestration.orchestrator import Orchestrator  # noqa: E402


class TestProjectionBrokerNonBlocking(unittest.TestCase):
    def test_slow_subscriber_does_not_stall_publish_and_is_evicted(self) -> None:
        broker = ProjectionBroker(replay_size=500, max_queue_size=16)
        unblock_slow = threading.Event()
        slow_entered = threading.Event()
        slow_drops: list[str] = []
        healthy_frames: list[dict] = []

        def slow_send(_frame: dict) -> bool:
            slow_entered.set()
            # Simulate a stalled socket blocking for up to 5 seconds
            unblock_slow.wait(5.0)
            return True

        slow_id = broker.subscribe(
            slow_send,
            max_queue_size=16,
            on_drop=slow_drops.append,
        )
        healthy_id = broker.subscribe(
            healthy_frames.append,
            max_queue_size=512,
        )

        try:
            # First frame puts the slow writer thread into its 5s blocking call
            broker.publish("projection_update", {"session_key": "10.0.0.1/kore-a", "n": 0})
            self.assertTrue(slow_entered.wait(1.0), "slow writer did not enter send_fn")

            # Publish 300 frames: MUST stay completely non-blocking (< 50ms) even while slow_send blocks
            t0 = time.monotonic()
            for i in range(1, 301):
                broker.publish("projection_update", {"session_key": "10.0.0.1/kore-a", "n": i})
            elapsed_ms = (time.monotonic() - t0) * 1000.0

            self.assertLess(
                elapsed_ms,
                50.0,
                f"300 publishes stalled ({elapsed_ms:.2f}ms) because of slow subscriber",
            )

            # Slow subscriber must have been evicted on overflow
            self.assertGreaterEqual(len(slow_drops), 1)
            self.assertEqual(slow_drops[0], "queue_full")

            # Healthy subscriber must receive all 301 frames in strict seq order
            self.assertTrue(broker.drain(timeout=2.0))
            self.assertEqual(len(healthy_frames), 301)
            self.assertEqual([f["n"] for f in healthy_frames], list(range(301)))
            seqs = [f["seq"] for f in healthy_frames]
            self.assertEqual(seqs, sorted(seqs))
            self.assertEqual(len(set(seqs)), 301)

            st = broker.stats()
            self.assertEqual(st["subscribers"], 1)
            self.assertEqual(st["total_published"], 301)
            self.assertGreaterEqual(st["total_dropped"], 1)
            self.assertEqual(st["seq"], 301)
        finally:
            unblock_slow.set()
            broker.unsubscribe(slow_id)
            broker.unsubscribe(healthy_id)

    def test_byte_budget_eviction_and_atomic_replay(self) -> None:
        broker = ProjectionBroker(replay_size=100)
        f1 = broker.publish_projection("10.0.0.1/kore-a", {"status": "idle"})
        f2 = broker.publish_queue("10.0.0.1/kore-a", "10.0.0.1", "kore-a", [{"id": "q1"}])
        f3 = broker.publish_command_receipt({"command_id": "c1", "status": "completed"})
        f4 = broker.publish_capabilities({"protocol_version": 2, "providers": {}})
        self.assertEqual([f1["seq"], f2["seq"], f3["seq"], f4["seq"]], [1, 2, 3, 4])

        # Subscribe atomically replaying after seq 1 -> gets 2, 3, 4 and then live seq 5
        got: list[dict] = []
        sub_id = broker.subscribe(got.append, replay_after_seq=1)
        try:
            f5 = broker.publish_projection("10.0.0.1/kore-a", {"status": "busy"})
            self.assertTrue(broker.drain(timeout=1.0))
            self.assertEqual([f["seq"] for f in got], [2, 3, 4, f5["seq"]])
        finally:
            broker.unsubscribe(sub_id)

        # Byte budget eviction
        unblock = threading.Event()
        entered = threading.Event()
        drops: list[str] = []

        def slow_cb(_frame: dict) -> bool:
            entered.set()
            unblock.wait(5.0)
            return True

        sub2 = broker.subscribe(slow_cb, max_queue_size=256, max_queue_bytes=2048, on_drop=drops.append)
        try:
            broker.publish("projection_update", {"blob": "x" * 100})
            self.assertTrue(entered.wait(1.0))
            for _ in range(5):
                broker.publish("projection_update", {"blob": "y" * 1000})
            self.assertIn("byte_budget_exceeded", drops)
        finally:
            unblock.set()
            broker.unsubscribe(sub2)


class TestEventStoreTieredAndRecovery(unittest.TestCase):
    def setUp(self) -> None:
        self._td = tempfile.TemporaryDirectory()
        self.root = self._td.name

    def tearDown(self) -> None:
        self._td.cleanup()

    def test_backup_and_auto_restore_on_missing_local_db(self) -> None:
        local_db = os.path.join(self.root, "local", "events.db")
        backup_db = os.path.join(self.root, "durable", "events.db.bak")

        store = EventStore(local_db, backup_path=backup_db, backup_interval_s=3600.0)
        try:
            store.ingest_batch(
                "10.0.0.1",
                "kore-s1",
                [{"id": "e1", "type": "user_message", "ts": 100.0, "text": "persist me"}],
                provider="claude",
                runtime="structured",
                status="idle",
            )
            self.assertTrue(store.backup_to(backup_db))
            self.assertTrue(os.path.isfile(backup_db))
        finally:
            store.close()

        # Simulate ephemeral local SSD wipe (delete DB + WAL/SHM files)
        for suffix in ("", "-wal", "-shm", "-journal"):
            p = local_db + suffix
            if os.path.exists(p):
                os.unlink(p)
        self.assertFalse(os.path.exists(local_db))

        # Startup auto-restores from verified backup_db
        restored = EventStore(local_db, backup_path=backup_db)
        try:
            self.assertTrue(restored.restored_from_backup)
            out = restored.read_events("10.0.0.1", "kore-s1")
            self.assertEqual(len(out["events"]), 1)
            self.assertEqual(out["events"][0]["text"], "persist me")
        finally:
            restored.close()

    def test_nfs_fstype_detection_and_truncate_journal_mode(self) -> None:
        mounts_file = os.path.join(self.root, "fake_mounts")
        nfs_dir = os.path.join(self.root, "remote_share")
        local_dir = os.path.join(self.root, "fast_ssd")
        os.makedirs(nfs_dir, exist_ok=True)
        os.makedirs(local_dir, exist_ok=True)
        real_nfs = os.path.realpath(nfs_dir)
        real_local = os.path.realpath(local_dir)
        with open(mounts_file, "w", encoding="utf-8") as fh:
            fh.write("/dev/sda1 / ext4 rw 0 0\n")
            fh.write(f"10.0.0.1:/export {real_nfs} nfs4 rw,nolock 0 0\n")
            fh.write(f"/dev/nvme0n1 {real_local} ext4 rw 0 0\n")

        self.assertEqual(_detect_fs_type(os.path.join(nfs_dir, "events.db"), mounts_path=mounts_file), "nfs4")
        self.assertTrue(_is_network_fs("nfs4"))
        self.assertTrue(_is_network_fs("gpfs"))
        self.assertTrue(_is_network_fs("lustre"))
        self.assertEqual(_detect_fs_type(os.path.join(local_dir, "events.db"), mounts_path=mounts_file), "ext4")
        self.assertFalse(_is_network_fs("ext4"))

        # NFS-mounted DB MUST use TRUNCATE + synchronous=FULL (2)
        nfs_store = EventStore(os.path.join(nfs_dir, "events.db"), mounts_path=mounts_file)
        try:
            self.assertTrue(nfs_store.is_network_fs)
            self.assertEqual(nfs_store.journal_mode, "TRUNCATE")
            conn = nfs_store._connect()
            jm = conn.execute("PRAGMA journal_mode").fetchone()[0]
            sync = conn.execute("PRAGMA synchronous").fetchone()[0]
            self.assertEqual(str(jm).lower(), "truncate")
            self.assertEqual(int(sync), 2)
        finally:
            nfs_store.close()

        # Local ext4 DB MUST use WAL
        local_store = EventStore(os.path.join(local_dir, "events.db"), mounts_path=mounts_file)
        try:
            self.assertFalse(local_store.is_network_fs)
            self.assertEqual(local_store.journal_mode, "WAL")
            jm = local_store._connect().execute("PRAGMA journal_mode").fetchone()[0]
            self.assertEqual(str(jm).lower(), "wal")
        finally:
            local_store.close()

    def test_default_db_path_precedence_and_backup_path(self) -> None:
        hot_root = os.path.join(self.root, "hot")
        state_home = os.path.join(self.root, "state")
        os.makedirs(hot_root, exist_ok=True)
        os.makedirs(state_home, exist_ok=True)
        mounts_file = os.path.join(self.root, "mounts")
        with open(mounts_file, "w", encoding="utf-8") as fh:
            fh.write("/dev/nvme0n1 / ext4 rw 0 0\n")

        with mock.patch.dict(
            os.environ,
            {
                "KORE_EVENTS_DB": "",
                "DSHOK_HOT_ROOT": hot_root,
                "KORE_STATE_HOME": state_home,
            },
            clear=False,
        ):
            os.environ.pop("KORE_EVENTS_DB_BACKUP", None)
            p = default_db_path(mounts_path=mounts_file)
            self.assertEqual(p, os.path.join(hot_root, "kore", "events.db"))
            bp = default_backup_path(p, mounts_path=mounts_file)
            self.assertEqual(bp, os.path.join(state_home, "events.db.bak"))

        custom_db = os.path.join(self.root, "override.db")
        with mock.patch.dict(os.environ, {"KORE_EVENTS_DB": custom_db}, clear=False):
            self.assertEqual(default_db_path(mounts_path=mounts_file), custom_db)

    def test_status_event_preservation_and_batched_ingest(self) -> None:
        db = os.path.join(self.root, "events.db")
        store = EventStore(db)
        try:
            batch = [
                {"id": f"msg-{i}", "type": "assistant_message", "ts": 100.0 + i, "text": f"line {i}"}
                for i in range(100)
            ]
            batch.append({
                "id": "st-meta-1",
                "type": "status",
                "ts": 250.0,
                "state": "busy",
                "runtime_mode": "auto-accept-edits",
                "interaction_mode": "plan",
                "model": "claude-sonnet",
                "effort": "high",
                "context_pct": 37,
            })
            res = store.ingest_batch("10.0.0.1", "kore-batch", batch, provider="claude")
            self.assertEqual(res["inserted"], 101)
            self.assertTrue(res["changed"])
            self.assertEqual(res["status"], "busy")

            proj = store.get_projection("10.0.0.1", "kore-batch")
            self.assertIsNotNone(proj)
            assert proj is not None
            self.assertEqual(proj["status"], "busy")
            self.assertEqual(proj["meta"]["runtime_mode"], "auto-accept-edits")
            self.assertEqual(proj["meta"]["interaction_mode"], "plan")
            self.assertEqual(proj["meta"]["model"], "claude-sonnet")
            self.assertEqual(proj["meta"]["effort"], "high")
            self.assertEqual(proj["meta"]["context_pct"], 37)

            # Status event is durably persisted in chat_events
            read = store.read_events("10.0.0.1", "kore-batch", limit=200)
            status_evs = [e for e in read["events"] if e.get("type") == "status"]
            self.assertEqual(len(status_evs), 1)
            self.assertEqual(status_evs[0]["id"], "st-meta-1")

            # Re-ingest same batch -> 0 inserts, 0 updates, changed=False
            res2 = store.ingest_batch("10.0.0.1", "kore-batch", batch, provider="claude")
            self.assertEqual(res2["inserted"], 0)
            self.assertEqual(res2["updated"], 0)
            self.assertFalse(res2["changed"])
        finally:
            store.close()

    def test_recover_stale_requests_annotates_response_capability(self) -> None:
        db = os.path.join(self.root, "events.db")
        dead_pid = 999999  # non-existent PID
        live_pid = os.getpid()

        store = EventStore(db)
        try:
            store.ingest_batch(
                "10.0.0.1",
                "kore-rec",
                [
                    {
                        "id": "perm-dead",
                        "type": "permission_request",
                        "request_id": "r-perm-1",
                        "owner_pid": dead_pid,
                        "response_capability": "live",
                        "ts": 100.0,
                    },
                    {
                        "id": "q-dead",
                        "type": "question",
                        "request_id": "r-q-1",
                        "owner_pid": dead_pid,
                        "response_capability": "live",
                        "ts": 101.0,
                    },
                    {
                        "id": "plan-dead",
                        "type": "plan_review",
                        "request_id": "r-plan-1",
                        "owner_pid": dead_pid,
                        "response_capability": "live",
                        "ts": 102.0,
                    },
                    {
                        "id": "perm-live",
                        "type": "permission_request",
                        "request_id": "r-perm-live",
                        "owner_pid": live_pid,
                        "response_capability": "live",
                        "ts": 103.0,
                    },
                    {
                        "id": "perm-resolved",
                        "type": "permission_request",
                        "request_id": "r-perm-done",
                        "owner_pid": dead_pid,
                        "response_capability": "live",
                        "resolved": True,
                        "ts": 104.0,
                    },
                ],
            )
            changed = store.recover_stale_requests(live_pids={live_pid})
            self.assertEqual(changed, 3)

            evs = {e["id"]: e for e in store.read_events("10.0.0.1", "kore-rec", limit=50)["events"]}
            self.assertEqual(evs["perm-dead"]["response_capability"], "not_resumable")
            self.assertEqual(evs["q-dead"]["response_capability"], "message")
            self.assertEqual(evs["plan-dead"]["response_capability"], "message")
            self.assertEqual(evs["perm-live"]["response_capability"], "live")
            self.assertEqual(evs["perm-resolved"]["response_capability"], "live")
        finally:
            store.close()


class TestOrchestratorCommandsAndIdempotency(unittest.TestCase):
    def setUp(self) -> None:
        self._td = tempfile.TemporaryDirectory()
        self.db = os.path.join(self._td.name, "events.db")
        self.store = EventStore(self.db)
        self.broker = ProjectionBroker()
        self.frames: list[dict] = []
        self.sub_id = self.broker.subscribe(self.frames.append)
        self.calls: list[tuple[str, str, str, dict, str]] = []
        self.roster_refreshes = 0

        def fake_exec(cmd_type: str, node_ip: str, name: str, payload: dict, who: str) -> dict:
            self.calls.append((cmd_type, node_ip, name, dict(payload), who))
            return {"ok": True, "echo_cmd": cmd_type, "payload": payload}

        def fake_roster() -> dict:
            self.roster_refreshes += 1
            return {
                "ok": True,
                "prefix": "kore-",
                "version": "1.0.0",
                "nodes": [],
                "sessions": [{"name": "kore-a", "rev": self.roster_refreshes}],
                "labels": {},
            }

        self.orch = Orchestrator(
            self.store,
            self.broker,
            fake_exec,
            roster_refresher=fake_roster,
            lane_ttl_s=1.0,
        )

    def tearDown(self) -> None:
        self.broker.unsubscribe(self.sub_id)
        self.store.close()
        self._td.cleanup()

    def test_idempotent_replay_for_new_chat_commands_and_permission_fields(self) -> None:
        cases = [
            ("chat.set_mode", {"runtime_mode": "full-access", "interaction_mode": "plan"}, "cid-mode-1"),
            ("chat.set_model", {"model": "claude-opus-4-6", "effort": "high", "service_tier": "fast"}, "cid-model-1"),
            ("chat.compact", {"instructions": "summarize errors"}, "cid-compact-1"),
            ("chat.steer", {"text": "focus on backend", "interrupt": True, "pane": "%2"}, "cid-steer-1"),
            (
                "chat.permission",
                {
                    "request_id": "req-42",
                    "decision": "accept",
                    "feedback": "approved with notes",
                    "answers": {"q1": "Option A"},
                    "pane": "%1",
                    "interrupt": False,
                },
                "cid-perm-1",
            ),
        ]

        for idx, (ctype, payload, cid) in enumerate(cases, start=1):
            r1 = self.orch.dispatch(ctype, "10.0.0.1", "kore-a", payload, command_id=cid, who="test")
            r2 = self.orch.dispatch(ctype, "10.0.0.1", "kore-a", payload, command_id=cid, who="test")
            self.assertTrue(r1["ok"])
            self.assertFalse(r1["receipt"]["idempotent_hit"])
            self.assertTrue(r2["ok"])
            self.assertTrue(r2["receipt"]["idempotent_hit"])
            self.assertEqual(len(self.calls), idx, f"{ctype} re-executed on idempotent replay")

        # Verify full payloads were forwarded verbatim
        perm_call = self.calls[-1]
        self.assertEqual(perm_call[0], "chat.permission")
        self.assertEqual(perm_call[3]["answers"], {"q1": "Option A"})
        self.assertEqual(perm_call[3]["feedback"], "approved with notes")
        self.assertEqual(perm_call[3]["pane"], "%1")
        self.assertFalse(perm_call[3]["interrupt"])

        # Projection reflects mode & model metadata
        proj = self.store.get_projection("10.0.0.1", "kore-a")
        self.assertIsNotNone(proj)
        assert proj is not None
        self.assertEqual(proj["meta"]["runtime_mode"], "full-access")
        self.assertEqual(proj["meta"]["interaction_mode"], "plan")
        self.assertEqual(proj["meta"]["model"], "claude-opus-4-6")
        self.assertEqual(proj["meta"]["effort"], "high")
        self.assertEqual(proj["meta"]["service_tier"], "fast")

    def test_lifecycle_commands_broadcast_roster_and_lane_pruning(self) -> None:
        r = self.orch.dispatch(
            "session.start",
            "10.0.0.1",
            "kore-new",
            {"provider": "acp", "binary": "/usr/bin/my-acp", "extra_args": ["--stdio"], "env": {"FOO": "1"}},
            command_id="cid-start-1",
        )
        self.assertTrue(r["ok"])
        self.assertEqual(self.roster_refreshes, 1)
        self.assertTrue(self.broker.drain(timeout=1.0))
        self.assertTrue(any(f["t"] == "roster_update" for f in self.frames))

        # Prune idle lane locks cleanly
        self.assertGreaterEqual(len(self.orch._lanes), 1)
        pruned = self.orch.prune_idle_lanes(max_idle_s=0.0)
        self.assertGreaterEqual(pruned, 1)
        self.assertEqual(len(self.orch._lanes), 0)


class TestWorkbenchServerEndpointsAndWsSplitBrain(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls._td = tempfile.TemporaryDirectory()
        cls._orig_env = {
            k: os.environ.get(k)
            for k in ("KORE_EVENTS_DB", "KORE_EVENTS_DB_BACKUP", "WB_TOKEN_FILE", "KORE_STATE_HOME")
        }
        os.environ["KORE_STATE_HOME"] = os.path.join(cls._td.name, "state")
        os.environ["KORE_EVENTS_DB"] = os.path.join(cls._td.name, "events.db")
        os.environ["KORE_EVENTS_DB_BACKUP"] = "0"
        os.environ["WB_TOKEN_FILE"] = os.path.join(cls._td.name, ".token")

        from kore.workbench import server as wb_server

        cls.srv_mod = wb_server
        cls.httpd = wb_server.Server(("127.0.0.1", 0), wb_server.Handler)
        cls.port = cls.httpd.server_address[1]
        cls.thread = threading.Thread(target=cls.httpd.serve_forever, daemon=True)
        cls.thread.start()

    @classmethod
    def tearDownClass(cls) -> None:
        cls.httpd.shutdown()
        cls.httpd.server_close()
        for k, v in cls._orig_env.items():
            if v is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = v
        cls._td.cleanup()

    def _req(self, method: str, path: str, body: dict | None = None) -> tuple[int, dict]:
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=5)
        headers = {"Authorization": f"Bearer {self.srv_mod.TOKEN}"}
        raw = b""
        if body is not None:
            raw = json.dumps(body).encode("utf-8")
            headers["Content-Type"] = "application/json"
        conn.request(method, path, body=raw if body is not None else None, headers=headers)
        resp = conn.getresponse()
        data = json.loads(resp.read().decode("utf-8"))
        conn.close()
        return resp.status, data

    def test_single_event_store_module_shared(self) -> None:
        import kore.chat.event_store as canonical_es

        self.assertIs(self.srv_mod.event_store_mod, canonical_es)
        self.assertIs(self.srv_mod.EventStore, canonical_es.EventStore)
        self.assertIsInstance(self.srv_mod.EVENT_STORE, canonical_es.EventStore)

    def test_start_endpoint_forwards_custom_binary_args_env_and_modes(self) -> None:
        captured: list[tuple] = []

        def fake_submit(verb, node_ip, name, **kwargs):
            captured.append((verb, node_ip, name, kwargs))
            return {"ok": True, "id": "job-1", "state": "queued"}

        with mock.patch.object(self.srv_mod.koreops, "submit", side_effect=fake_submit), \
             mock.patch.object(self.srv_mod, "_trigger_roster_broadcast") as mock_bcast:
            status, data = self._req(
                "POST",
                "/api/kore/start",
                {
                    "node_ip": "10.0.0.1",
                    "name": "kore-custom",
                    "confirm": "start:10.0.0.1:kore-custom",
                    "provider": "acp",
                    "runtime": "structured",
                    "binary": "/usr/local/bin/custom-agent",
                    "extra_args": ["--acp", "--debug"],
                    "env": {"MY_FLAG": "1"},
                    "model": "custom-model",
                    "effort": "high",
                    "permission_mode": "acceptEdits",
                    "runtime_mode": "auto-accept-edits",
                    "interaction_mode": "plan",
                    "sandbox": "workspace-write",
                    "profile_id": "prof-acp",
                },
            )

        self.assertEqual(status, 202)
        self.assertTrue(data["ok"])
        self.assertEqual(len(captured), 1)
        verb, nip, nm, kw = captured[0]
        self.assertEqual((verb, nip, nm), ("start", "10.0.0.1", "kore-custom"))
        self.assertEqual(kw["binary"], "/usr/local/bin/custom-agent")
        self.assertEqual(kw["extra_args"], ["--acp", "--debug"])
        self.assertEqual(kw["env"], {"MY_FLAG": "1"})
        self.assertEqual(kw["model"], "custom-model")
        self.assertEqual(kw["effort"], "high")
        self.assertEqual(kw["permission_mode"], "acceptEdits")
        self.assertEqual(kw["runtime_mode"], "auto-accept-edits")
        self.assertEqual(kw["interaction_mode"], "plan")
        self.assertEqual(kw["sandbox"], "workspace-write")
        self.assertEqual(kw["profile_id"], "prof-acp")
        mock_bcast.assert_called_once()

    def test_new_chat_http_endpoints_and_models(self) -> None:
        calls: list[tuple] = []

        def fake_set_mode(nip, nm, *, runtime_mode="", interaction_mode="", who=""):
            calls.append(("set_mode", nip, nm, runtime_mode, interaction_mode))
            return {"ok": True, "runtime_mode": runtime_mode, "interaction_mode": interaction_mode}

        def fake_set_model(nip, nm, *, model="", effort="", service_tier="", who=""):
            calls.append(("set_model", nip, nm, model, effort, service_tier))
            return {"ok": True, "model": model, "effort": effort, "service_tier": service_tier}

        def fake_compact(nip, nm, *, instructions="", who=""):
            calls.append(("compact", nip, nm, instructions))
            return {"ok": True}

        def fake_steer(nip, nm, text, *, interrupt=False, pane="", who=""):
            calls.append(("steer", nip, nm, text, interrupt, pane))
            return {"ok": True}

        def fake_models(nip, nm):
            return {"ok": True, "models": [{"id": "claude-sonnet"}, {"id": "claude-opus"}]}

        with mock.patch.object(self.srv_mod.koreops, "chat_set_mode", fake_set_mode, create=True), \
             mock.patch.object(self.srv_mod.koreops, "chat_set_model", fake_set_model, create=True), \
             mock.patch.object(self.srv_mod.koreops, "chat_compact", fake_compact, create=True), \
             mock.patch.object(self.srv_mod.koreops, "chat_steer", fake_steer, create=True), \
             mock.patch.object(self.srv_mod.koreops, "chat_models", fake_models, create=True):
            st, d = self._req(
                "POST",
                "/api/kore/chat/set_mode",
                {
                    "node_ip": "10.0.0.1",
                    "name": "kore-m",
                    "confirm": "chat-set_mode:10.0.0.1:kore-m",
                    "runtime_mode": "auto",
                    "interaction_mode": "plan",
                    "command_id": "http-mode-1",
                },
            )
            self.assertEqual(st, 200)
            self.assertTrue(d["ok"])

            st, d = self._req(
                "POST",
                "/api/kore/chat/set_model",
                {
                    "node_ip": "10.0.0.1",
                    "name": "kore-m",
                    "confirm": "chat-set_model:10.0.0.1:kore-m",
                    "model": "claude-opus",
                    "effort": "max",
                    "service_tier": "fast",
                    "command_id": "http-model-1",
                },
            )
            self.assertEqual(st, 200)
            self.assertTrue(d["ok"])

            st, d = self._req(
                "POST",
                "/api/kore/chat/compact",
                {
                    "node_ip": "10.0.0.1",
                    "name": "kore-m",
                    "confirm": "chat-compact:10.0.0.1:kore-m",
                    "instructions": "keep decisions",
                    "command_id": "http-compact-1",
                },
            )
            self.assertEqual(st, 200)
            self.assertTrue(d["ok"])

            st, d = self._req(
                "POST",
                "/api/kore/chat/steer",
                {
                    "node_ip": "10.0.0.1",
                    "name": "kore-m",
                    "confirm": "chat-steer:10.0.0.1:kore-m",
                    "text": "switch approach",
                    "interrupt": True,
                    "command_id": "http-steer-1",
                },
            )
            self.assertEqual(st, 200)
            self.assertTrue(d["ok"])

            st, d = self._req("GET", "/api/kore/chat/models?ip=10.0.0.1&name=kore-m")
            self.assertEqual(st, 200)
            self.assertTrue(d["ok"])
            self.assertEqual(len(d["models"]), 2)

        self.assertEqual([c[0] for c in calls], ["set_mode", "set_model", "compact", "steer"])

    def test_ws_chat_sub_cross_process_owner_pid_falls_back_to_delta_and_publishes_projection(self) -> None:
        """When structured session owner_pid != os.getpid(), _ws_chat_sub MUST NOT use in-process
        mgr.subscribe; it must poll chat_delta, ingest into EVENT_STORE, and publish projection."""
        mgr_subscribe_called = False

        class FakeMgr:
            def subscribe(self, _skey, _cb):
                nonlocal mgr_subscribe_called
                mgr_subscribe_called = True
                return lambda: None

        class FakeNodeRuntime:
            def _find_structured(self, full):
                # Session hosted in a different child process (write-agent)
                return {"name": full, "owner_pid": os.getpid() + 12345, "state": "busy"}

            def get_structured_manager(self):
                return FakeMgr()

        class FakeBridge:
            def _local_node_ip(self):
                return "10.0.0.1"

            def _load_node_runtime(self):
                return FakeNodeRuntime()

        stop = threading.Event()
        sent_frames: list[dict] = []
        proj_frames: list[dict] = []
        sub_id = self.srv_mod.BROKER.subscribe(proj_frames.append)

        def fake_send(obj: dict) -> bool:
            sent_frames.append(obj)
            if obj.get("t") == "chat_delta":
                stop.set()
            return True

        def fake_delta(nip, nm, *, offset=0, inode=0, after_seq=0, pane=""):
            return {
                "ok": True,
                "events": [
                    {
                        "id": "ev-xproc-1",
                        "seq": 1,
                        "type": "assistant_message",
                        "ts": time.time(),
                        "text": "from child process",
                    }
                ],
                "offset": 1,
                "inode": 0,
                "status": "idle",
                "provider": "claude",
                "runtime": "structured",
                "runtime_mode": "auto",
                "interaction_mode": "default",
                "model": "claude-sonnet",
                "transcript_bound": True,
            }

        handler = object.__new__(self.srv_mod.Handler)
        chat_subs = {"s1": {"stop": stop}}
        subs_mu = threading.Lock()

        try:
            with mock.patch.object(self.srv_mod.state_mod, "bridge", return_value=FakeBridge()), \
                 mock.patch.object(self.srv_mod.koreops, "chat_delta", side_effect=fake_delta):
                handler._ws_chat_sub(
                    "s1",
                    "10.0.0.1",
                    "kore-xproc",
                    "",
                    0,
                    0,
                    0,
                    stop,
                    chat_subs,
                    subs_mu,
                    fake_send,
                )

            self.assertFalse(mgr_subscribe_called, "MUST NOT attach in-process mgr.subscribe when owner_pid differs")
            delta_frames = [f for f in sent_frames if f.get("t") == "chat_delta"]
            self.assertEqual(len(delta_frames), 1)
            self.assertEqual(delta_frames[0]["events"][0]["id"], "ev-xproc-1")
            self.assertEqual(delta_frames[0]["runtime_mode"], "auto")
            self.assertEqual(delta_frames[0]["model"], "claude-sonnet")

            # Verify ingested into EVENT_STORE and broadcast via BROKER
            stored = self.srv_mod.EVENT_STORE.read_events("10.0.0.1", "kore-xproc")
            self.assertTrue(any(e["id"] == "ev-xproc-1" for e in stored["events"]))
            self.assertTrue(self.srv_mod.BROKER.drain(timeout=1.0))
            self.assertTrue(
                any(
                    f.get("t") == "projection_update" and f.get("session_key") == "10.0.0.1/kore-xproc"
                    for f in proj_frames
                )
            )
        finally:
            self.srv_mod.BROKER.unsubscribe(sub_id)


if __name__ == "__main__":
    unittest.main()
