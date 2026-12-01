#!/usr/bin/env python3
"""kore-bridge.load_registry(): an in-memory copy of sessions.json that a stalled
(NFS/GPFS) file can make stale, but can never make the caller wait on."""

import importlib.util
import json
import os
import threading
import time

HERE = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src", "kore")


def _bridge(tmp_path, name):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, "kore-bridge.py"))
    br = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(br)
    br.REGISTRY_FILE = str(tmp_path / "sessions.json")
    return br


def _write(path, data):
    with open(path, "w") as f:
        json.dump(data, f)


def test_missing_file_is_empty(tmp_path):
    br = _bridge(tmp_path, "t_reg_missing")
    assert br.load_registry() == {}


def test_picks_up_another_process_write_after_recheck(tmp_path):
    br = _bridge(tmp_path, "t_reg_recheck")
    br.REGISTRY_RECHECK_S = 0.05
    _write(br.REGISTRY_FILE, {"a": {"node_ip": "1.2.3.4"}})
    assert set(br.load_registry()) == {"a"}
    # another process (the write agent) rewrites the file
    time.sleep(0.01)
    _write(br.REGISTRY_FILE, {"a": {"node_ip": "1.2.3.4"}, "b": {"node_ip": "1.2.3.5"}})
    os.utime(br.REGISTRY_FILE, ns=(time.time_ns() + 10**9,) * 2)   # mtime moves even on coarse fs
    time.sleep(0.06)
    assert set(br.load_registry()) == {"a", "b"}


def test_register_is_visible_at_once_and_on_disk(tmp_path):
    br = _bridge(tmp_path, "t_reg_write")
    br.register("s1", "1.2.3.4", "/w", "worker")
    assert br.load_registry()["s1"]["cwd"] == "/w"
    with open(br.REGISTRY_FILE) as f:
        assert "s1" in json.load(f)
    br.unregister("s1")
    assert "s1" not in br.load_registry()


def test_returns_a_copy(tmp_path):
    br = _bridge(tmp_path, "t_reg_copy")
    _write(br.REGISTRY_FILE, {"a": {"cwd": "/x"}})
    br.load_registry()["a"]["cwd"] = "/mutated"
    assert br.load_registry()["a"]["cwd"] == "/x"


def test_stalled_file_does_not_block_caller(tmp_path):
    br = _bridge(tmp_path, "t_reg_stall")
    br.REGISTRY_RECHECK_S = 0.0
    br.REGISTRY_WAIT_S = 0.2
    _write(br.REGISTRY_FILE, {"a": {"node_ip": "1.2.3.4"}})
    assert set(br.load_registry()) == {"a"}

    gate = threading.Event()
    real_stat = os.stat

    def stalled_stat(p, *a, **k):
        if p == br.REGISTRY_FILE:
            gate.wait(10)                # the mount hangs
        return real_stat(p, *a, **k)

    br.os.stat = stalled_stat
    try:
        t0 = time.monotonic()
        assert set(br.load_registry()) == {"a"}   # stale copy, served fast
        assert set(br.load_registry()) == {"a"}   # still only one refresh in flight
        assert time.monotonic() - t0 < 1.0
    finally:
        gate.set()
        br.os.stat = real_stat


def test_wedged_refresh_is_abandoned_and_later_refresh_recovers(tmp_path):
    """A refresh parked forever in open() (dead mount) must not freeze the copy for good."""
    br = _bridge(tmp_path, "t_reg_wedge")
    br.REGISTRY_RECHECK_S = 0.0
    br.REGISTRY_WAIT_S = 0.1
    br.REGISTRY_STUCK_S = 0.3
    _write(br.REGISTRY_FILE, {"a": {"node_ip": "1.2.3.4"}})
    assert set(br.load_registry()) == {"a"}

    gate = threading.Event()
    real_stat = os.stat
    wedged = {"on": True}

    def stat(p, *a, **k):
        if p == br.REGISTRY_FILE and wedged["on"]:
            gate.wait(30)                   # the mount hangs "forever"
        return real_stat(p, *a, **k)

    br.os.stat = stat
    try:
        br.load_registry()                  # starts the wedged refresh
        wedged["on"] = False                # the mount heals; the old thread stays parked
        _write(br.REGISTRY_FILE, {"a": {"node_ip": "1.2.3.4"}, "b": {"node_ip": "1.2.3.5"}})
        os.utime(br.REGISTRY_FILE, ns=(time.time_ns() + 10**9,) * 2)
        time.sleep(0.4)                     # past REGISTRY_STUCK_S
        br.load_registry()                  # abandons the wedged thread, starts a new one
        time.sleep(0.2)
        assert set(br.load_registry()) == {"a", "b"}
    finally:
        gate.set()
        br.os.stat = real_stat
