"""End-to-end tests for Kore's unified Chat View API, WS chat_sub, share isolation,
and Native PTY backend through a real isolated board."""
from __future__ import annotations

import base64
import json
import os
import time
import urllib.error
import urllib.request

from sandbox import PREFIX, ROOT, SELF_IP, WS, board


def _write_claude_transcript(home_dir: str, sid: str, records: list[dict]) -> str:
    proj_dir = os.path.join(home_dir, ".claude", "projects", "-tmp-work")
    os.makedirs(proj_dir, exist_ok=True)
    path = os.path.join(proj_dir, f"{sid}.jsonl")
    with open(path, "w", encoding="utf-8") as fh:
        for r in records:
            fh.write(json.dumps(r, ensure_ascii=False) + "\n")
    return path


def _bind_hook_state(runtime_dir: str, session_full: str, sid: str, tpath: str, pane_id: str = "%1") -> None:
    sdir = os.path.join(runtime_dir, "agent-state")
    os.makedirs(sdir, exist_ok=True)
    rec = {
        "state": "idle",
        "since": time.time() - 5,
        "event": "Stop",
        "detail": "stop",
        "ts": time.time(),
        "agent": "claude",
        "pane_id": pane_id,
        "provider_session_id": sid,
        "transcript_path": tpath,
        "cwd": "/tmp/work",
        "panes": {
            pane_id: {
                "state": "idle",
                "agent": "claude",
                "pane_id": pane_id,
                "provider_session_id": sid,
                "transcript_path": tpath,
                "cwd": "/tmp/work",
            }
        },
    }
    with open(os.path.join(sdir, f"{session_full}.json"), "w", encoding="utf-8") as fh:
        json.dump(rec, fh)


