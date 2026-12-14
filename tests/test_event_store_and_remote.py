"""Tests for SQLite EventStore, server-side NotificationEngine, and RemoteTunnelManager."""
from __future__ import annotations

import http.server
import json
import os
import socketserver
import threading
import time

import pytest

from kore.chat.event_store import EventStore
from kore.workbench.notifier import (
    NotificationEngine,
    _build_channel_request,
    _in_quiet_hours,
    sanitize_notification_config,
)
from kore.workbench.tunnel import RemoteTunnelManager, sanitize_remote_config


def test_event_store_ingest_projection_and_pagination(tmp_path):
    db = str(tmp_path / "events.db")
    store = EventStore(db, max_events_per_session=10)
    try:
        ev1 = {"id": "e1", "type": "user_message", "ts": 100.0, "text": "hello"}
        ev2 = {"id": "e2", "type": "assistant_message", "ts": 101.0, "text": "world"}
        ev3 = {"id": "e3", "type": "status", "ts": 102.0, "state": "idle"}  # skipped from event log

        res = store.ingest_batch(
            "10.0.0.1",
            "kore-demo",
            [ev1, ev2, ev3],
            provider="claude",
            runtime="tmux",
            provider_session_id="sid-1",
            status="idle",
            title="Demo",
        )
        assert res["inserted"] == 2
        assert res["event_count"] == 2
        assert res["last_seq"] >= 2

        # Re-ingesting identical events is idempotent
        res2 = store.ingest_batch(
            "10.0.0.1", "kore-demo", [ev1, ev2], status="busy", provider="claude",
        )
        assert res2["inserted"] == 0
        assert res2["event_count"] == 2
        assert res2["status"] == "busy"

        # Updating an event payload updates in place without duplicating
        ev2_updated = {"id": "e2", "type": "assistant_message", "ts": 103.0, "text": "world!"}
        store.ingest_batch("10.0.0.1", "kore-demo", [ev2_updated])

        page1 = store.read_events("10.0.0.1", "kore-demo", after_seq=0, limit=1)
        assert page1["ok"] is True
        assert len(page1["events"]) == 1
        assert page1["events"][0]["id"] == "e1"
        assert page1["has_more"] is True

        page2 = store.read_events("10.0.0.1", "kore-demo", after_seq=page1["last_seq"], limit=5)
        assert len(page2["events"]) == 1
        assert page2["events"][0]["text"] == "world!"
        assert page2["has_more"] is False

        proj = store.get_projection("10.0.0.1", "kore-demo")
        assert proj is not None
        assert proj["provider"] == "claude"
        assert proj["provider_session_id"] == "sid-1"
        assert proj["title"] == "Demo"
        assert store.stats()["events_total"] == 2
    finally:
        store.close()


def test_event_store_queue_lifecycle_and_recovery(tmp_path):
    db = str(tmp_path / "events.db")
    store = EventStore(db)
    try:
        q1 = store.enqueue("10.0.0.1", "kore-a", "first step")
        q2 = store.enqueue("10.0.0.1", "kore-a", "second step")
        q3 = store.enqueue("10.0.0.1", "kore-a", "third step")

        items = store.list_queue("10.0.0.1", "kore-a")
        assert [i["id"] for i in items] == [q1["id"], q2["id"], q3["id"]]

        # Reorder q3 up -> q1, q3, q2
        moved = store.move_queued("10.0.0.1", "kore-a", q3["id"], "up")
        assert [i["id"] for i in moved] == [q1["id"], q3["id"], q2["id"]]

        # Update text
        upd = store.update_queued(q3["id"], text="third edited")
        assert upd is not None and upd["text"] == "third edited"

        # Claim next pending (q1); second claim returns None while q1 is dispatching
        c1 = store.claim_next_pending("10.0.0.1", "kore-a")
        assert c1 is not None and c1["id"] == q1["id"] and c1["status"] == "dispatching"
        assert store.claim_next_pending("10.0.0.1", "kore-a") is None

        # Simulate crash recovery on reopen: dispatching -> pending
        store.close()
        store2 = EventStore(db)
        try:
            recovered = store2.list_queue("10.0.0.1", "kore-a")
            assert recovered[0]["id"] == q1["id"]
            assert recovered[0]["status"] == "pending"

            c1_again = store2.claim_next_pending("10.0.0.1", "kore-a")
            assert c1_again is not None
            done = store2.mark_dispatched(c1_again["id"], ok=True)
            assert done is not None and done["status"] == "dispatched"

            assert store2.delete_queued(q2["id"]) is True
            rem = store2.list_queue("10.0.0.1", "kore-a")
            assert [i["id"] for i in rem] == [q3["id"]]
            assert store2.clear_queue("10.0.0.1", "kore-a") == 1
            assert store2.list_queue("10.0.0.1", "kore-a") == []
        finally:
            store2.close()
    finally:
        store.close()


