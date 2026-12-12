"""Session share links: narrow, expiring, revocable capabilities for ONE session.

The board token drives every pane on every node, so it can never be handed out. A share is
the opposite: one session, one scope, one content mode, a deadline.

  scope "read"  — read-only access to the shared surface(s)
  scope "chat"  — also send a message (single- or multi-line) and receive the agent's reply

  mode "both"     — share both structured conversation (Chat) and terminal screen (default)
  mode "chat"     — share structured conversation only
  mode "terminal" — share terminal screen only

Only the token's sha256 is stored (in STATE_HOME — durable, rarely written, so it may live
on a shared home); the token itself is shown once, at creation. Records are kept in memory
after the first read: this module is the only writer, and lookups happen per request.
"""
from __future__ import annotations

import hashlib
import json
import os
import re
import secrets
import threading
import time
from typing import Any

SCOPES = ("read", "chat")
MODES = ("both", "chat", "terminal")
VIEWS = ("chat", "terminal")
TTL_CHOICES = (3600, 86400, 7 * 86400)   # 1h / 24h / 7d — what the UI offers
MAX_TTL = 30 * 86400
CHAT_PER_MINUTE = 30                     # per share, on top of koreops' global write limit
MAX_LABEL_CHARS = 120

_ANSI_RE = re.compile(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)")


def _hash(token: str) -> str:
    return hashlib.sha256(token.encode("utf-8")).hexdigest()


def strip_ansi(text: str) -> str:
    return _ANSI_RE.sub("", text or "")


def normalize_mode(mode: str | None) -> str:
    m = str(mode or "").strip().lower()
    return m if m in MODES else "both"


def normalize_default_view(mode: str, default_view: str | None = "") -> str:
    m = normalize_mode(mode)
    if m == "chat":
        return "chat"
    if m == "terminal":
        return "terminal"
    dv = str(default_view or "").strip().lower()
    return dv if dv in VIEWS else "chat"


def can_read_chat(rec: dict[str, Any]) -> bool:
    return normalize_mode(rec.get("mode")) in ("both", "chat")


def can_read_terminal(rec: dict[str, Any]) -> bool:
    return normalize_mode(rec.get("mode")) in ("both", "terminal")


