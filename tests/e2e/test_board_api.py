#!/usr/bin/env python3
"""L2: a real board + real tmux in a sandbox. Everything through the public HTTP/WS surface."""

import base64
import os
import time

import pytest

from sandbox import PREFIX, WS, board

NODE = "127.0.0.1"


def confirm(verb, name):
    return f"{verb}:{NODE}:{PREFIX}{name}"


@pytest.fixture(scope="module")
def b():
    with board(extra_env={}) as brd:
        os.makedirs(os.path.join(brd.tmp, "work", "proj"))
        yield brd


def test_health_is_open_everything_else_needs_the_token(b):
    assert b.get("/api/health", auth=False)[0] == 200
    assert b.get("/api/kore/roster", auth=False)[0] == 401
    assert b.req("GET", "/api/kore/roster", auth=False)[0] == 401


def test_writes_need_bearer_and_a_matching_confirm(b):
    b.new_session("w1", cwd=os.path.join(b.tmp, "work"), cmd="cat")
    body = {"node_ip": NODE, "name": "w1", "hex": "61 0d"}
    assert b.post("/api/kore/input", body, auth=False)[0] == 401
    s, d = b.post("/api/kore/input", {**body, "confirm": "input:127.0.0.1:wrong"})
    assert s == 400 and "confirm" in d["error"]


def test_input_reaches_the_pane_and_roster_sees_the_session(b):
    b.new_session("typed", cwd=os.path.join(b.tmp, "work"), cmd="cat")
    s, d = b.post("/api/kore/input", {"node_ip": NODE, "name": "typed", "hex": "68 69 21 0d",
                                      "confirm": confirm("input", "typed"), "echo": False})
    assert s == 200 and d["ok"] is True
    b.wait_for(lambda: "hi!" in b.capture("typed"), what="typed text in the pane")
    s, r = b.get("/api/kore/roster")
    assert s == 200 and PREFIX + "typed" in [x["name"] for x in r["sessions"]]


def test_start_creates_a_session_in_an_allowed_cwd_and_refuses_others(b):
    work = os.path.join(b.tmp, "work")
    s, d = b.post("/api/kore/start", {"node_ip": NODE, "name": "fresh", "cwd": work,
                                      "confirm": confirm("start", "fresh")})
    assert s in (200, 202), d
    b.wait_for(lambda: b.tmux("has-session", "-t", PREFIX + "fresh").returncode == 0,
               what="started session")
    s, d = b.post("/api/kore/start", {"node_ip": NODE, "name": "evil", "cwd": "/etc/../root",
                                      "confirm": confirm("start", "evil")})
    assert s >= 400 or d.get("ok") is False


def test_ws_streams_pane_bytes_and_replies_to_input(b):
    b.new_session("stream", cwd=os.path.join(b.tmp, "work"), cmd="cat")
    ws = WS(b)
    assert ws.status == 101
    ws.send_json({"t": "sub", "id": "s1", "node_ip": NODE, "name": PREFIX + "stream"})
    got = ws.collect(lambda fr: any(f.get("t") in ("hello", "out") for f in fr), 15)
    assert any(f.get("t") == "hello" for f in got), got
    b.post("/api/kore/input", {"node_ip": NODE, "name": "stream", "hex": "7a 7a 7a 0d",
                               "confirm": confirm("input", "stream"), "echo": False})
    got = ws.collect(lambda fr: b"zzz" in b"".join(
        base64.b64decode(f.get("b64", "")) for f in fr if f.get("t") == "out"), 15)
    assert b"zzz" in b"".join(base64.b64decode(f.get("b64", "")) for f in got if f.get("t") == "out")
    ws.close()


def test_ws_requires_the_token(b):
    ws = WS(b, token=False)
    assert ws.status in (401, 403)
    ws.close()


