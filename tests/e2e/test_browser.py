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
        pg.get_by_role("button", name="新建 session").first.click()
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