class ShareStore:
    def __init__(self, path: str) -> None:
        self.path = path
        self._mu = threading.Lock()
        self._recs: dict[str, dict[str, Any]] | None = None   # id -> record
        self._hits: dict[str, list[float]] = {}               # id -> chat send times

    # -- persistence ----------------------------------------------------------------
    def _load(self) -> dict[str, dict[str, Any]]:
        if self._recs is None:
            try:
                with open(self.path, encoding="utf-8") as f:
                    d = json.load(f)
                self._recs = {k: v for k, v in d.items() if isinstance(v, dict)} \
                    if isinstance(d, dict) else {}
            except (OSError, ValueError):
                self._recs = {}
        return self._recs

    def _save(self) -> None:
        recs = self._load()
        now = time.time()
        # Drop long-dead records so the file doesn't grow forever (a week past expiry/revoke).
        for sid in [k for k, r in recs.items()
                    if (r.get("revoked_at") or r.get("expires_at", 0)) < now - 7 * 86400]:
            del recs[sid]
        os.makedirs(os.path.dirname(self.path) or ".", exist_ok=True)
        tmp = f"{self.path}.tmp.{os.getpid()}"
        with open(tmp, "w", encoding="utf-8") as f:
            json.dump(recs, f, ensure_ascii=False)
        os.chmod(tmp, 0o600)          # hashes only, but still nobody else's business
        os.replace(tmp, self.path)

    # -- owner side (board token) -----------------------------------------------------
    def create(
        self,
        node_ip: str,
        name: str,
        scope: str,
        ttl_s: int,
        label: str = "",
        *,
        mode: str = "both",
        default_view: str = "",
    ) -> dict[str, Any]:
        if scope not in SCOPES:
            raise ValueError(f"scope must be one of {SCOPES}")
        eff_mode = str(mode or "both").strip().lower()
        if eff_mode not in MODES:
            raise ValueError(f"mode must be one of {MODES}")
        eff_view = normalize_default_view(eff_mode, default_view)
        ttl_s = int(ttl_s)
        if not 60 <= ttl_s <= MAX_TTL:
            raise ValueError(f"ttl_s must be between 60 and {MAX_TTL}")
        label = str(label or "").strip()[:MAX_LABEL_CHARS]
        if any(ord(c) < 32 for c in label):
            raise ValueError("label: no control characters")
        token = secrets.token_urlsafe(24)
        now = time.time()
        rec = {
            "id": secrets.token_hex(4),
            "hash": _hash(token),
            "node_ip": node_ip,
            "name": name,
            "scope": scope,
            "mode": eff_mode,
            "default_view": eff_view,
            "label": label,
            "created_at": now,
            "expires_at": now + ttl_s,
            "revoked_at": None,
        }
        with self._mu:
            self._load()[rec["id"]] = rec
            self._save()
        return {**self.public(rec), "token": token}

    def list(self, node_ip: str, name: str) -> list[dict[str, Any]]:
        now = time.time()
        with self._mu:
            recs = [r for r in self._load().values()
                    if r["node_ip"] == node_ip and r["name"] == name
                    and not r.get("revoked_at") and r["expires_at"] > now]
        return [self.public(r) for r in sorted(recs, key=lambda r: r["created_at"])]

    def revoke(self, share_id: str) -> bool:
        with self._mu:
            rec = self._load().get(share_id)
            if not rec or rec.get("revoked_at"):
                return False
            rec["revoked_at"] = time.time()
            self._save()
            return True

    # -- recipient side (share token) -------------------------------------------------
    def lookup(self, token: str) -> dict[str, Any] | None:
        """The live record for a token, or None (unknown, revoked or expired). The token is
        random, so finding its hash among the records is the whole check."""
        if not token or len(token) > 64:
            return None
        h = _hash(token)
        now = time.time()
        with self._mu:
            for r in self._load().values():
                if secrets.compare_digest(r["hash"], h):
                    if r.get("revoked_at") or r["expires_at"] <= now:
                        return None
                    out = dict(r)
                    out["mode"] = normalize_mode(out.get("mode"))
                    out["default_view"] = normalize_default_view(out["mode"], out.get("default_view"))
                    return out
        return None

    def chat_allowed(self, share_id: str) -> bool:
        """Per-share chat budget, CHAT_PER_MINUTE over a sliding minute (in memory)."""
        now = time.time()
        with self._mu:
            hits = [t for t in self._hits.get(share_id, []) if now - t < 60]
            if len(hits) >= CHAT_PER_MINUTE:
                self._hits[share_id] = hits
                return False
            hits.append(now)
            self._hits[share_id] = hits
            return True

    @staticmethod
    def public(rec: dict[str, Any]) -> dict[str, Any]:
        mode = normalize_mode(rec.get("mode"))
        default_view = normalize_default_view(mode, rec.get("default_view"))
        return {
            "id": rec["id"],
            "node_ip": rec["node_ip"],
            "name": rec["name"],
            "scope": rec["scope"],
            "mode": mode,
            "default_view": default_view,
            "label": rec.get("label", ""),
            "created_at": rec["created_at"],
            "expires_at": rec["expires_at"],
        }


def reply_after(screen: str, message: str) -> str:
    """The agent's answer, cut from the screen: everything after the LAST line carrying the
    message we sent (Claude Code echoes the prompt). The whole screen if it isn't found."""
    lines = screen.splitlines()
    probe = message.strip()[:60]
    if probe:
        for i in range(len(lines) - 1, -1, -1):
            if probe in lines[i]:
                return "\n".join(lines[i + 1:]).strip("\n")
    return screen


def extract_latest_assistant_reply(events: list[dict[str, Any]], after_ts: float = 0.0) -> str:
    """Return the latest non-empty assistant_message text from normalized ChatEvents."""
    for ev in reversed(events or []):
        if not isinstance(ev, dict):
            continue
        if ev.get("type") != "assistant_message":
            continue
        ts = float(ev.get("ts") or 0.0)
        if after_ts > 0 and ts > 0 and ts < after_ts - 1.0:
            break
        text = str(ev.get("text") or "").strip()
        if text:
            return text
    return ""


def _compact_one_line(val: Any, limit: int = 160) -> str:
    if isinstance(val, (dict, list)):
        raw = json.dumps(val, ensure_ascii=False)
    else:
        raw = str(val or "")
    flat = re.sub(r"\s+", " ", raw).strip()
    return flat if len(flat) <= limit else flat[:limit - 1] + "…"


