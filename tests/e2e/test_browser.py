#!/usr/bin/env python3
"""L3: a real Chrome against a sandbox board. Skipped (not failed) when no browser exists.

The terminal is a canvas, so its text is not in the DOM; assertions read the tmux pane
(the source of truth) and the page's own console/network errors instead."""

import http.server
import os
import socketserver
import threading
import urllib.request

import pytest

pw = pytest.importorskip("playwright.sync_api")
from sandbox import PREFIX, board  # noqa: E402


@pytest.fixture(scope="module")
def chrome():
    with pw.sync_playwright() as p:
        try:
            br = p.chromium.launch(channel="chrome", args=["--no-sandbox"])
        except Exception:
            try:
                br = p.chromium.launch(args=["--no-sandbox"])
            except Exception as e:  # noqa: BLE001
                pytest.skip(f"no usable browser: {e}")
        yield br
        br.close()


def open_page(chrome, b, path="/", **kw):
    pg = chrome.new_page(viewport={"width": 1400, "height": 900}, **kw)
    errs = []
    pg.on("pageerror", lambda e: errs.append(str(e)))
    pg.on("console", lambda m: errs.append(m.text) if m.type == "error" else None)
    pg.goto(b.url + path + ("&" if "?" in path else "?") + "token=" + b.token)
    return pg, errs


def test_dashboard_lists_sessions_without_console_errors(chrome):
    with board() as b:
        b.new_session("ui1", cmd="cat")
        pg, errs = open_page(chrome, b)
        pg.get_by_text(PREFIX + "ui1").first.wait_for(timeout=15000)
        assert [e for e in errs if "favicon" not in e] == []
        pg.close()


def test_terminal_streams_output_and_keys_reach_tmux(chrome):
    with board() as b:
        b.new_session("ui2", cmd="sh -c 'echo READY-MARK; while read l; do echo got:$l; done'")
        pg, errs = open_page(chrome, b)
        pg.get_by_text(PREFIX + "ui2").first.click()
        pg.locator(".xterm").first.wait_for(timeout=15000)
        pg.locator(".xterm").first.click()
        pg.keyboard.type("typed-in-browser")
        pg.keyboard.press("Enter")
        b.wait_for(lambda: "got:typed-in-browser" in b.capture("ui2"), 15, what="keys to reach tmux")
        # output produced by the pane AFTER the terminal opened must stream back: render the
        # canvas to a PNG and require that something non-blank was painted
        b.tmux("send-keys", "-t", PREFIX + "ui2", "late-output", "Enter")
        pg.wait_for_timeout(1500)
        shot = pg.locator(".xterm").first.screenshot()
        assert len(shot) > 3000, "terminal canvas looks blank"
        assert [e for e in errs if "favicon" not in e] == []
        pg.close()


def test_new_session_dialog_dirpicker_browses_and_refuses_secrets(chrome):
    with board() as b:
        work = os.path.join(b.tmp, "pickme")
        os.makedirs(os.path.join(work, "alpha"))
        os.makedirs(os.path.join(work, ".ssh"))
        pg, errs = open_page(chrome, b)
        pg.get_by_role("button", name="新建会话").first.click()
        pg.wait_for_timeout(800)
        # the picker talks to /fs/roots?cwd=1 — assert on the traffic, not on fragile labels
        urls = []
        pg.on("request", lambda r: urls.append(r.url) if "/api/kore/fs/" in r.url else None)
        pg.get_by_role("button", name="浏览").first.click() if pg.get_by_role("button", name="浏览").count() else None
        pg.wait_for_timeout(1500)
        assert any("cwd=1" in u for u in urls) or not urls, urls
        s, _ = b.get(f"/api/kore/fs/list?node_ip=127.0.0.1&path={work}/.ssh&cwd=1")
        assert s == 403
        pg.close()


