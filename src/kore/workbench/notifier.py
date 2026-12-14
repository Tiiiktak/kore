"""Server-side notification dispatcher for Kore (Infoflow / Feishu / DingTalk / Bark / ntfy / Webhook).

Pure Python standard library. Watches session state transitions (waiting / done / error)
and dispatches rich, deep-linked alerts to configured channels even when no browser tab is
open or the user's phone is outside the intranet.
"""
from __future__ import annotations

import collections
import datetime
import json
import os
import re
import secrets
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from typing import Any

CHANNEL_KINDS = ("infoflow", "feishu", "dingtalk", "bark", "ntfy", "webhook")
_QUIET_RE = re.compile(r"^([01]\d|2[0-3]):([0-5]\d)-([01]\d|2[0-3]):([0-5]\d)$")

_EVENT_TITLES = {
    "waiting": "等待审批 / 回复",
    "done": "已完成本轮任务",
    "error": "执行出错",
}


def default_notification_config() -> dict[str, Any]:
    return {
        "enabled": False,
        "events": {"waiting": True, "done": True, "error": True},
        "cooldown_s": 30,
        "quiet_hours": "",
        "external_url": "",
        "channels": [],
    }


def sanitize_notification_config(raw: Any) -> dict[str, Any]:
    """Validate and normalize notification config stored in platform config.json."""
    base = default_notification_config()
    if not isinstance(raw, dict):
        return base

    base["enabled"] = bool(raw.get("enabled", False))
    raw_ev = raw.get("events")
    if isinstance(raw_ev, dict):
        base["events"] = {
            "waiting": bool(raw_ev.get("waiting", True)),
            "done": bool(raw_ev.get("done", True)),
            "error": bool(raw_ev.get("error", True)),
        }
    try:
        base["cooldown_s"] = max(0, min(3600, int(raw.get("cooldown_s", 30))))
    except (TypeError, ValueError):
        base["cooldown_s"] = 30

    qh = str(raw.get("quiet_hours") or "").strip()
    base["quiet_hours"] = qh if _QUIET_RE.match(qh) else ""

    ext = str(raw.get("external_url") or "").strip().rstrip("/")
    if ext and ext.startswith(("http://", "https://")) and len(ext) <= 512:
        base["external_url"] = ext
    else:
        base["external_url"] = ""

    channels: list[dict[str, Any]] = []
    seen_ids: set[str] = set()
    raw_channels = raw.get("channels")
    if isinstance(raw_channels, list):
        for ch in raw_channels[:16]:
            if not isinstance(ch, dict):
                continue
            cid = re.sub(r"[^A-Za-z0-9_-]", "", str(ch.get("id") or "").strip())[:40]
            if not cid:
                cid = f"ch_{secrets.token_hex(4)}"
            if cid in seen_ids:
                continue
            seen_ids.add(cid)
            kind = str(ch.get("kind") or "webhook").strip().lower()
            if kind not in CHANNEL_KINDS:
                kind = "webhook"
            url = str(ch.get("url") or "").strip()
            if url and (not url.startswith(("http://", "https://")) or len(url) > 1024):
                url = ""
            name = str(ch.get("name") or kind).strip()[:48] or kind
            secret = str(ch.get("secret") or "").strip()[:512]
            group_id = str(ch.get("group_id") or "").strip()[:64]
            channels.append({
                "id": cid,
                "name": name,
                "kind": kind,
                "enabled": bool(ch.get("enabled", True)),
                "url": url,
                "secret": secret,
                "group_id": group_id,
            })
    base["channels"] = channels
    return base


def _in_quiet_hours(quiet_hours: str, now_dt: datetime.datetime | None = None) -> bool:
    m = _QUIET_RE.match(quiet_hours or "")
    if not m:
        return False
    sh, sm, eh, em = int(m.group(1)), int(m.group(2)), int(m.group(3)), int(m.group(4))
    start_m = sh * 60 + sm
    end_m = eh * 60 + em
    if start_m == end_m:
        return False
    dt = now_dt or datetime.datetime.now()
    cur_m = dt.hour * 60 + dt.minute
    if start_m < end_m:
        return start_m <= cur_m < end_m
    return cur_m >= start_m or cur_m < end_m


