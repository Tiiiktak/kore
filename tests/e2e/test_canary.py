#!/usr/bin/env python3
"""The deploy gate: boot THIS build (the exported tree, not the dev checkout) with throwaway
state and prove the paths a release must not break. Fast (a few seconds), no browser."""

import os

import sandbox
from sandbox import PREFIX, WS

NODE = "127.0.0.1"


def test_canary_boots_serves_and_drives_a_pane():
    root = os.environ.get("KORE_UNDER_TEST_ROOT")
    if root:                                        # make sandbox launch the exported build
        sandbox.KORE = os.path.join(root, "kore")
    with sandbox.board() as b:
        assert b.get("/api/health", auth=False)[0] == 200
        assert b.req("GET", "/", auth=False)[0] == 401                    # the page needs the token
        s, page = b.req("GET", "/?token=" + b.token, auth=False)
        assert s == 200 and b'id="root"' in page and len(page) > 100_000   # the real bundle
        b.new_session("canary", cmd="cat")
        s, d = b.get("/api/kore/roster?force=1")
        assert s == 200 and d["ok"] and any(x["name"] == PREFIX + "canary" for x in d["sessions"])
        s, d = b.post("/api/kore/input", {"node_ip": NODE, "name": "canary", "hex": "6f 6b 0d",
                                          "confirm": f"input:{NODE}:{PREFIX}canary", "echo": False})
        assert s == 200 and d["ok"]
        b.wait_for(lambda: "ok" in b.capture("canary"), what="input to land")
        ws = WS(b)
        ws.send_json({"t": "sub", "id": "c", "node_ip": NODE, "name": PREFIX + "canary"})
        assert any(f.get("t") == "hello" for f in ws.collect(lambda fr: any(f.get("t") == "hello" for f in fr), 15))
        ws.close()
        home = b.env["HOME"]
        os.makedirs(os.path.join(home, ".ssh"), exist_ok=True)
        assert b.get(f"/api/kore/fs/list?node_ip={NODE}&path={home}/.ssh")[0] == 403