def test_chat_overlay_history_delta_compaction_ws_and_send():
    with board() as b:
        b.new_session("chatdemo", cwd=os.path.join(b.tmp, "work"), cmd="claude")
        full = PREFIX + "chatdemo"
        sid = "11111111-2222-3333-4444-555555555555"
        tpath = _write_claude_transcript(b.env["HOME"], sid, [
            {
                "type": "user",
                "uuid": "u1",
                "timestamp": "2026-12-05T07:00:00Z",
                "message": {"role": "user", "content": "请输出中文 Markdown 表格"},
            },
            {
                "type": "assistant",
                "uuid": "a1",
                "timestamp": "2026-12-05T07:00:02Z",
                "message": {
                    "role": "assistant",
                    "model": "claude-sonnet-5",
                    "usage": {"input_tokens": 120, "output_tokens": 45},
                    "content": [
                        {"type": "thinking", "thinking": "先查下文件结构"},
                        {"type": "tool_use", "id": "tu-1", "name": "Read", "input": {"file_path": "/tmp/work/a.py"}},
                        {"type": "text", "text": "| 名称 | 状态 |\n|---|---|\n| Kore | 正常 |"},
                    ],
                },
            },
            {
                "type": "user",
                "uuid": "u2",
                "timestamp": "2026-12-05T07:00:03Z",
                "message": {
                    "role": "user",
                    "content": [{"type": "tool_result", "tool_use_id": "tu-1", "content": "print('ok')"}],
                },
            },
        ])
        pane_id = b.tmux("display-message", "-p", "-t", full, "#{pane_id}").stdout.strip() or "%0"
        _bind_hook_state(b.env["KORE_RUNTIME_DIR"], full, sid, tpath, pane_id=pane_id)

        # 1. Roster exposes chat metadata without leaking raw transcript_path
        code, ros = b.get("/api/kore/roster?scan=cluster&force=1")
        assert code == 200 and ros["ok"]
        sess = next(s for s in ros["sessions"] if s["name"] == full)
        assert sess["provider"] == "claude"
        assert sess["runtime"] == "tmux"
        assert sess["has_transcript"] is True
        assert sess["chat_capable"] is True
        assert sess["provider_session_id"] == sid
        assert "transcript_path" not in sess

        # 2. Paginated Chat History returns normalized ChatEvent v1 records
        code, hist = b.get(f"/api/kore/chat/history?node_ip={SELF_IP}&name=chatdemo&limit=50")
        assert code == 200 and hist["ok"]
        assert hist["transcript_bound"] is True
        assert hist["provider"] == "claude"
        types = [e["type"] for e in hist["events"]]
        assert "user_message" in types
        assert "thinking" in types
        assert "tool_start" in types
        assert "tool_result" in types
        assert "assistant_message" in types
        assert "usage" in types
        md_ev = next(e for e in hist["events"] if e["type"] == "assistant_message")
        assert "| Kore | 正常 |" in md_ev["text"]

        # 3. Incremental delta picks up appended record & WS chat_sub streams it
        ws = WS(b)
        assert ws.status == 101
        ws.send_json({
            "t": "chat_sub",
            "id": "c1",
            "node_ip": SELF_IP,
            "name": "chatdemo",
            "offset": hist["end_offset"],
            "inode": hist["inode"],
        })
        time.sleep(0.3)
        with open(tpath, "a", encoding="utf-8") as fh:
            fh.write(json.dumps({
                "type": "assistant",
                "uuid": "a2",
                "timestamp": "2026-12-05T07:00:10Z",
                "message": {"role": "assistant", "content": [{"type": "text", "text": "增量消息到达"}]},
            }, ensure_ascii=False) + "\n")
        frames = ws.collect(
            lambda fs: any(
                f.get("t") == "chat_delta"
                and any("增量消息到达" in str(ev.get("text", "")) for ev in f.get("events", []))
                for f in fs
            ),
            timeout=10,
        )
        assert any(f.get("t") == "chat_delta" for f in frames), f"no chat_delta in {frames!r}"
        ws.send_json({"t": "chat_unsub", "id": "c1"})
        ws.close()

        # 4. Compaction (file replaced/shrunk) triggers compacted=True recovery
        _write_claude_transcript(b.env["HOME"], sid, [
            {
                "type": "user",
                "uuid": "u-compact",
                "timestamp": "2026-12-05T07:01:00Z",
                "message": {"role": "user", "content": "压缩后的新对话"},
            }
        ])
        code, delta = b.get(
            f"/api/kore/chat/delta?node_ip={SELF_IP}&name=chatdemo"
            f"&offset={hist['end_offset'] + 50}&inode={hist['inode']}"
        )
        assert code == 200 and delta["ok"]
        assert delta["compacted"] is True
        assert any("压缩后的新对话" in str(e.get("text", "")) for e in delta["events"])

        # 5. Chat send enforces Bearer + confirm and delivers multiline UTF-8 into tmux
        code, _ = b.post("/api/kore/chat/send", {
            "node_ip": SELF_IP, "name": "chatdemo", "text": "hello", "confirm": "wrong"
        })
        assert code == 400
        code, res = b.post("/api/kore/chat/send", {
            "node_ip": SELF_IP,
            "name": "chatdemo",
            "text": "第一行消息\n第二行消息",
            "confirm": f"chat-send:{SELF_IP}:{full}",
        })
        assert code == 200 and res["ok"], res
        b.wait_for(lambda: "第一行消息" in b.capture("chatdemo"), timeout=10, what="chat text in pane")

        # 6. Capabilities endpoint works
        code, caps = b.get(f"/api/kore/chat/capabilities?node_ip={SELF_IP}")
        assert code == 200 and caps["ok"]
        assert caps["native_pty"]["available"] is True


def test_share_token_cannot_access_private_chat_transcripts():
    with board() as b:
        b.new_session("privchat", cwd=os.path.join(b.tmp, "work"), cmd="claude")
        full = PREFIX + "privchat"
        sid = "99999999-aaaa-bbbb-cccc-dddddddddddd"
        tpath = _write_claude_transcript(b.env["HOME"], sid, [
            {"type": "user", "uuid": "u1", "message": {"role": "user", "content": "SECRET_TRANSCRIPT_BODY"}}
        ])
        pane_id = b.tmux("display-message", "-p", "-t", full, "#{pane_id}").stdout.strip() or "%0"
        _bind_hook_state(b.env["KORE_RUNTIME_DIR"], full, sid, tpath, pane_id=pane_id)

        code, sh_res = b.post("/api/kore/shares", {
            "node_ip": SELF_IP, "name": "privchat", "scope": "chat", "ttl_s": 3600
        })
        assert code == 200 and sh_res["ok"], sh_res
        share_tok = sh_res["share"]["token"]

        # Share token MUST be rejected on /api/kore/chat/* (both query and Bearer)
        for url, hdrs in [
            (f"{b.url}/api/kore/chat/history?node_ip={SELF_IP}&name=privchat&token={share_tok}", {}),
            (f"{b.url}/api/kore/chat/history?node_ip={SELF_IP}&name=privchat",
             {"Authorization": f"Bearer {share_tok}"}),
        ]:
            req = urllib.request.Request(url, headers=hdrs)
            try:
                urllib.request.urlopen(req, timeout=10)
                raise AssertionError("share token unexpectedly accessed private chat history")
            except urllib.error.HTTPError as exc:
                assert exc.code == 401


