"""Share links: the store (hash-only, expiry, revoke, per-link chat budget) and log redaction."""
import ast
import importlib.util
import json
import os
import re
import tempfile
import time

HERE = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src", "kore")


def _shares():
    spec = importlib.util.spec_from_file_location("t_shares", os.path.join(HERE, "workbench", "shares.py"))
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


def test_create_lookup_revoke_expiry():
    m = _shares()
    path = os.path.join(tempfile.mkdtemp(), "shares.json")
    st = m.ShareStore(path)
    s = st.create("10.1.1.1", "kore-a", "chat", 3600, "for bob")
    tok = s.pop("token")
    assert st.lookup(tok)["name"] == "kore-a"
    raw = open(path).read()
    assert tok not in raw, "only the token's hash is persisted"
    assert oct(os.stat(path).st_mode & 0o777) == "0o600"
    assert st.lookup(tok + "x") is None and st.lookup("") is None
    assert [x["id"] for x in st.list("10.1.1.1", "kore-a")] == [s["id"]]
    assert "hash" not in st.list("10.1.1.1", "kore-a")[0], "owner view never shows the hash"
    # a fresh store (board restart) still knows the link
    assert m.ShareStore(path).lookup(tok) is not None
    assert st.revoke(s["id"]) and st.lookup(tok) is None and st.list("10.1.1.1", "kore-a") == []
    # expiry
    s2 = st.create("10.1.1.1", "kore-a", "read", 60)
    st._load()[s2["id"]]["expires_at"] = time.time() - 1
    assert st.lookup(s2["token"]) is None
    print("ok  shares: hash-only at rest, 0600, survive restart, revoke + expiry kill the link")


def test_validation_and_chat_budget():
    m = _shares()
    st = m.ShareStore(os.path.join(tempfile.mkdtemp(), "s.json"))
    for bad in (("10.1.1.1", "kore-a", "write", 3600), ("10.1.1.1", "kore-a", "read", 10),
                ("10.1.1.1", "kore-a", "read", 10 ** 9)):
        try:
            st.create(*bad)
        except ValueError:
            pass
        else:
            raise AssertionError(f"must refuse {bad}")
    sid = st.create("10.1.1.1", "kore-a", "chat", 3600)["id"]
    oks = [st.chat_allowed(sid) for _ in range(m.CHAT_PER_MINUTE + 2)]
    assert oks.count(True) == m.CHAT_PER_MINUTE and oks[-1] is False
    print("ok  shares: scope/ttl validated; per-link chat budget enforced")


def test_reply_after():
    m = _shares()
    screen = "old stuff\n> what is 2+2\n\n⏺ 4\n\n> "
    assert m.reply_after(screen, "what is 2+2") == "\n⏺ 4\n\n> ".strip("\n")
    assert m.reply_after("no echo here", "zzz") == "no echo here"
    print("ok  shares: reply is cut after the echoed message")


def test_share_tokens_redacted_in_log():
    src = open(os.path.join(HERE, "workbench", "server.py"), encoding="utf-8").read()
    ns = {"re": re}
    for node in ast.parse(src).body:
        if isinstance(node, ast.Assign) and any(getattr(t, "id", "") in ("_TOKEN_IN_URL", "_SHARE_IN_URL") for t in node.targets):
            exec(compile(ast.Module([node], []), "server.py", "exec"), ns)
        if isinstance(node, ast.FunctionDef) and node.name == "_redact":
            exec(compile(ast.Module([node], []), "server.py", "exec"), ns)
    out = ns["_redact"]('"GET /s/AbC-123_x HTTP/1.1" "POST /api/share/QQQ_w/send" /?token=SECRET')
    assert "AbC-123_x" not in out and "QQQ_w" not in out and "SECRET" not in out, out
    assert "/api/share/<redacted>/send" in out
    print("ok  log redaction covers share tokens in the path")