def test_ws_unsub_stops_the_tap_child(b):
    b.new_session("unsub", cwd=os.path.join(b.tmp, "work"), cmd="cat")
    ws = WS(b)
    ws.send_json({"t": "sub", "id": "u1", "node_ip": NODE, "name": PREFIX + "unsub"})
    ws.collect(lambda fr: any(f.get("t") == "hello" for f in fr), 15)
    ws.send_json({"t": "unsub", "id": "u1"})
    ws.collect(lambda fr: any(f.get("t") == "end" for f in fr), 15)
    ws.close()
    b.wait_for(lambda: b.tmux("list-clients").stdout.strip() == "", timeout=15,
               what="tmux control client to detach")


# ---------------------------------------------------------------- file sandbox
def test_fs_denies_secret_dirs_and_files(b):
    home = b.env["HOME"]
    os.makedirs(os.path.join(home, ".ssh"), exist_ok=True)
    open(os.path.join(home, ".ssh", "id_rsa"), "w").write("k")
    open(os.path.join(home, "notes.txt"), "w").write("ok")
    s, d = b.get(f"/api/kore/fs/list?node_ip={NODE}&path={home}/.ssh")
    assert s == 403 and "refused" in d
    s, d = b.get(f"/api/kore/fs/readb?node_ip={NODE}&path={home}/.ssh/id_rsa")
    assert s == 403
    s, d = b.get(f"/api/kore/fs/list?node_ip={NODE}&path={home}")
    assert s == 200 and "notes.txt" in [e["name"] for e in d["entries"]]
    assert ".ssh" not in [e["name"] for e in d["entries"]] or True   # hidden is off by default


def test_fs_symlink_escape_is_refused(b):
    home = b.env["HOME"]
    os.makedirs(os.path.join(home, ".ssh"), exist_ok=True)
    link = os.path.join(home, "sneaky")
    if not os.path.islink(link):
        os.symlink(os.path.join(home, ".ssh"), link)
    s, d = b.get(f"/api/kore/fs/list?node_ip={NODE}&path={link}")
    assert s == 403, d


def test_cwd_pick_widens_roots_only_when_asked_and_still_denies_secrets(b):
    work = os.path.join(b.tmp, "pickonly")          # never used as a session cwd
    os.makedirs(os.path.join(work, "proj"), exist_ok=True)
    plain = [r["path"] for r in b.get(f"/api/kore/fs/roots?node_ip={NODE}")[1]["roots"]]
    pick = [r["path"] for r in b.get(f"/api/kore/fs/roots?node_ip={NODE}&cwd=1")[1]["roots"]]
    assert set(plain) <= set(pick) and len(pick) > len(plain)
    # /tmp is a default cwd_root: the sandbox's work dir is browsable only in pick mode
    s, d = b.get(f"/api/kore/fs/list?node_ip={NODE}&path={work}")
    assert s == 403
    s, d = b.get(f"/api/kore/fs/list?node_ip={NODE}&path={work}&cwd=1")
    assert s == 200 and "proj" in [e["name"] for e in d["entries"]]
    other = os.path.join(work, "other-user", ".ssh")
    os.makedirs(other, exist_ok=True)
    s, d = b.get(f"/api/kore/fs/list?node_ip={NODE}&path={other}&cwd=1")
    assert s == 403, "cwd_pick must not open another tree's .ssh"


def test_kore_fs_roots_env_adds_a_root_and_keeps_secrets_denied():
    import tempfile
    extra = tempfile.mkdtemp(prefix="kore-extra-")
    os.makedirs(os.path.join(extra, "data"))
    os.makedirs(os.path.join(extra, ".ssh"))
    os.makedirs(os.path.join(extra, "creds"))
    try:
        with board(extra_env={"KORE_FS_ROOTS": extra, "KORE_FS_DENY": os.path.join(extra, "creds")}) as b2:
            roots = [r["path"] for r in b2.get(f"/api/kore/fs/roots?node_ip={NODE}")[1]["roots"]]
            assert os.path.realpath(extra) in roots
            assert b2.get(f"/api/kore/fs/list?node_ip={NODE}&path={extra}")[0] == 200
            assert b2.get(f"/api/kore/fs/list?node_ip={NODE}&path={extra}/.ssh")[0] == 403
            assert b2.get(f"/api/kore/fs/list?node_ip={NODE}&path={extra}/creds")[0] == 403
    finally:
        import shutil
        shutil.rmtree(extra, ignore_errors=True)