def test_native_pty_lifecycle_stream_input_resize_and_stop():
    with board() as b:
        work = os.path.join(b.tmp, "work")
        full = PREFIX + "ptydemo"
        try:
            # 1. Create Native PTY shell session through standard POST /api/kore/start
            code, job = b.post("/api/kore/start", {
                "node_ip": SELF_IP,
                "name": "ptydemo",
                "cwd": work,
                "provider": "shell",
                "runtime": "native-pty",
                "view": "terminal",
                "confirm": f"start:{SELF_IP}:{full}",
            })
            assert code == 202 and job.get("id"), job
            jid = job["id"]
            b.wait_for(
                lambda: (b.get(f"/api/kore/job?id={jid}")[1].get("state") in ("done", "failed")),
                timeout=15,
                what="native-pty start job",
            )
            _, jstate = b.get(f"/api/kore/job?id={jid}")
            assert jstate["state"] == "done", jstate

            # 2. Roster surfaces the Native PTY session
            code, ros = b.get("/api/kore/roster?scan=cluster&force=1")
            assert code == 200 and ros["ok"]
            sess = next((s for s in ros["sessions"] if s["name"] == full), None)
            assert sess is not None and sess["runtime"] == "native-pty", ros["sessions"]

            # 3. Multiplexed WS /ws streams raw Native PTY bytes & accepts input/resize
            ws = WS(b)
            assert ws.status == 101
            ws.send_json({"t": "sub", "id": "p1", "node_ip": SELF_IP, "name": "ptydemo"})
            hello_frames = ws.collect(lambda fs: any(f.get("t") == "hello" for f in fs), timeout=10)
            assert any(f.get("t") == "hello" for f in hello_frames), hello_frames

            cmd_txt = "echo NATIVE_PTY_OK_中文\r"
            hex_str = " ".join(f"{ord(ch):x}" for ch in cmd_txt)
            code, inp = b.post("/api/kore/input", {
                "node_ip": SELF_IP,
                "name": "ptydemo",
                "hex": hex_str,
                "echo": False,
                "confirm": f"input:{SELF_IP}:{full}",
            })
            assert code == 200 and inp["ok"], inp

            def _has_marker(fs):
                joined = b"".join(base64.b64decode(f.get("b64", "")) for f in fs if f.get("t") == "out")
                return "NATIVE_PTY_OK_中文".encode("utf-8") in joined

            out_frames = ws.collect(_has_marker, timeout=10)
            assert _has_marker(out_frames), out_frames

            # Resize works on Native PTY
            code, rres = b.post("/api/kore/resize", {
                "node_ip": SELF_IP,
                "name": "ptydemo",
                "cols": 132,
                "rows": 42,
                "confirm": f"resize:{SELF_IP}:{full}",
            })
            assert code == 200 and rres["ok"], rres

            ws.send_json({"t": "unsub", "id": "p1"})
            ws.close()

            # 4. Stop cleanly kills the Native PTY session
            code, stop_job = b.post("/api/kore/stop", {
                "node_ip": SELF_IP,
                "name": "ptydemo",
                "confirm": f"stop:{SELF_IP}:{full}",
            })
            assert code == 202 and stop_job.get("id"), stop_job
            sjid = stop_job["id"]
            b.wait_for(
                lambda: (b.get(f"/api/kore/job?id={sjid}")[1].get("state") in ("done", "failed")),
                timeout=15,
                what="native-pty stop job",
            )
            _, sj = b.get(f"/api/kore/job?id={sjid}")
            assert sj["state"] == "done", sj
        finally:
            # Cleanly shut down any isolated test PTY daemon inside tmp runtime dir
            import sys as _sys  # noqa: PLC0415
            src_dir = os.path.join(ROOT, "src")
            if src_dir not in _sys.path:
                _sys.path.insert(0, src_dir)
            from kore.backends.native_pty import NativePtyClient  # noqa: PLC0415
            for rdir in (b.env["KORE_RUNTIME_DIR"], os.path.join(b.env["KORE_RUNTIME_DIR"], "pty")):
                try:
                    NativePtyClient(runtime_dir=rdir, auto_start=False).shutdown(kill_sessions=True)
                except Exception:
                    pass