def test_share_modes_default_view_and_markdown_export():
    m = _shares()
    st = m.ShareStore(os.path.join(tempfile.mkdtemp(), "s.json"))

    s_chat = st.create("10.1.1.1", "kore-a", "read", 3600, "chat only", mode="chat")
    assert s_chat["mode"] == "chat" and s_chat["default_view"] == "chat"
    assert m.can_read_chat(s_chat) is True and m.can_read_terminal(s_chat) is False

    s_term = st.create("10.1.1.1", "kore-a", "read", 3600, "term only", mode="terminal")
    assert s_term["mode"] == "terminal" and s_term["default_view"] == "terminal"
    assert m.can_read_chat(s_term) is False and m.can_read_terminal(s_term) is True

    s_both = st.create("10.1.1.1", "kore-a", "chat", 3600, "dual", mode="both", default_view="terminal")
    assert s_both["mode"] == "both" and s_both["default_view"] == "terminal"
    assert m.can_read_chat(s_both) is True and m.can_read_terminal(s_both) is True

    try:
        st.create("10.1.1.1", "kore-a", "read", 3600, mode="invalid")
    except ValueError:
        pass
    else:
        raise AssertionError("must refuse invalid share mode")

    events = [
        {"type": "user_message", "text": "check status", "ts": 100.0},
        {"type": "thinking", "text": "internal thought", "ts": 101.0},
        {"type": "tool_start", "tool_id": "t1", "name": "Bash", "summary": "ls -la", "ts": 102.0},
        {"type": "tool_result", "tool_id": "t1", "output": "ok", "is_error": False, "ts": 103.0},
        {"type": "assistant_message", "text": "All systems green.", "ts": 104.0},
    ]
    assert m.extract_latest_assistant_reply(events, after_ts=100.0) == "All systems green."
    md = m.render_share_markdown(
        {**s_both, "session": "a", "node": "node-1", "provider": "codex", "status": "idle"},
        chat_data={"events": events, "transcript_bound": True},
        terminal_data={"output": "\x1b[32mREADY\x1b[0m\n"},
        api_base="http://10.0.0.1:8198/api/share/TOK",
        include_thinking=False,
    )
    assert "# Kore Shared Session: a" in md
    assert "### User" in md and "check status" in md
    assert "### Assistant" in md and "All systems green." in md
    assert "internal thought" not in md
    assert "**Tool `Bash`**" in md
    assert "```text\nREADY\n```" in md
    assert "POST http://10.0.0.1:8198/api/share/TOK/send" in md

    md_think = m.render_chat_events_markdown(events, include_thinking=True)
    assert "internal thought" in md_think


def test_large_terminal_paste_uses_paste_buffer_without_2048_cap():
    import sys
    src_dir = os.path.dirname(HERE)
    if src_dir not in sys.path:
        sys.path.insert(0, src_dir)
    from kore import koreops

    # 4096 codepoints (> old 512 and 2048 caps) must validate cleanly!
    pol = dict(koreops.DEFAULT_POLICY)
    pol["enabled"] = True
    pol["nodes"] = ["10.0.0.1"]
    big_text = "a" * 4096
    hx = " ".join(f"{ord(c):x}" for c in big_text)
    clean = koreops._validate(pol, "input", "10.0.0.1", "kore-demo", {"hex": hx, "echo": False})
    assert clean["count"] == 4096

    # _input_apply must route >512B payloads through tmux load-buffer + paste-buffer (not send-keys -H)
    cmds: list[str] = []

    class _FakeBridge:
        def validate_ip(self, ip):
            return ip
        def norm_name(self, name):
            return name
        def session_lock(self, ip, name):
            import contextlib
            return contextlib.nullcontext()
        def sh(self, ip, cmd, timeout):
            cmds.append(cmd)
            return {"rc": 0, "stdout": "", "stderr": ""}

    res = koreops._input_apply(_FakeBridge(), "10.0.0.1", "kore-demo", {"hex": hx, "echo": False})
    assert res["ok"] is True
    assert res["sent_bytes"] == 4096
    assert cmds and "load-buffer" in cmds[0] and "paste-buffer -d -b" in cmds[0]
    assert "send-keys -H" not in cmds[0]