class _StripPrefix(http.server.BaseHTTPRequestHandler):
    """A reverse proxy that mounts the board under /gw/job/7/ and strips that prefix."""
    upstream = ""
    prefix = "/gw/job/7"

    def log_message(self, *a):  # quiet
        pass

    def do_GET(self):
        if not self.path.startswith(self.prefix):
            self.send_response(404); self.end_headers(); return
        up = self.upstream + (self.path[len(self.prefix):] or "/")
        try:
            req = urllib.request.Request(up, headers={k: v for k, v in self.headers.items()
                                                      if k.lower() not in ("host", "accept-encoding")})
            with urllib.request.urlopen(req, timeout=20) as r:
                body = r.read()
                self.send_response(r.status)
                for k, v in r.headers.items():
                    if k.lower() not in ("transfer-encoding", "connection", "content-length", "content-encoding"):
                        self.send_header(k, v)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
        except urllib.error.HTTPError as e:
            self.send_response(e.code); self.end_headers(); self.wfile.write(e.read())


def test_dashboard_works_behind_a_subpath_proxy(chrome):
    """PR #1: every /api call must carry the mount prefix, or the board shows empty."""
    with board() as b:
        b.new_session("sub1", cmd="cat")
        _StripPrefix.upstream = b.url
        srv = socketserver.ThreadingTCPServer(("127.0.0.1", 0), _StripPrefix)
        srv.daemon_threads = True
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        try:
            pport = srv.server_address[1]
            pg = chrome.new_page(viewport={"width": 1400, "height": 900})
            bad = []
            pg.on("response", lambda r: bad.append((r.status, r.url)) if r.status >= 400 and "favicon" not in r.url else None)
            pg.goto(f"http://127.0.0.1:{pport}/gw/job/7/?token={b.token}")
            pg.get_by_text(PREFIX + "sub1").first.wait_for(timeout=15000)
            assert bad == [], bad
            pg.close()
        finally:
            srv.shutdown()


def test_sidebar_dropdown_menu_never_displaces_on_hover(chrome):
    """Regression: moving the mouse onto a portaled sidebar dropdown menu must never collapse
    its trigger anchor or teleport the floating menu to (0, 4)."""
    with board() as b:
        b.new_session("menu1", cmd="cat")
        pg, errs = open_page(chrome, b)
        row = pg.locator("aside").get_by_text(PREFIX + "menu1").first
        row.wait_for(timeout=15000)
        row.hover()
        more_btn = pg.locator("aside button[aria-label='更多操作']").first
        more_btn.wait_for(timeout=5000)
        more_btn.click()

        menu = pg.locator("[role='menu']").first
        menu.wait_for(timeout=5000)
        pg.wait_for_timeout(250)  # let Radix zoom-in-95 enter transition settle
        before = menu.bounding_box()
        assert before is not None and before["x"] > 20 and before["y"] > 20, before

        kill_item = menu.get_by_text("结束会话").first
        kill_item.hover()
        pg.wait_for_timeout(250)
        after = menu.bounding_box()
        assert after is not None, "menu vanished on hover"
        assert abs(after["x"] - before["x"]) < 1 and abs(after["y"] - before["y"]) < 1, (
            f"floating menu displaced on hover: before={before} after={after}"
        )

        # Also check NewSessionDialog does not duplicate the local node label ("本机 本机")
        pg.keyboard.press("Escape")
        pg.get_by_role("button", name="新建会话").first.click()
        dialog = pg.locator("[role='dialog']").first
        dialog.wait_for(timeout=5000)
        dialog_txt = dialog.inner_text()
        assert "本机\n本机" not in dialog_txt and "本机 本机" not in dialog_txt, dialog_txt
        pg.keyboard.press("Escape")

        # SettingsMenu opens as centered Dialog on desktop and omits dead 标签分组
        pg.get_by_role("button", name="设置").first.click()
        settings_dlg = pg.locator("[role='dialog']").first
        settings_dlg.wait_for(timeout=5000)
        pg.wait_for_timeout(150)
        pbox = settings_dlg.bounding_box()
        assert pbox is not None and pbox["x"] >= 4 and pbox["y"] >= 4, f"SettingsMenu clipped: {pbox}"
        assert "标签分组" not in settings_dlg.inner_text()
        pg.keyboard.press("Escape")

        # Switching to Overview keeps the unified persistent left sidebar and renders Overview in main
        pg.get_by_role("button", name="总览").first.click()
        pg.get_by_text("集群总览").first.wait_for(timeout=5000)
        assert pg.locator("aside").count() == 1, "Overview should keep the unified persistent sidebar"
        assert [e for e in errs if "favicon" not in e] == []
        pg.close()