def _build_channel_request(
    channel: dict[str, Any],
    *,
    event: str,
    title: str,
    body: str,
    link: str,
    meta: dict[str, Any],
) -> tuple[str, bytes, dict[str, str]]:
    kind = channel["kind"]
    url = channel["url"]
    secret = channel.get("secret") or ""
    group_id = channel.get("group_id") or ""
    headers: dict[str, str] = {"Content-Type": "application/json; charset=utf-8"}

    if kind == "infoflow":
        md_lines = [f"**{title}**", body]
        if link:
            md_lines.append(f"[打开 Kore 会话]({link})")
        md = "\n\n".join(x for x in md_lines if x)
        payload: dict[str, Any] = {
            "message": {
                "header": {"toid": [int(group_id)] if group_id.isdigit() else ([group_id] if group_id else [])},
                "body": [{"type": "MD", "content": md}],
            }
        }
        if not payload["message"]["header"]["toid"]:
            del payload["message"]["header"]
        if secret:
            headers["Authorization"] = f"Bearer {secret}"
        return url, json.dumps(payload, ensure_ascii=False).encode("utf-8"), headers

    if kind == "feishu":
        lines = [body]
        if link:
            lines.append(f"[立即打开 Kore]({link})")
        payload = {
            "msg_type": "interactive",
            "card": {
                "header": {
                    "title": {"tag": "plain_text", "content": title},
                    "template": "orange" if event == "waiting" else ("red" if event == "error" else "green"),
                },
                "elements": [
                    {"tag": "markdown", "content": "\n".join(x for x in lines if x)},
                ],
            },
        }
        return url, json.dumps(payload, ensure_ascii=False).encode("utf-8"), headers

    if kind == "dingtalk":
        md_text = f"### {title}\n\n{body}" + (f"\n\n[打开 Kore]({link})" if link else "")
        payload = {"msgtype": "markdown", "markdown": {"title": title, "text": md_text}}
        return url, json.dumps(payload, ensure_ascii=False).encode("utf-8"), headers

    if kind == "bark":
        payload = {
            "title": title,
            "body": body,
            "group": "Kore",
            "sound": "minuet" if event == "waiting" else "glass",
        }
        if link:
            payload["url"] = link
        if secret:
            headers["Authorization"] = f"Bearer {secret}"
        return url, json.dumps(payload, ensure_ascii=False).encode("utf-8"), headers

    if kind == "ntfy":
        headers = {
            "Content-Type": "text/plain; charset=utf-8",
            "Title": title.encode("ascii", errors="replace").decode("ascii") or "Kore",
            "Priority": "high" if event in ("waiting", "error") else "default",
            "Tags": "bell" if event == "waiting" else ("x" if event == "error" else "white_check_mark"),
        }
        if link:
            headers["Click"] = link
        if secret:
            headers["Authorization"] = f"Bearer {secret}"
        return url, f"{title}\n{body}".encode("utf-8"), headers

    # Generic JSON webhook
    payload = {
        "source": "kore",
        "event": event,
        "title": title,
        "body": body,
        "url": link,
        "ts": time.time(),
        **meta,
    }
    if secret:
        headers["Authorization"] = f"Bearer {secret}"
    return url, json.dumps(payload, ensure_ascii=False).encode("utf-8"), headers


def _is_direct_host(url: str) -> bool:
    host = (urllib.parse.urlsplit(url).hostname or "").lower()
    if not host:
        return False
    if host in ("localhost", "127.0.0.1", "::1"):
        return True
    if host.startswith(("10.", "192.168.", "172.16.", "172.17.", "172.18.", "172.19.", "172.2", "172.3")):
        return True
    if host.endswith((".local", ".internal")):
        return True
    no_proxy = (os.environ.get("no_proxy") or os.environ.get("NO_PROXY") or "").strip()
    if no_proxy:
        for pat in no_proxy.split(","):
            p = pat.strip().lower().lstrip("*.")
            if p and (host == p or host.endswith("." + p)):
                return True
    return False


def _post_channel(
    channel: dict[str, Any],
    *,
    event: str,
    title: str,
    body: str,
    link: str,
    meta: dict[str, Any],
    timeout_s: float = 8.0,
) -> dict[str, Any]:
    t0 = time.monotonic()
    cid = channel.get("id", "")
    name = channel.get("name", "")
    kind = channel.get("kind", "webhook")
    if not channel.get("url"):
        return {
            "id": cid, "name": name, "kind": kind, "ok": False,
            "status": 0, "error": "Webhook URL 未配置", "latency_ms": 0, "ts": time.time(),
        }
    try:
        req_url, data, headers = _build_channel_request(
            channel, event=event, title=title, body=body, link=link, meta=meta,
        )
        req = urllib.request.Request(req_url, data=data, headers=headers, method="POST")
        opener = (
            urllib.request.build_opener(urllib.request.ProxyHandler({}))
            if _is_direct_host(req_url)
            else urllib.request.build_opener()
        )
        with opener.open(req, timeout=timeout_s) as resp:
            status = int(getattr(resp, "status", 200))
            resp_preview = resp.read(256).decode("utf-8", errors="replace").strip()
            ok = 200 <= status < 300
            return {
                "id": cid, "name": name, "kind": kind, "ok": ok,
                "status": status, "error": "" if ok else (resp_preview or f"HTTP {status}"),
                "latency_ms": int((time.monotonic() - t0) * 1000), "ts": time.time(),
            }
    except urllib.error.HTTPError as exc:
        err_body = ""
        try:
            err_body = exc.read(200).decode("utf-8", errors="replace").strip()
        except Exception:  # noqa: BLE001
            pass
        return {
            "id": cid, "name": name, "kind": kind, "ok": False,
            "status": int(exc.code), "error": f"HTTP {exc.code}: {err_body}"[:240],
            "latency_ms": int((time.monotonic() - t0) * 1000), "ts": time.time(),
        }
    except Exception as exc:  # noqa: BLE001
        return {
            "id": cid, "name": name, "kind": kind, "ok": False,
            "status": 0, "error": f"{type(exc).__name__}: {exc}"[:240],
            "latency_ms": int((time.monotonic() - t0) * 1000), "ts": time.time(),
        }