def render_chat_events_markdown(
    events: list[dict[str, Any]],
    *,
    include_thinking: bool = False,
) -> str:
    """Render normalized ChatEvent v1 records as clean, token-efficient Markdown for Agents."""
    if not events:
        return "_No conversation messages yet._"
    results: dict[str, dict[str, Any]] = {}
    for ev in events:
        if isinstance(ev, dict) and ev.get("type") == "tool_result" and ev.get("tool_id"):
            results[str(ev["tool_id"])] = ev

    blocks: list[str] = []
    for ev in events:
        if not isinstance(ev, dict):
            continue
        etype = str(ev.get("type") or "")
        if etype == "user_message":
            txt = str(ev.get("text") or "").strip()
            if txt:
                blocks.append(f"### User\n\n{txt}")
        elif etype == "assistant_message":
            txt = str(ev.get("text") or "").strip()
            if txt:
                blocks.append(f"### Assistant\n\n{txt}")
        elif etype == "thinking" and include_thinking:
            txt = str(ev.get("text") or "").strip()
            if txt:
                blocks.append(f"<details><summary>Thinking</summary>\n\n{txt}\n\n</details>")
        elif etype == "tool_start":
            tname = str(ev.get("name") or "tool")
            summary = str(ev.get("summary") or "").strip() or _compact_one_line(ev.get("input"), 140)
            tid = str(ev.get("tool_id") or "")
            res = results.get(tid)
            if res is not None:
                status = "error" if res.get("is_error") else "ok"
                out_s = _compact_one_line(res.get("output"), 180)
                line = f"- **Tool `{tname}`**: {summary} → `{status}`"
                if out_s:
                    line += f" ({out_s})"
                blocks.append(line)
            else:
                blocks.append(f"- **Tool `{tname}`**: {summary}")
        elif etype == "file_change":
            fpath = str(ev.get("path") or "")
            kind = str(ev.get("kind") or "edit")
            if fpath:
                blocks.append(f"- **File `{kind}`**: `{fpath}`")
        elif etype == "permission_request":
            tname = str(ev.get("tool_name") or "action")
            desc = _compact_one_line(ev.get("description"), 160)
            state = "resolved" if ev.get("resolved") else "pending"
            blocks.append(f"> **Permission ({state})**: `{tname}` — {desc}")
        elif etype == "plan_review":
            title = str(ev.get("title") or "Plan Review")
            state = str(ev.get("status") or "pending")
            blocks.append(f"> **Plan Review ({state})**: {title}")
    return "\n\n".join(blocks) if blocks else "_No conversation messages yet._"


def render_share_markdown(
    info: dict[str, Any],
    *,
    chat_data: dict[str, Any] | None = None,
    terminal_data: dict[str, Any] | None = None,
    api_base: str = "",
    include_thinking: bool = False,
) -> str:
    """Render a complete, self-describing Agent-friendly Markdown view of a shared session."""
    session = str(info.get("session") or info.get("name") or "session")
    node = str(info.get("node") or info.get("node_ip") or "")
    mode = normalize_mode(info.get("mode"))
    scope = str(info.get("scope") or "read")
    provider = str(info.get("provider") or (chat_data or {}).get("provider") or "")
    status = str(info.get("status") or (chat_data or {}).get("status") or (terminal_data or {}).get("state") or "idle")
    expires_iso = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(float(info.get("expires_at") or 0)))

    lines: list[str] = [
        f"# Kore Shared Session: {session}",
        "",
        f"- **Node**: `{node}`",
        f"- **Mode**: `{mode}` (`chat`={str(can_read_chat(info)).lower()}, `terminal`={str(can_read_terminal(info)).lower()})",
        f"- **Scope**: `{scope}` (`can_chat`={str(scope == 'chat').lower()})",
    ]
    if provider:
        lines.append(f"- **Provider**: `{provider}`")
    if status:
        lines.append(f"- **Status**: `{status}`")
    if info.get("label"):
        lines.append(f"- **Label**: {info['label']}")
    lines.append(f"- **Expires**: `{expires_iso}`")

    if api_base:
        lines.extend(["", "## Agent API", ""])
        lines.append(f"- Discovery JSON: `GET {api_base}`")
        lines.append(f"- Full Markdown Export: `GET {api_base}/export?format=md`")
        if can_read_chat(info):
            lines.append(f"- Chat History (JSON/MD): `GET {api_base}/chat?limit=80&format=json|md`")
            lines.append(f"- Chat Incremental Delta: `GET {api_base}/chat/delta?offset=0&inode=0`")
        if can_read_terminal(info):
            lines.append(f"- Terminal Screen (JSON/TXT): `GET {api_base}/read?ansi=0&format=txt|json`")
        if scope == "chat":
            lines.append(
                f"- Send Message: `POST {api_base}/send` with JSON `{{\"message\": \"...\", \"wait\": true}}`"
            )

    if chat_data is not None and can_read_chat(info):
        lines.extend(["", "## Conversation", ""])
        if chat_data.get("transcript_bound") is False and not (chat_data.get("events") or []):
            lines.append("_No active conversation transcript bound yet._")
        else:
            lines.append(
                render_chat_events_markdown(
                    list(chat_data.get("events") or []),
                    include_thinking=include_thinking,
                )
            )

    if terminal_data is not None and can_read_terminal(info):
        raw_screen = strip_ansi(str(terminal_data.get("output") or "")).rstrip()
        lines.extend(["", "## Terminal Screen", "", "```text", raw_screen or "(empty)", "```"])

    return "\n".join(lines).rstrip() + "\n"