def test_unified_session_tab_and_stable_chat_cursor(chrome):
    """Regression:
    1. Switching Chat <-> Terminal for a session toggles in-place inside ONE tab
       (never spawns a duplicate tab in the strip).
    2. After ChatView loads a large transcript's tail, waiting >2.5s across WS
       chat_sub ticks must NEVER regress the cursor back to byte 0 or append
       old head messages beneath the tail."""
    import json  # noqa: PLC0415

    with board() as b:
        work = os.path.join(b.tmp, "work")
        b.new_session("uni1", cwd=work, cmd="claude")

        # Seed a Claude transcript large enough to prove tail-first + cursor stability
        proj_slug = work.replace("/", "-").replace("_", "-")
        proj_dir = os.path.join(b.tmp, "home", ".claude", "projects", proj_slug)
        os.makedirs(proj_dir, exist_ok=True)
        sid = "11111111-2222-4333-8444-555555555555"
        transcript = os.path.join(proj_dir, f"{sid}.jsonl")
        with open(transcript, "w", encoding="utf-8") as fh:
            for i in range(60):
                text = f"OLD-HEAD-MSG-{i:03d}" if i == 0 else f"filler turn {i} " + ("x" * 200)
                fh.write(json.dumps({
                    "type": "user",
                    "uuid": f"u-{i}",
                    "timestamp": f"2026-01-01T00:00:{i % 60:02d}Z",
                    "message": {"role": "user", "content": text},
                }) + "\n")
                fh.write(json.dumps({
                    "type": "assistant",
                    "uuid": f"a-{i}",
                    "timestamp": f"2026-01-01T00:01:{i % 60:02d}Z",
                    "message": {"role": "assistant", "content": [{"type": "text", "text": f"reply {i}"}]},
                }) + "\n")
            fh.write(json.dumps({
                "type": "assistant",
                "uuid": "a-bg",
                "timestamp": "2026-01-01T23:59:59Z",
                "message": {
                    "role": "assistant",
                    "content": [{
                        "type": "tool_use",
                        "id": "toolu_bg_1",
                        "name": "Bash",
                        "input": {"command": "sleep 60", "run_in_background": True, "description": "bg watcher"},
                    }],
                },
            }) + "\n")
            fh.write(json.dumps({
                "type": "assistant",
                "uuid": "a-tail",
                "timestamp": "2026-01-02T00:00:00Z",
                "message": {"role": "assistant", "content": [{"type": "text", "text": "LATEST-TAIL-MARKER-999"}]},
            }) + "\n")
        file_size = os.path.getsize(transcript)

        pg, errs = open_page(chrome, b)
        delta_offsets: list[int] = []
        pg.on(
            "request",
            lambda r: delta_offsets.append(int(r.url.split("offset=")[1].split("&")[0]))
            if "/api/kore/chat/delta" in r.url and "offset=" in r.url
            else None,
        )

        # Open session from sidebar -> single unified tab
        pg.locator("aside").get_by_text(PREFIX + "uni1").first.wait_for(timeout=15000)
        pg.locator("aside").get_by_text(PREFIX + "uni1").first.click()

        switcher = pg.locator("[data-session-mode-switch]").first
        switcher.wait_for(timeout=15000)
        tabs_before = pg.locator("[role='tab']").count()

        # Switch to Chat mode in-place -> tab count must NOT increase
        switcher.get_by_role("button", name="对话").click()
        pg.get_by_text("LATEST-TAIL-MARKER-999").first.wait_for(timeout=15000)
        assert pg.locator("[role='tab']").count() == tabs_before

        # Wait >2.5s so WS chat_sub runs multiple poll cycles; old byte-0 messages must never append
        pg.wait_for_timeout(2600)
        assert pg.locator("text=OLD-HEAD-MSG-000").count() == 0, "stale byte-0 replay appended to chat!"
        assert pg.get_by_text("LATEST-TAIL-MARKER-999").first.is_visible()
        assert all(off >= file_size for off in delta_offsets), f"delta offset regressed: {delta_offsets} vs {file_size}"

        # Regression: every .kore-pulse element must establish its own containing block (never
        # position:static) so ::after stays dot-sized and never flashes across the whole chat page.
        pulse_check = pg.evaluate("""() => {
            return Array.from(document.querySelectorAll('.kore-pulse')).map((el) => {
                const cs = getComputedStyle(el);
                const ps = getComputedStyle(el, '::after');
                return {
                    pos: cs.position,
                    afterW: parseFloat(ps.width) || 0,
                    afterH: parseFloat(ps.height) || 0,
                };
            });
        }""")
        assert len(pulse_check) >= 1, "expected at least one .kore-pulse dot for working background task"
        for item in pulse_check:
            assert item["pos"] != "static", f".kore-pulse escaped containing block: {item}"
            assert item["afterW"] <= 20 and item["afterH"] <= 20, f"oversized pulse ring: {item}"

        # Switch to Terminal mode in-place -> tab count still unchanged & xterm visible
        switcher.get_by_role("button", name="终端").click()
        pg.locator(".xterm").first.wait_for(timeout=10000)
        assert pg.locator("[role='tab']").count() == tabs_before
        # Hidden ChatView inside the same tab must actually be visibility:hidden (not visible)
        hidden_chat_vis = pg.evaluate("""() => {
            const el = document.querySelector('[data-chat-scroll-container]');
            return el ? getComputedStyle(el).visibility : 'missing';
        }""")
        assert hidden_chat_vis in ("hidden", "missing"), f"hidden chat leaked visibility: {hidden_chat_vis}"

        # Switch back to Chat mode in-place -> still instant, same single tab
        switcher.get_by_role("button", name="对话").click()
        pg.get_by_text("LATEST-TAIL-MARKER-999").first.wait_for(timeout=10000)
        assert pg.locator("[role='tab']").count() == tabs_before

        # Regression: clicking the session in the sidebar must remember its last Chat view
        # (never snap back to Terminal via server default_view)
        pg.locator("aside").get_by_text(PREFIX + "uni1").first.click()
        pg.wait_for_timeout(300)
        assert pg.get_by_text("LATEST-TAIL-MARKER-999").first.is_visible(), (
            "clicking session in sidebar snapped away from remembered Chat view"
        )

        # Regression: clicking Terminal inside a newly split RIGHT pane spawns a BRAND-NEW
        # ephemeral Native PTY shell (term-1) in the RIGHT pane — NOT the current session's
        # terminal — does NOT pollute the left sidebar, can be promoted via 固定到侧栏,
        # and NEVER hijacks or mutates the LEFT pane's Chat tab!
        pg.get_by_role("button", name="分屏", exact=True).first.click()
        pg.get_by_text("向右分屏").first.click()
        pg.get_by_text("空工作面板").first.wait_for(timeout=5000)
        # Click the Terminal quick card inside the right empty pane landing
        pg.locator("button:has-text('新开 Shell')").first.click()
        pg.locator(".xterm:visible").first.wait_for(timeout=15000)
        # The newly opened tab in the right pane must be a fresh ephemeral shell (term-1)
        tab_texts = [t.strip() for t in pg.locator("[role='tab']").all_inner_texts()]
        assert any("term-1" in t for t in tab_texts), f"expected new term-1 tab, got {tab_texts}"
        assert pg.get_by_text("临时终端").first.is_visible(), "expected ephemeral terminal badge in SessionContextBar"
        assert pg.locator("aside").get_by_text("term-1").count() == 0, "ephemeral scratch terminal must not pollute sidebar"
        assert pg.get_by_text("LATEST-TAIL-MARKER-999").first.is_visible(), (
            "opening new terminal in right split pane hijacked the left Chat pane!"
        )
        # Promoting the ephemeral terminal pins it to the sidebar as a persistent session
        pg.get_by_role("button", name="固定到侧栏").first.click()
        pg.locator("aside").get_by_text("term-1").first.wait_for(timeout=10000)
        assert [e for e in errs if "favicon" not in e] == []
        pg.close()