def test_notifier_payloads_quiet_hours_and_webhook_delivery():
    import datetime

    assert _in_quiet_hours("23:00-08:00", datetime.datetime(2026, 1, 1, 23, 30)) is True
    assert _in_quiet_hours("23:00-08:00", datetime.datetime(2026, 1, 1, 7, 15)) is True
    assert _in_quiet_hours("23:00-08:00", datetime.datetime(2026, 1, 1, 14, 0)) is False
    assert _in_quiet_hours("01:00-05:00", datetime.datetime(2026, 1, 1, 3, 0)) is True

    # Build payload shapes for Infoflow, Bark, ntfy, Feishu
    for kind in ("infoflow", "feishu", "dingtalk", "bark", "ntfy", "webhook"):
        url, data, headers = _build_channel_request(
            {"id": "c1", "name": kind, "kind": kind, "url": "http://127.0.0.1/hook", "group_id": "12345"},
            event="waiting",
            title="[Kore] test",
            body="waiting for approval",
            link="http://127.0.0.1:8198/?session=10.0.0.1/kore-a",
            meta={"node_ip": "10.0.0.1", "session": "kore-a"},
        )
        assert url == "http://127.0.0.1/hook"
        assert len(data) > 0
        assert isinstance(headers, dict)

    # Real local HTTP delivery test
    received: list[dict] = []

    class _HookHandler(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            ln = int(self.headers.get("Content-Length", "0"))
            raw = self.rfile.read(ln)
            received.append({"path": self.path, "body": json.loads(raw.decode("utf-8"))})
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b'{"ok":true}')

        def log_message(self, fmt, *args):
            pass

    srv = socketserver.TCPServer(("127.0.0.1", 0), _HookHandler)
    port = srv.server_address[1]
    t = threading.Thread(target=srv.serve_forever, daemon=True)
    t.start()
    try:
        cfg = sanitize_notification_config({
            "enabled": True,
            "events": {"waiting": True, "done": True, "error": True},
            "cooldown_s": 60,
            "channels": [
                {"id": "ch1", "name": "Infoflow", "kind": "infoflow", "enabled": True,
                 "url": f"http://127.0.0.1:{port}/infoflow", "group_id": "8888"},
            ],
        })
        eng = NotificationEngine()
        # First roster seeds only -> 0 fired
        r1 = {"ok": True, "prefix": "kore-", "sessions": [
            {"node_ip": "10.0.0.1", "name": "kore-a", "state": "waiting", "state_since": 100},
        ]}
        assert eng.process_roster(r1, cfg) == 0
        # New stretch -> fires
        r2 = {"ok": True, "prefix": "kore-", "sessions": [
            {"node_ip": "10.0.0.1", "name": "kore-a", "state": "waiting", "state_since": 200},
        ]}
        assert eng.process_roster(r2, cfg, base_url="https://kore.example.com") == 1
        # Wait briefly for async thread
        deadline = time.time() + 3.0
        while not received and time.time() < deadline:
            time.sleep(0.05)
        assert len(received) == 1
        assert received[0]["body"]["message"]["header"]["toid"] == [8888]
        assert "kore.example.com" in received[0]["body"]["message"]["body"][0]["content"]
        # Cooldown blocks immediate re-fire even on new state_since
        r3 = {"ok": True, "prefix": "kore-", "sessions": [
            {"node_ip": "10.0.0.1", "name": "kore-a", "state": "done", "state_since": 205},
        ]}
        assert eng.process_roster(r3, cfg) == 0
    finally:
        srv.shutdown()
        srv.server_close()


def test_tunnel_config_and_single_use_pairing():
    cfg = sanitize_remote_config({
        "mode": "ssh_reverse",
        "ssh_target": "-oProxyCommand=bad",  # rejected leading dash
        "ssh_port": 2222,
        "ssh_remote_port": 18198,
        "ssh_public_url": "https://jump.example.com:18198/",
    })
    assert cfg["ssh_target"] == ""
    assert cfg["ssh_port"] == 2222
    assert cfg["ssh_public_url"] == "https://jump.example.com:18198"

    mgr = RemoteTunnelManager(8198)
    pair = mgr.mint_pair_code(cfg, ttl_s=60)
    assert pair["ok"] is True
    assert pair["pair_url"].startswith("https://jump.example.com:18198/pair/")
    code = pair["code"]
    # Single-use redeem
    assert mgr.redeem_pair_code(code) is True
    assert mgr.redeem_pair_code(code) is False
