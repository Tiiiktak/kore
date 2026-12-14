"""Architecture tests: Typed Contracts drift guard, Capability-driven Providers, and Orchestrator/Broker."""
from __future__ import annotations

import os
import threading
import time

import pytest

from kore.chat.event_store import EventStore
from kore.contracts.schema import (
    PROTOCOL_VERSION,
    render_typescript_contracts,
    validate_command_payload,
)
from kore.orchestration import Orchestrator, ProjectionBroker
from kore.providers import create_default_registry


def test_typescript_contracts_are_in_sync_with_python_schema():
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    ts_path = os.path.join(
        root, "src", "kore", "workbench", "web", "src", "lib", "contracts.generated.ts"
    )
    assert os.path.isfile(ts_path), "contracts.generated.ts missing; run scripts/gen_contracts.py"
    current = open(ts_path, encoding="utf-8").read()
    expected = render_typescript_contracts()
    assert current == expected, (
        "contracts.generated.ts drifted from src/kore/contracts/schema.py — "
        "run `python3 scripts/gen_contracts.py`"
    )
    assert f"PROTOCOL_VERSION = {PROTOCOL_VERSION}" in current


def test_command_payload_validation():
    assert validate_command_payload("chat.send", {"text": "hi", "pane": "%1"}) == {
        "text": "hi",
        "pane": "%1",
    }
    with pytest.raises(ValueError):
        validate_command_payload("chat.send", {"text": "   "})
    with pytest.raises(ValueError):
        validate_command_payload("unknown.op", {})
    assert validate_command_payload("queue.move", {"item_id": "q1", "direction": "down"}) == {
        "item_id": "q1",
        "direction": "down",
    }


def test_provider_registry_capabilities_and_custom_profiles():
    reg = create_default_registry()
    assert reg.resolve_id("ducx") == "codex"
    assert reg.resolve_id("antigravity") == "agy"
    assert reg.resolve_id("opencode") == "acp"
    assert reg.detect_from_command("env HTTP_PROXY=x /usr/local/bin/ducx --yolo") == "codex"
    assert reg.detect_from_command("opencode acp") == "acp"

    manifest = reg.manifest(
        profiles=[
            {
                "id": "ducx-custom",
                "name": "DUCX Max",
                "driver": "codex",
                "binary": "/usr/local/bin/ducx",
                "default_runtime": "tmux",
                "default_view": "chat",
                "enabled": True,
            },
            {
                "id": "opencode-acp",
                "name": "OpenCode",
                "driver": "acp",
                "binary": "opencode",
                "args": ["acp"],
                "default_runtime": "structured",
                "default_view": "chat",
                "enabled": True,
            },
        ]
    ).to_dict()

    assert manifest["protocol_version"] == PROTOCOL_VERSION
    assert "claude" in manifest["providers"]
    assert "acp" in manifest["providers"]
    assert manifest["providers"]["acp"]["supports_acp"] is True
    assert manifest["providers"]["ducx-custom"]["label"] == "DUCX Max"
    assert manifest["providers"]["opencode-acp"]["supports_structured"] is True
    assert len(manifest["profiles"]) == 2


def test_projection_broker_dedup_and_replay():
    broker = ProjectionBroker(replay_size=50)
    received: list[dict] = []
    sub_id = broker.subscribe(received.append)
    try:
        f1 = broker.publish("projection_update", {"session_key": "10.0.0.1/kore-a", "projection": {}})
        f2 = broker.publish("queue_update", {"session_key": "10.0.0.1/kore-a", "items": []})
        assert f1["seq"] == 1 and f2["seq"] == 2
        assert len(received) == 2

        # Replay strictly after seq 1 -> only f2
        replay = broker.replay_since(1)
        assert [r["seq"] for r in replay] == [2]

        # Roster digest deduplicates identical sweeps
        r = {"ok": True, "prefix": "kore-", "version": "0.8.0", "nodes": [], "sessions": [], "labels": {}}
        assert broker.publish_roster(r) is True
        assert broker.publish_roster(r) is False
        assert broker.publish_roster({**r, "sessions": [{"name": "kore-a"}]}) is True
    finally:
        broker.unsubscribe(sub_id)
    assert broker.subscriber_count == 0


def test_orchestrator_idempotency_lane_serialization_and_restart_retirement(tmp_path):
    db = str(tmp_path / "events.db")
    store = EventStore(db)
    broker = ProjectionBroker()
    frames: list[dict] = []
    sub_id = broker.subscribe(frames.append)

    calls: list[tuple[str, str]] = []
    in_flight = 0
    max_concurrent = 0
    mu = threading.Lock()

    def fake_exec(cmd_type: str, node_ip: str, name: str, payload: dict, who: str) -> dict:
        nonlocal in_flight, max_concurrent
        with mu:
            in_flight += 1
            max_concurrent = max(max_concurrent, in_flight)
        time.sleep(0.03)
        calls.append((cmd_type, str(payload.get("text") or "")))
        with mu:
            in_flight -= 1
        return {"ok": True, "runtime": "structured"}

    try:
        orch = Orchestrator(store, broker, fake_exec)

        # 1) Idempotent command_id executes only once
        r1 = orch.dispatch("chat.send", "10.0.0.1", "kore-a", {"text": "hello"}, command_id="cmd-dup-1")
        r2 = orch.dispatch("chat.send", "10.0.0.1", "kore-a", {"text": "hello"}, command_id="cmd-dup-1")
        assert r1["ok"] is True
        assert r2["receipt"]["idempotent_hit"] is True
        assert len(calls) == 1

        # 2) Same-session concurrent dispatches serialize on the per-session lane (max_concurrent == 1)
        threads = [
            threading.Thread(
                target=orch.dispatch,
                args=("chat.send", "10.0.0.1", "kore-a", {"text": f"m{i}"}),
                kwargs={"command_id": f"cmd-seq-{i}"},
            )
            for i in range(4)
        ]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        assert max_concurrent == 1
        assert len(calls) == 5

        # 3) Queue state command + auto-dispatch on idle
        qres = orch.dispatch("queue.enqueue", "10.0.0.1", "kore-a", {"text": "queued follow-up"})
        assert qres["ok"] is True and len(qres["items"]) == 1
        assert any(f["t"] == "queue_update" for f in frames)

        assert orch.dispatch_next_queued_if_idle("10.0.0.1", "kore-a", status="busy", has_prompt=False) is False
        assert orch.dispatch_next_queued_if_idle("10.0.0.1", "kore-a", status="idle", has_prompt=False) is True
        assert store.list_queue("10.0.0.1", "kore-a") == []
        assert calls[-1] == ("queue.steer_now", "queued follow-up")

        # 4) Restart retires any pending/running outbox effects rather than replaying them
        rec, eff, hit = store.record_command_and_effect(
            command_id="cmd-inflight",
            command_type="chat.send",
            node_ip="10.0.0.1",
            name="kore-a",
            payload={"text": "in flight before crash"},
            effect_type="chat.send",
        )
        assert not hit and eff is not None
        store.mark_effect_running(eff["effect_id"], rec["command_id"])
        store.close()

        store_reopened = EventStore(db)
        try:
            retired = store_reopened.get_command("cmd-inflight")
            assert retired is not None
            assert retired["status"] == "retired"
        finally:
            store_reopened.close()
    finally:
        broker.unsubscribe(sub_id)
        store.close()