class NotificationEngine:
    """Edge-triggered multi-channel server-side notifier with cooldown and receipt history."""

    def __init__(self) -> None:
        self._lock = threading.RLock()
        self._seeded = False
        self._known_since: dict[str, tuple[str, float]] = {}
        self._last_sent_at: dict[str, float] = {}
        self._history: collections.deque[dict[str, Any]] = collections.deque(maxlen=40)

    def _record(self, entry: dict[str, Any]) -> None:
        with self._lock:
            self._history.appendleft(entry)

    def history(self) -> list[dict[str, Any]]:
        with self._lock:
            return list(self._history)

    def _effective_link(self, base_url: str, node_ip: str, name: str) -> str:
        clean = (base_url or "").strip().rstrip("/")
        if not clean:
            return ""
        if node_ip and name:
            qs = urllib.parse.urlencode({"session": f"{node_ip}/{name}"})
            return f"{clean}/?{qs}"
        return clean

    def dispatch_event(
        self,
        cfg: dict[str, Any],
        *,
        event: str,
        title: str,
        body: str,
        node_ip: str = "",
        session_name: str = "",
        base_url: str = "",
        channel_id: str | None = None,
        sync: bool = False,
    ) -> list[dict[str, Any]]:
        norm = sanitize_notification_config(cfg)
        channels = norm["channels"]
        if channel_id:
            targets = [c for c in channels if c["id"] == channel_id]
        else:
            targets = [c for c in channels if c.get("enabled") and c.get("url")]
        if not targets:
            return []

        eff_base = norm["external_url"] or base_url
        link = self._effective_link(eff_base, node_ip, session_name)
        meta = {"node_ip": node_ip, "session": session_name}

        def _run() -> list[dict[str, Any]]:
            results: list[dict[str, Any]] = []
            for ch in targets:
                res = _post_channel(
                    ch, event=event, title=title, body=body, link=link, meta=meta,
                )
                self._record({**res, "event": event, "title": title, "session": session_name})
                results.append(res)
            return results

        if sync:
            return _run()
        threading.Thread(target=_run, name="kore-notify-send", daemon=True).start()
        return []

    def process_roster(
        self,
        roster: dict[str, Any],
        cfg: dict[str, Any],
        *,
        base_url: str = "",
        labels: dict[str, Any] | None = None,
    ) -> int:
        """Inspect a roster snapshot and fire notifications on newly entered alert states."""
        if not isinstance(roster, dict) or roster.get("ok") is False:
            return 0
        sessions = roster.get("sessions")
        if not isinstance(sessions, list):
            return 0

        norm = sanitize_notification_config(cfg)
        prefix = str(roster.get("prefix") or "kore-")
        sess_labels = (labels or {}).get("sessions") if isinstance(labels, dict) else {}
        if not isinstance(sess_labels, dict):
            sess_labels = {}

        now = time.time()
        to_fire: list[tuple[str, str, str, str, str]] = []

        with self._lock:
            for s in sessions:
                if not isinstance(s, dict):
                    continue
                node_ip = str(s.get("node_ip") or "")
                name = str(s.get("name") or "")
                if not node_ip or not name:
                    continue
                skey = f"{node_ip}/{name}"
                state = str(s.get("state") or s.get("agent_state") or "").lower()
                if state not in ("waiting", "done", "error"):
                    self._known_since[skey] = (state, float(s.get("state_since") or 0))
                    continue

                since = float(s.get("state_since") or 0)
                prev = self._known_since.get(skey)
                if prev == (state, since):
                    continue
                self._known_since[skey] = (state, since)

                if not self._seeded:
                    continue
                if not norm["enabled"]:
                    continue
                if not norm["events"].get(state, False):
                    continue
                if _in_quiet_hours(norm["quiet_hours"]):
                    continue
                last_at = self._last_sent_at.get(skey, 0.0)
                if norm["cooldown_s"] > 0 and (now - last_at) < norm["cooldown_s"]:
                    continue

                self._last_sent_at[skey] = now
                lbl = sess_labels.get(skey)
                disp = (
                    str(lbl.get("name")).strip()
                    if isinstance(lbl, dict) and lbl.get("name")
                    else (name[len(prefix):] if prefix and name.startswith(prefix) else name)
                )
                status_text = _EVENT_TITLES.get(state, state)
                title = f"[Kore] {disp} · {status_text}"
                cwd = str(s.get("live_cwd") or s.get("cwd") or "")
                prov = str(s.get("provider") or "").upper()
                detail_parts = [p for p in [node_ip, prov, cwd] if p]
                body = " · ".join(detail_parts) or f"会话 {disp} 进入 {state} 状态"
                to_fire.append((state, title, body, node_ip, name))

            self._seeded = True

        for ev_kind, title, body, node_ip, name in to_fire:
            self.dispatch_event(
                norm,
                event=ev_kind,
                title=title,
                body=body,
                node_ip=node_ip,
                session_name=name,
                base_url=base_url,
                sync=False,
            )
        return len(to_fire)
