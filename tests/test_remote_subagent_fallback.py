"""Unit tests for remote-node 404 fallback of subagent discovery and chat_subagent_history."""
from __future__ import annotations

import json
import os
import subprocess
import sys
import time
import urllib.error
from pathlib import Path
from typing import Any

import pytest

_SRC = str(Path(__file__).resolve().parents[1] / "src")
if _SRC not in sys.path:
    sys.path.insert(0, _SRC)

from kore import koreops


def _write_jsonl(path: Path, records: list[dict[str, Any]]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8") as fh:
        for rec in records:
            fh.write(json.dumps(rec, ensure_ascii=False) + "\n")


def _write_json(path: Path, data: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")


class FakeOldAgentBridge:
    """Simulates a remote node running an older kore-agent whose POST /runtime returns 404."""

    def __init__(
        self,
        *,
        fake_home: Path,
        fake_rt: Path,
        tmp_path: Path,
        return_404_dict: bool = False,
        status_code: int = 404,
    ) -> None:
        self.fake_home = fake_home
        self.fake_rt = fake_rt
        self.tmp_path = tmp_path
        self.return_404_dict = return_404_dict
        self.status_code = status_code
        self.runtime_ops: list[str] = []
        self.sh_calls: list[str] = []

    def validate_ip(self, _ip: str) -> None:
        return None

    def node_runtime_call(
        self,
        ip: str,
        op: str,
        _params: dict[str, Any],
        _timeout: int = 30,
    ) -> dict[str, Any]:
        self.runtime_ops.append(op)
        if self.return_404_dict:
            return {"ok": False, "error": f"HTTPError: HTTP Error {self.status_code}: Not Found"}
        raise urllib.error.HTTPError(
            f"http://{ip}:7701/runtime?op={op}",
            self.status_code,
            "Not Found" if self.status_code == 404 else "Internal Server Error",
            {},
            None,
        )

    def sh(self, _ip: str, cmd: str, timeout: int = 25) -> dict[str, Any]:
        self.sh_calls.append(cmd)
        env = dict(os.environ)
        env["HOME"] = str(self.fake_home)
        env["KORE_RUNTIME_DIR"] = str(self.fake_rt)
        env["TMUX_TMPDIR"] = str(self.tmp_path / "no-tmux")
        r = subprocess.run(
            cmd,
            shell=True,
            capture_output=True,
            text=True,
            timeout=timeout,
            env=env,
        )
        return {"stdout": r.stdout, "stderr": r.stderr, "rc": r.returncode}


def test_probe_script_compiles_and_respects_max_arg_strlen():
    compile(koreops._REMOTE_CHAT_PROBE_SCRIPT, "<_REMOTE_CHAT_PROBE_SCRIPT>", "exec")
    cmd = koreops._remote_chat_probe_cmd(
        {
            "op": "chat_subagent_history",
            "session": "kore-1",
            "agent_id": "sub-agent-01",
            "limit": 80,
        }
    )
    script_bytes = len(koreops._REMOTE_CHAT_PROBE_SCRIPT.encode("utf-8"))
    cmd_bytes = len(cmd.encode("utf-8"))
    # Linux MAX_ARG_STRLEN is 128 KiB (131072 bytes); stay comfortably below it.
    assert script_bytes < 96 * 1024, f"probe script too large: {script_bytes} bytes"
    assert cmd_bytes < 96 * 1024, f"probe cmd too large: {cmd_bytes} bytes"


def test_runtime_call_does_not_swallow_non_404_errors(tmp_path: Path):
    br = FakeOldAgentBridge(
        fake_home=tmp_path / "home",
        fake_rt=tmp_path / "rt",
        tmp_path=tmp_path,
        status_code=500,
    )
    with pytest.raises(urllib.error.HTTPError) as exc_info:
        koreops._runtime_call(
            br,
            "10.0.0.2",
            "chat_subagent_history",
            {"session": "kore-1", "agent_id": "sub-1"},
        )
    assert exc_info.value.code == 500
    assert br.sh_calls == []


def test_claude_remote_404_subagents_and_sidechain_pagination(tmp_path: Path):
    fake_home = tmp_path / "home"
    fake_rt = tmp_path / "rt"
    proj_dir = fake_home / ".claude" / "projects" / "-work-demo"
    main_sid = "aaaa1111-2222-3333-4444-555566667777"
    main_path = proj_dir / f"{main_sid}.jsonl"
    sub_dir = proj_dir / main_sid / "subagents"

    _write_jsonl(
        main_path,
        [
            {
                "type": "user",
                "uuid": "u-main-1",
                "timestamp": "2026-12-06T09:00:00Z",
                "message": {"role": "user", "content": "delegate work"},
            },
            {
                "type": "assistant",
                "uuid": "a-main-1",
                "timestamp": "2026-12-06T09:00:02Z",
                "message": {"id": "m-main-1", "content": [{"type": "text", "text": "spawned subagents"}]},
            },
        ],
    )

    # Subagent alpha: completed, with meta.json, isSidechain=True on every record, 4 renderable events + usage
    alpha_path = sub_dir / "agent-sub-alpha.jsonl"
    _write_jsonl(
        alpha_path,
        [
            {
                "type": "user",
                "isSidechain": True,
                "uuid": "sa-u1",
                "timestamp": "2026-12-06T09:00:03Z",
                "message": {"role": "user", "content": "audit module A"},
            },
            {
                "type": "assistant",
                "isSidechain": True,
                "uuid": "sa-a1",
                "timestamp": "2026-12-06T09:00:04Z",
                "message": {
                    "id": "sa-m1",
                    "stop_reason": "tool_use",
                    "content": [
                        {
                            "type": "tool_use",
                            "id": "tu-1",
                            "name": "Read",
                            "input": {"file_path": "/work/demo/app.py"},
                        }
                    ],
                },
            },
            {
                "type": "user",
                "isSidechain": True,
                "uuid": "sa-u2",
                "timestamp": "2026-12-06T09:00:05Z",
                "message": {
                    "role": "user",
                    "content": [
                        {"type": "tool_result", "tool_use_id": "tu-1", "content": "print('ok')"}
                    ],
                },
            },
            {
                "type": "assistant",
                "isSidechain": True,
                "uuid": "sa-a2",
                "timestamp": "2026-12-06T09:00:06Z",
                "message": {
                    "id": "sa-m2",
                    "stop_reason": "end_turn",
                    "usage": {
                        "input_tokens": 1200,
                        "cache_read_input_tokens": 300,
                        "cache_creation_input_tokens": 50,
                        "output_tokens": 80,
                    },
                    "content": [{"type": "text", "text": "module A looks clean"}],
                },
            },
            {
                "type": "assistant",
                "isSidechain": True,
                "uuid": "sa-a3",
                "timestamp": "2026-12-06T09:00:07Z",
                "message": {
                    "id": "sa-m3",
                    "stop_reason": "end_turn",
                    "content": [{"type": "text", "text": "final summary complete"}],
                },
            },
        ],
    )
    _write_json(
        sub_dir / "agent-sub-alpha.meta.json",
        {
            "name": "Code Reviewer",
            "agentType": "Explore",
            "description": "Audit module A",
            "model": "sonnet",
            "color": "blue",
            "teamName": "review-team",
        },
    )

    # Subagent beta: recently modified, ending with tool_use -> state == "working"
    beta_path = sub_dir / "agent-sub-beta.jsonl"
    _write_jsonl(
        beta_path,
        [
            {
                "type": "assistant",
                "isSidechain": True,
                "uuid": "sb-a1",
                "timestamp": "2026-12-06T09:00:08Z",
                "message": {
                    "id": "sb-m1",
                    "stop_reason": "tool_use",
                    "content": [
                        {"type": "tool_use", "id": "tu-b1", "name": "Bash", "input": {"command": "pytest"}}
                    ],
                },
            }
        ],
    )
    now = time.time()
    os.utime(str(alpha_path), (now - 60, now - 60))
    os.utime(str(beta_path), (now, now))

    # Direct-named subagent file (<agent_id>.jsonl without agent- prefix)
    direct_path = sub_dir / "direct-worker.jsonl"
    _write_jsonl(
        direct_path,
        [
            {
                "type": "assistant",
                "isSidechain": True,
                "uuid": "sd-a1",
                "timestamp": "2026-12-06T09:00:09Z",
                "message": {"id": "sd-m1", "content": [{"type": "text", "text": "direct file ok"}]},
            }
        ],
    )

    # Hook binding for remote session kore-rem1
    _write_json(
        fake_rt / "agent-state" / "kore-rem1.json",
        {
            "state": "idle",
            "provider": "claude",
            "transcript_path": str(main_path),
            "cwd": "/work/demo",
        },
    )

    br = FakeOldAgentBridge(fake_home=fake_home, fake_rt=fake_rt, tmp_path=tmp_path)

    # 1. chat_history returns subagents discovered on remote node
    hist = koreops._runtime_call(
        br, "10.0.0.2", "chat_history", {"session": "kore-rem1", "limit": 20}
    )
    assert hist["ok"] is True, hist
    assert hist["provider"] == "claude"
    assert hist["transcript_bound"] is True
    subs = {s["agent_id"]: s for s in hist.get("subagents") or []}
    assert set(subs.keys()) == {"sub-alpha", "sub-beta"}
    assert subs["sub-alpha"]["label"] == "Code Reviewer"
    assert subs["sub-alpha"]["agent_type"] == "Explore"
    assert subs["sub-alpha"]["description"] == "Audit module A"
    assert subs["sub-alpha"]["model"] == "sonnet"
    assert subs["sub-alpha"]["color"] == "blue"
    assert subs["sub-alpha"]["team_name"] == "review-team"
    assert subs["sub-alpha"]["state"] == "completed"
    assert subs["sub-alpha"]["has_transcript"] is True
    assert subs["sub-alpha"]["size"] > 0
    assert subs["sub-beta"]["state"] == "working"
    assert subs["sub-beta"]["label"] == "sub-beta"
    # Newest-first ordering: beta (mtime=now) before alpha (mtime=now-60)
    assert [s["agent_id"] for s in hist["subagents"]] == ["sub-beta", "sub-alpha"]

    # 2. chat_delta also forwards updated subagents list
    gamma_path = sub_dir / "agent-sub-gamma.jsonl"
    _write_jsonl(
        gamma_path,
        [
            {
                "type": "result",
                "isSidechain": True,
                "uuid": "sg-r1",
                "timestamp": "2026-12-06T09:00:10Z",
                "result": "done",
            }
        ],
    )
    delta = koreops._runtime_call(
        br,
        "10.0.0.2",
        "chat_delta",
        {"session": "kore-rem1", "offset": hist["end_offset"], "inode": hist["inode"]},
    )
    assert delta["ok"] is True, delta
    delta_ids = {s["agent_id"] for s in delta.get("subagents") or []}
    assert {"sub-alpha", "sub-beta", "sub-gamma"}.issubset(delta_ids)

    # 3. chat_subagent_history parses isSidechain=True records & paginates cleanly
    page1 = koreops._runtime_call(
        br,
        "10.0.0.2",
        "chat_subagent_history",
        {"session": "kore-rem1", "agent_id": "sub-alpha", "limit": 2},
    )
    assert page1["ok"] is True, page1
    assert page1["provider"] == "claude"
    assert page1["agent_id"] == "sub-alpha"
    assert page1["session_id"] == "kore-rem1"
    assert page1["has_more"] is True
    assert isinstance(page1["next_before_offset"], int) and page1["next_before_offset"] > 0
    assert page1["context_tokens"] == 1550
    p1_texts = [e.get("text") for e in page1["events"] if e.get("type") == "assistant_message"]
    assert p1_texts == ["module A looks clean", "final summary complete"]

    page2 = koreops._runtime_call(
        br,
        "10.0.0.2",
        "chat_subagent_history",
        {
            "session": "kore-rem1",
            "agent_id": "sub-alpha",
            "limit": 10,
            "before_offset": page1["next_before_offset"],
        },
    )
    assert page2["ok"] is True, page2
    assert page2["has_more"] is False
    assert page2["next_before_offset"] is None
    p2_types = [e.get("type") for e in page2["events"]]
    assert "user_message" in p2_types
    assert "tool_start" in p2_types
    assert "tool_result" in p2_types
    # Zero overlap with page1
    p1_ids = {e["id"] for e in page1["events"]}
    p2_ids = {e["id"] for e in page2["events"]}
    assert p1_ids.isdisjoint(p2_ids)

    # 4. Also resolves prefixed agent-<id> and direct <agent_id>.jsonl
    prefixed = koreops._runtime_call(
        br,
        "10.0.0.2",
        "chat_subagent_history",
        {"session": "kore-rem1", "agent_id": "agent-sub-alpha", "limit": 10},
    )
    assert prefixed["ok"] is True and len(prefixed["events"]) > 0

    direct = koreops._runtime_call(
        br,
        "10.0.0.2",
        "chat_subagent_history",
        {"session": "kore-rem1", "agent_id": "direct-worker", "limit": 10},
    )
    assert direct["ok"] is True
    assert any(e.get("text") == "direct file ok" for e in direct["events"])

    # 5. Missing subagent returns clean ok=False error
    missing = koreops._runtime_call(
        br,
        "10.0.0.2",
        "chat_subagent_history",
        {"session": "kore-rem1", "agent_id": "does-not-exist"},
    )
    assert missing["ok"] is False
    assert "not found" in missing["error"].lower()


def test_agy_remote_404_subagents_and_transcript_full_preference(tmp_path: Path):
    fake_home = tmp_path / "home"
    fake_rt = tmp_path / "rt"
    brain_root = fake_home / ".gemini" / "antigravity-cli" / "brain"

    main_cid = "main-conv-1111"
    sub_ok = "sub-conv-2222"
    sub_fail = "sub-conv-3333"
    sub_work = "sub-conv-4444"
    sub_idle = "sub-conv-5555"

    main_path = brain_root / main_cid / ".system_generated" / "logs" / "transcript_full.jsonl"
    _write_jsonl(
        main_path,
        [
            {
                "step_index": 1,
                "type": "USER_INPUT",
                "timestamp": "2026-12-06T10:00:00Z",
                "content": "run parallel checks",
            },
            {
                "step_index": 2,
                "type": "PLANNER_RESPONSE",
                "timestamp": "2026-12-06T10:00:01Z",
                "tool_calls": [
                    {
                        "id": "tc-1",
                        "name": "invoke_subagent",
                        "args": {
                            "TypeName": '"research"',
                            "Role": '"Schema Auditor"',
                            "Model": '"flash"',
                            "Prompt": '"Audit event schemas."',
                        },
                    },
                    {
                        "id": "tc-2",
                        "name": "invoke_subagent",
                        "args": {
                            "TypeName": '"self"',
                            "Role": '"Failing Worker"',
                            "Model": '"pro"',
                            "Prompt": '"Run failing check."',
                        },
                    },
                    {
                        "id": "tc-3",
                        "name": "invoke_subagent",
                        "args": {
                            "TypeName": '"self"',
                            "Role": '"Active Worker"',
                            "Prompt": '"Working right now."',
                        },
                    },
                    {
                        "id": "tc-4",
                        "name": "invoke_subagent",
                        "args": {
                            "TypeName": '"self"',
                            "Role": '"Stale Worker"',
                            "Prompt": '"Old idle task."',
                        },
                    },
                ],
            },
            {
                "step_index": 3,
                "type": "GENERIC",
                "timestamp": "2026-12-06T10:00:02Z",
                "content": f'Created the following subagent:\n{{"conversationId": "{sub_ok}"}}',
            },
            {
                "step_index": 4,
                "type": "GENERIC",
                "timestamp": "2026-12-06T10:00:03Z",
                "content": f'Created the following subagent:\n{{"conversationId": "{sub_fail}"}}',
            },
            {
                "step_index": 5,
                "type": "GENERIC",
                "timestamp": "2026-12-06T10:00:04Z",
                "content": f'Created the following subagent:\n{{"conversationId": "{sub_work}"}}',
            },
            {
                "step_index": 6,
                "type": "GENERIC",
                "timestamp": "2026-12-06T10:00:05Z",
                "content": f'Created the following subagent:\n{{"conversationId": "{sub_idle}"}}',
            },
            {
                "step_index": 7,
                "type": "SYSTEM_MESSAGE",
                "timestamp": "2026-12-06T10:00:30Z",
                "content": (
                    f"[Message] timestamp=2026-12-06T10:00:30Z sender=system priority=HIGH "
                    f'content=Subagent Failing Worker with id "{sub_fail}" encountered an error: timeout'
                ),
            },
        ],
    )

    # sub_ok has BOTH transcript.jsonl (compact stub) and transcript_full.jsonl (full rich output)
    sub_ok_logs = brain_root / sub_ok / ".system_generated" / "logs"
    _write_jsonl(
        sub_ok_logs / "transcript.jsonl",
        [
            {
                "step_index": 1,
                "type": "PLANNER_RESPONSE",
                "timestamp": "2026-12-06T10:00:10Z",
                "content": "COMPACT_ONLY_MARKER",
            }
        ],
    )
    _write_jsonl(
        sub_ok_logs / "transcript_full.jsonl",
        [
            {
                "step_index": 1,
                "type": "USER_INPUT",
                "timestamp": "2026-12-06T10:00:05Z",
                "content": "Audit event schemas.",
            },
            {
                "step_index": 2,
                "type": "PLANNER_RESPONSE",
                "timestamp": "2026-12-06T10:00:12Z",
                "content": "FULL_TRANSCRIPT_PREFERRED_MARKER",
                "input_tokens": 900,
                "cache_read_tokens": 100,
                "output_tokens": 42,
            },
        ],
    )

    # sub_work: recent transcript ending with active tool_calls -> working
    sub_work_path = brain_root / sub_work / ".system_generated" / "logs" / "transcript.jsonl"
    _write_jsonl(
        sub_work_path,
        [
            {
                "step_index": 1,
                "type": "PLANNER_RESPONSE",
                "timestamp": "2026-12-06T10:00:15Z",
                "tool_calls": [{"id": "tc-w1", "name": "run_command", "args": {"CommandLine": "ls"}}],
            }
        ],
    )

    # sub_idle: old transcript ending with tool_calls -> idle
    sub_idle_path = brain_root / sub_idle / ".system_generated" / "logs" / "transcript.jsonl"
    _write_jsonl(
        sub_idle_path,
        [
            {
                "step_index": 1,
                "type": "PLANNER_RESPONSE",
                "timestamp": "2026-12-06T09:00:00Z",
                "tool_calls": [{"id": "tc-i1", "name": "run_command", "args": {"CommandLine": "pwd"}}],
            }
        ],
    )
    now = time.time()
    os.utime(str(sub_work_path), (now, now))
    os.utime(str(sub_idle_path), (now - 300, now - 300))

    _write_json(
        fake_rt / "agent-state" / "kore-agy1.json",
        {
            "state": "idle",
            "provider": "agy",
            "transcript_path": str(main_path),
            "cwd": "/work/demo",
        },
    )

    # Exercise dict-form 404 response as well
    br = FakeOldAgentBridge(
        fake_home=fake_home,
        fake_rt=fake_rt,
        tmp_path=tmp_path,
        return_404_dict=True,
    )

    hist = koreops._runtime_call(
        br, "10.0.0.3", "chat_history", {"session": "kore-agy1", "limit": 20}
    )
    assert hist["ok"] is True, hist
    assert hist["provider"] == "agy"
    subs = {s["agent_id"]: s for s in hist.get("subagents") or []}
    assert set(subs.keys()) == {sub_ok, sub_fail, sub_work, sub_idle}
    assert subs[sub_ok]["label"] == "Schema Auditor"
    assert subs[sub_ok]["agent_type"] == "research"
    assert subs[sub_ok]["model"] == "flash"
    assert subs[sub_ok]["state"] == "completed"
    assert subs[sub_ok]["has_transcript"] is True
    assert subs[sub_fail]["state"] == "failed"
    assert subs[sub_work]["state"] == "working"
    assert subs[sub_idle]["state"] == "idle"

    # chat_subagent_history resolves transcript_full.jsonl over transcript.jsonl
    sub_hist = koreops._runtime_call(
        br,
        "10.0.0.3",
        "chat_subagent_history",
        {"session": "kore-agy1", "agent_id": sub_ok, "limit": 20},
    )
    assert sub_hist["ok"] is True, sub_hist
    assert sub_hist["provider"] == "agy"
    assert sub_hist["agent_id"] == sub_ok
    assert sub_hist["session_id"] == "kore-agy1"
    assert sub_hist["context_tokens"] == 1000
    all_text = "\n".join(str(e.get("text") or "") for e in sub_hist["events"])
    assert "FULL_TRANSCRIPT_PREFERRED_MARKER" in all_text
    assert "COMPACT_ONLY_MARKER" not in all_text

    # chat_delta on AGY also forwards subagents
    delta = koreops._runtime_call(
        br,
        "10.0.0.3",
        "chat_delta",
        {"session": "kore-agy1", "offset": hist["end_offset"], "inode": hist["inode"]},
    )
    assert delta["ok"] is True, delta
    assert {s["agent_id"] for s in delta.get("subagents") or []} == {
        sub_ok,
        sub_fail,
        sub_work,
        sub_idle,
    }


def test_remote_subagent_path_traversal_and_symlink_escape_rejected(tmp_path: Path):
    fake_home = tmp_path / "home"
    fake_rt = tmp_path / "rt"
    proj_dir = fake_home / ".claude" / "projects" / "-work-sec"
    main_sid = "sec-main-1234"
    main_path = proj_dir / f"{main_sid}.jsonl"
    sub_dir = proj_dir / main_sid / "subagents"
    sub_dir.mkdir(parents=True, exist_ok=True)

    _write_jsonl(
        main_path,
        [{"type": "user", "uuid": "u1", "message": {"role": "user", "content": "hi"}}],
    )

    # Secret file outside allowed roots + symlink inside subagents pointing outside
    secret_file = tmp_path / "secret.jsonl"
    _write_jsonl(
        secret_file,
        [
            {
                "type": "assistant",
                "isSidechain": True,
                "uuid": "sec-1",
                "message": {"id": "sm1", "content": [{"type": "text", "text": "TOP_SECRET_LEAK"}]},
            }
        ],
    )
    os.symlink(str(secret_file), str(sub_dir / "agent-escape.jsonl"))

    _write_json(
        fake_rt / "agent-state" / "kore-sec.json",
        {"state": "idle", "provider": "claude", "transcript_path": str(main_path)},
    )

    br = FakeOldAgentBridge(fake_home=fake_home, fake_rt=fake_rt, tmp_path=tmp_path)

    for bad_id in ("../secret", "../../secret", "a/b", "a\\b", "..", ".", "", "sub..1"):
        res = koreops._runtime_call(
            br,
            "10.0.0.4",
            "chat_subagent_history",
            {"session": "kore-sec", "agent_id": bad_id},
        )
        assert res["ok"] is False, f"expected rejection for {bad_id!r}, got {res}"
        assert "TOP_SECRET_LEAK" not in json.dumps(res)

    # Symlink escaping allowed roots must also be rejected
    esc = koreops._runtime_call(
        br,
        "10.0.0.4",
        "chat_subagent_history",
        {"session": "kore-sec", "agent_id": "escape"},
    )
    assert esc["ok"] is False
    assert "TOP_SECRET_LEAK" not in json.dumps(esc)