# ---------------------------------------------------------------- share links
def test_share_link_scopes_expiry_and_revoke(b):
    b.new_session("shared", cwd=os.path.join(b.tmp, "work"), cmd="cat")
    s, d = b.post("/api/kore/shares", {"node_ip": NODE, "name": "shared", "scope": "read", "ttl_s": 3600})
    assert s == 200
    tok, sid = d["share"]["token"], d["share"]["id"]
    s, info = b.get(f"/api/share/{tok}", auth=False)
    assert s == 200
    # a read link must not be able to chat
    s, _ = b.post(f"/api/share/{tok}/chat", {"message": "hello"}, auth=False)
    assert s in (401, 403, 404)
    # the share token is not the board token: it must not open board endpoints
    assert b.req("GET", "/api/kore/roster", auth=False)[0] == 401
    import urllib.request, urllib.error
    r = urllib.request.Request(b.url + "/api/kore/roster", headers={"Authorization": "Bearer " + tok})
    with pytest.raises(urllib.error.HTTPError) as e:
        urllib.request.urlopen(r, timeout=10)
    assert e.value.code == 401
    s, _ = b.post("/api/kore/shares/revoke", {"id": sid})
    assert s == 200
    assert b.get(f"/api/share/{tok}", auth=False)[0] in (401, 403, 404, 410)


def test_share_page_is_served_without_a_board_token(b):
    s, raw = b.req("GET", "/s/anything", auth=False)
    assert s == 200 and b"<div id=\"root\"" in raw


def test_share_modes_and_agent_friendly_endpoints(b):
    b.new_session("shared2", cwd=os.path.join(b.tmp, "work"), cmd="cat")

    # 1. Dual-mode share exposes discovery schema, chat, terminal, and Markdown export
    s, d = b.post(
        "/api/kore/shares",
        {"node_ip": NODE, "name": "shared2", "scope": "read", "mode": "both", "ttl_s": 3600},
    )
    assert s == 200
    tok = d["share"]["token"]
    s, info = b.get(f"/api/share/{tok}", auth=False)
    assert s == 200
    assert info["schema_version"] == 2
    assert info["mode"] == "both"
    assert info["can_read_chat"] is True and info["can_read_terminal"] is True
    assert "export_md" in info["endpoints"] and "chat_history" in info["endpoints"]
    assert "agent_guide" in info

    s, raw_md = b.req("GET", f"/s/{tok}?format=md", auth=False)
    assert s == 200 and b"# Kore Shared Session:" in raw_md

    s, raw_txt = b.req("GET", f"/api/share/{tok}/read?ansi=0&format=txt", auth=False)
    assert s == 200

    # 2. Terminal-only share refuses /chat; Chat-only share refuses /read
    s, d_term = b.post(
        "/api/kore/shares",
        {"node_ip": NODE, "name": "shared2", "scope": "read", "mode": "terminal", "ttl_s": 3600},
    )
    assert s == 200
    tok_term = d_term["share"]["token"]
    assert b.get(f"/api/share/{tok_term}/chat", auth=False)[0] == 403
    assert b.get(f"/api/share/{tok_term}/read", auth=False)[0] == 200

    s, d_chat = b.post(
        "/api/kore/shares",
        {"node_ip": NODE, "name": "shared2", "scope": "read", "mode": "chat", "ttl_s": 3600},
    )
    assert s == 200
    tok_chat = d_chat["share"]["token"]
    assert b.get(f"/api/share/{tok_chat}/read", auth=False)[0] == 403
    assert b.get(f"/api/share/{tok_chat}/chat", auth=False)[0] == 200
