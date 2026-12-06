"""Bounded, O(1) subagent transcript discovery and resolution (pure stdlib).

Supports:
  - Claude Code: single-directory `os.scandir` of `<session_stem>/subagents/agent-*.jsonl`
    paired with sibling `agent-<id>.meta.json`.
  - Antigravity (`agy`): bounded tail scan (<= 2 MiB) of the main conversation transcript
    for `invoke_subagent` results carrying `conversationId`, parent `[Message]` completion
    deliveries, and sibling Swarm `members.json` manifests, resolved O(1) under
    `~/.gemini/antigravity-cli/brain/<sub_cid>/.system_generated/logs/`.
  - Codex (`codex`): bounded tail scan (<= 2 MiB) of the parent rollout for `spawn_agent`
    / `agent_id` references plus bounded single-directory sibling `session_meta` check for
    `parent_thread_id`, resolved under `~/.codex/sessions/`.
  - Shell / other: returns empty list / empty path.

Never recursively globs `$HOME`.
"""
from __future__ import annotations

import collections
import json
import os
import re
import time
from typing import Any

from .binding import extract_agy_conversation_id
from .events import normalize_ts
from .transcript import (
    _normalize_provider,
    resolve_provider_transcript,
    validate_transcript_path,
)

_SAFE_AGENT_ID_RE = re.compile(r"^[A-Za-z0-9._-]{1,128}$")
_AGY_CONV_ID_RE = re.compile(r'"conversationId"\s*:\s*"([A-Za-z0-9._-]{1,128})"')
_AGY_MSG_SENDER_RE = re.compile(
    r"(?m)^\[Message\]\s+timestamp=(\S+)\s+sender=([A-Za-z0-9._-]{4,128})\s+priority=\S+\s+content=",
)
_AGY_SUBAGENT_IDLE_ID_RE = re.compile(
    r"Subagent\s+([A-Za-z0-9._-]{8,128})\s+has gone idle\b",
    flags=re.IGNORECASE,
)
_AGY_SUBAGENT_ERR_ID_RE = re.compile(
    r'subagent\s+.+?\s+with id\s+"([A-Za-z0-9._-]{8,128})"\s+encountered an error',
    flags=re.IGNORECASE,
)
_CODEX_AGENT_ID_RE = re.compile(r'"agent_id"\s*:\s*"([A-Za-z0-9._-]{4,128})"')
_WS_RE = re.compile(r"\s+")

_WORKING_RECENCY_S = 15.0
_MAX_SCAN_BYTES = 2 * 1024 * 1024
_LAST_LINE_TAIL_BYTES = 16 * 1024
_FIRST_LINE_HEAD_BYTES = 4 * 1024
_META_MAX_BYTES = 64 * 1024
_MAX_SIBLING_CODEX_SCAN = 128


def _is_safe_agent_id(agent_id: str) -> bool:
    """Strictly validate *agent_id* against path traversal and control characters."""
    if not isinstance(agent_id, str) or not agent_id:
        return False
    if agent_id in (".", ".."):
        return False
    if "/" in agent_id or "\\" in agent_id or ".." in agent_id or "\x00" in agent_id:
        return False
    return bool(_SAFE_AGENT_ID_RE.match(agent_id))


def _one_line(text: str, max_len: int = 160) -> str:
    flat = _WS_RE.sub(" ", text or "").strip()
    if len(flat) <= max_len:
        return flat
    return flat[: max_len - 1] + "…"


def _read_json_file(path: str, max_bytes: int = _META_MAX_BYTES) -> Any:
    try:
        st = os.stat(path)
        if st.st_size <= 0 or st.st_size > max_bytes:
            return None
        with open(path, "r", encoding="utf-8", errors="replace") as fh:
            return json.load(fh)
    except (OSError, ValueError):
        return None


def _read_json_dict(path: str, max_bytes: int = _META_MAX_BYTES) -> dict[str, Any]:
    data = _read_json_file(path, max_bytes=max_bytes)
    return data if isinstance(data, dict) else {}


def _read_first_jsonl_record(
    path: str,
    head_bytes: int = _FIRST_LINE_HEAD_BYTES,
) -> dict[str, Any] | None:
    """Read the first valid JSON object line from *path* in a single bounded head read."""
    try:
        with open(path, "rb") as fh:
            raw = fh.read(head_bytes)
    except OSError:
        return None
    if not raw:
        return None
    for lb in raw.split(b"\n"):
        stripped = lb.strip()
        if not stripped:
            continue
        try:
            obj = json.loads(stripped.decode("utf-8", errors="replace"))
        except ValueError:
            return None
        return obj if isinstance(obj, dict) else None
    return None


def _read_last_jsonl_record(
    path: str,
    tail_bytes: int = _LAST_LINE_TAIL_BYTES,
) -> dict[str, Any] | None:
    """Read the last valid JSON object line from *path* in a single bounded tail seek."""
    try:
        st = os.stat(path)
        size = st.st_size
    except OSError:
        return None
    if size <= 0:
        return None

    start = max(0, size - tail_bytes)
    try:
        with open(path, "rb") as fh:
            if start > 0:
                fh.seek(start)
            raw = fh.read(tail_bytes)
    except OSError:
        return None

    lines = raw.split(b"\n")
    if start > 0 and lines:
        lines = lines[1:]
    for lb in reversed(lines):
        stripped = lb.strip()
        if not stripped:
            continue
        try:
            obj = json.loads(stripped.decode("utf-8", errors="replace"))
        except ValueError:
            continue
        if isinstance(obj, dict):
            return obj
    return None


def _is_claude_final_record(rec: dict[str, Any] | None) -> bool:
    """Return True if *rec* indicates a completed turn or final result in Claude JSONL."""
    if not isinstance(rec, dict):
        return False
    rtype = str(rec.get("type") or "").strip().lower()
    if rtype == "result":
        return True
    if rtype == "assistant":
        msg = rec.get("message") if isinstance(rec.get("message"), dict) else {}
        stop_reason = str(msg.get("stop_reason") or "").strip().lower()
        if stop_reason == "end_turn":
            return True
        if stop_reason == "tool_use":
            return False
        content = msg.get("content")
        if isinstance(content, list):
            has_tool_use = any(
                isinstance(blk, dict) and blk.get("type") == "tool_use"
                for blk in content
            )
            return not has_tool_use
        if isinstance(content, str) and content.strip():
            return True
    return False


def _infer_claude_subagent_state(tpath: str, mtime: float, now: float) -> str:
    last_rec = _read_last_jsonl_record(tpath)
    if _is_claude_final_record(last_rec):
        return "completed"
    if (now - mtime) <= _WORKING_RECENCY_S:
        return "working"
    return "idle"


def _infer_agy_subagent_state(tpath: str, mtime: float, now: float) -> str:
    last_rec = _read_last_jsonl_record(tpath)
    if isinstance(last_rec, dict):
        rtype = str(last_rec.get("type") or "").upper()
        tool_calls = last_rec.get("tool_calls")
        has_tool_calls = isinstance(tool_calls, list) and len(tool_calls) > 0
        if rtype == "PLANNER_RESPONSE" and not has_tool_calls:
            return "completed"
    if (now - mtime) <= _WORKING_RECENCY_S:
        return "working"
    return "idle"


def _infer_codex_subagent_state(tpath: str, mtime: float, now: float) -> str:
    last_rec = _read_last_jsonl_record(tpath)
    if isinstance(last_rec, dict):
        rtype = str(last_rec.get("type") or "").lower()
        payload = last_rec.get("payload") if isinstance(last_rec.get("payload"), dict) else {}
        ptype = str(payload.get("type") or "").lower()
        if rtype == "event_msg":
            if ptype in ("task_complete", "turn_complete", "agent_message"):
                return "completed"
            if ptype in ("turn_aborted", "cancelled", "canceled"):
                return "stopped"
            if ptype in ("error", "task_failed"):
                return "failed"
        elif rtype == "response_item":
            if ptype == "message" and str(payload.get("role") or "").lower() == "assistant":
                return "completed"
    if (now - mtime) <= _WORKING_RECENCY_S:
        return "working"
    return "idle"


def _normalize_swarm_state(raw_state: Any) -> str:
    st = str(raw_state or "").strip().lower()
    if st in ("working", "running", "active", "in_progress"):
        return "working"
    if st in ("completed", "done", "finished"):
        return "completed"
    if st in ("failed", "error"):
        return "failed"
    if st in ("stopped", "killed", "cancelled", "canceled"):
        return "stopped"
    if st in ("waiting", "idle"):
        return "idle"
    return ""


def _list_claude_subagents(
    transcript_path: str,
    *,
    extra_roots: list[str] | None = None,
    limit: int = 64,
) -> list[dict[str, Any]]:
    try:
        real_main = validate_transcript_path(
            transcript_path,
            provider="claude",
            extra_roots=extra_roots,
        )
    except ValueError:
        return []

    if not real_main.lower().endswith(".jsonl"):
        return []

    subagents_dir = os.path.join(real_main[:-6], "subagents")
    if not os.path.isdir(subagents_dir):
        return []

    cap = max(1, int(limit))
    max_scan = max(cap * 4, 256)
    raw_entries: list[tuple[float, int, str, str]] = []
    scanned = 0

    try:
        with os.scandir(subagents_dir) as it:
            for entry in it:
                name = entry.name
                if not name.startswith("agent-") or not name.endswith(".jsonl"):
                    continue
                scanned += 1
                if scanned > max_scan:
                    break
                try:
                    if not entry.is_file(follow_symlinks=True):
                        continue
                    st = entry.stat(follow_symlinks=True)
                except OSError:
                    continue
                try:
                    validated = validate_transcript_path(
                        entry.path,
                        provider="claude",
                        extra_roots=extra_roots,
                    )
                except ValueError:
                    continue
                stem = name[:-6]
                raw_entries.append((float(st.st_mtime), int(st.st_size), stem, validated))
    except OSError:
        return []

    raw_entries.sort(key=lambda item: (item[0], item[2]), reverse=True)
    now = time.time()
    out: list[dict[str, Any]] = []

    for mtime, size, stem, validated in raw_entries[:cap]:
        agent_id = stem[len("agent-"):]
        if not _is_safe_agent_id(agent_id):
            continue
        meta_path = os.path.join(subagents_dir, f"{stem}.meta.json")
        meta = _read_json_dict(meta_path) if os.path.isfile(meta_path) else {}

        name = str(meta.get("name") or "").strip()
        agent_type = str(
            meta.get("agentType")
            or meta.get("spawnedAgentType")
            or meta.get("agent_type")
            or ""
        ).strip()
        description = str(meta.get("description") or "").strip()
        model = str(meta.get("model") or "").strip()
        color = str(meta.get("color") or "").strip()
        team_name = str(meta.get("teamName") or meta.get("team_name") or "").strip()
        label = name or description or agent_type or agent_id
        state = _infer_claude_subagent_state(validated, mtime, now)

        out.append({
            "agent_id": agent_id,
            "name": name,
            "label": label,
            "agent_type": agent_type,
            "description": description,
            "model": model,
            "color": color,
            "team_name": team_name,
            "has_transcript": True,
            "size": size,
            "updated_at": round(mtime, 3),
            "state": state,
        })

    return out


def _decode_agy_arg(value: Any) -> str:
    if value is None:
        return ""
    if isinstance(value, str):
        s = value.strip()
        if not s:
            return ""
        try:
            decoded = json.loads(s)
            if isinstance(decoded, str):
                return decoded.strip()
        except ValueError:
            pass
        return s
    return str(value).strip()


def _decode_agy_arg_list(value: Any) -> list[str]:
    if isinstance(value, list):
        return [str(v).strip() for v in value if str(v).strip()]
    if isinstance(value, str):
        s = value.strip()
        if not s:
            return []
        try:
            decoded = json.loads(s)
            if isinstance(decoded, list):
                return [str(v).strip() for v in decoded if str(v).strip()]
            if isinstance(decoded, str) and decoded.strip():
                return [decoded.strip()]
        except ValueError:
            return [s]
    return []


def _parse_agy_tool_args(raw_args: Any) -> dict[str, Any]:
    if isinstance(raw_args, str):
        try:
            decoded = json.loads(raw_args)
            if isinstance(decoded, dict):
                return decoded
        except ValueError:
            return {}
    return raw_args if isinstance(raw_args, dict) else {}


def _extract_agy_list_array(text: str) -> list[dict[str, Any]]:
    """Extract JSON array items from `manage_subagents(Action='list')` output if present."""
    start = text.find("[")
    end = text.rfind("]")
    if start == -1 or end <= start:
        return []
    snippet = text[start : end + 1]
    if '"conversationId"' not in snippet:
        return []
    try:
        parsed = json.loads(snippet)
    except ValueError:
        return []
    if not isinstance(parsed, list):
        return []
    return [item for item in parsed if isinstance(item, dict)]


def _derive_agy_brain_conv_dir(real_main: str) -> str:
    """Resolve `<brain>/<cid>` directory from `<brain>/<cid>/.system_generated/logs/transcript*.jsonl`."""
    cur = os.path.dirname(real_main)
    if os.path.basename(cur) == "logs":
        parent = os.path.dirname(cur)
        if os.path.basename(parent) == ".system_generated":
            return os.path.dirname(parent)
    return cur


def _discover_agy_swarm_members(
    real_main: str,
    main_cid: str,
) -> dict[str, dict[str, Any]]:
    """O(1) bounded discovery of Antigravity Swarm `members.json` alongside a brain dir."""
    conv_dir = _derive_agy_brain_conv_dir(real_main)
    brain_root = os.path.dirname(conv_dir)
    agy_root = os.path.dirname(brain_root)

    candidates = [
        os.path.join(conv_dir, "swarm", "members.json"),
        os.path.join(conv_dir, ".system_generated", "swarm", "members.json"),
        os.path.join(conv_dir, "members.json"),
    ]
    if main_cid and os.path.basename(brain_root) == "brain":
        candidates.extend([
            os.path.join(agy_root, "swarms", main_cid, "members.json"),
            os.path.join(agy_root, "swarm", main_cid, "members.json"),
        ])

    found: dict[str, dict[str, Any]] = {}
    for cand in candidates:
        if not os.path.isfile(cand):
            continue
        raw = _read_json_file(cand)
        if raw is None:
            continue
        try:
            file_mtime = float(os.stat(cand).st_mtime)
        except OSError:
            file_mtime = 0.0

        team_name = ""
        entries: list[tuple[str, dict[str, Any]]] = []
        if isinstance(raw, list):
            for item in raw:
                if isinstance(item, dict):
                    entries.append((str(item.get("name") or ""), item))
        elif isinstance(raw, dict):
            team_name = str(
                raw.get("title")
                or raw.get("swarmTitle")
                or raw.get("swarm_name")
                or raw.get("name")
                or ""
            ).strip()
            raw_members = raw.get("members")
            if isinstance(raw_members, list):
                for item in raw_members:
                    if isinstance(item, dict):
                        entries.append((str(item.get("name") or ""), item))
            elif isinstance(raw_members, dict):
                for mname, item in raw_members.items():
                    if isinstance(item, dict):
                        entries.append((str(mname), item))
            else:
                for mname, item in raw.items():
                    if isinstance(item, dict) and any(
                        k in item for k in ("conversationId", "conversation_id", "sessionId", "id")
                    ):
                        entries.append((str(mname), item))

        for fallback_name, item in entries:
            cid = str(
                item.get("conversationId")
                or item.get("conversation_id")
                or item.get("sessionId")
                or item.get("session_id")
                or item.get("id")
                or ""
            ).strip()
            if not _is_safe_agent_id(cid) or (main_cid and cid == main_cid):
                continue
            member_name = str(item.get("role") or item.get("name") or fallback_name or "").strip()
            if member_name.lower() == "coordinator":
                continue
            agent_type = str(item.get("type") or item.get("agent_type") or item.get("role_type") or "swarm").strip()
            model = str(item.get("model") or "").strip()
            desc = _one_line(str(item.get("brief") or item.get("description") or item.get("task") or ""))
            color = str(item.get("color") or "").strip()
            swarm_state = _normalize_swarm_state(item.get("state") or item.get("status"))
            updated_raw = item.get("updated_at") or item.get("updatedAt")
            seen_ts = normalize_ts(updated_raw) if updated_raw is not None else file_mtime

            slot = found.setdefault(cid, {})
            if member_name and not slot.get("name"):
                slot["name"] = member_name
            if agent_type and not slot.get("agent_type"):
                slot["agent_type"] = agent_type
            if model and not slot.get("model"):
                slot["model"] = model
            if desc and not slot.get("description"):
                slot["description"] = desc
            if color and not slot.get("color"):
                slot["color"] = color
            if team_name and not slot.get("team_name"):
                slot["team_name"] = team_name
            if swarm_state:
                slot["swarm_state"] = swarm_state
            if seen_ts and seen_ts > float(slot.get("seen_ts") or 0.0):
                slot["seen_ts"] = seen_ts

    return found


def _list_agy_subagents(
    transcript_path: str,
    *,
    extra_roots: list[str] | None = None,
    limit: int = 64,
) -> list[dict[str, Any]]:
    try:
        real_main = validate_transcript_path(
            transcript_path,
            provider="agy",
            extra_roots=extra_roots,
        )
    except ValueError:
        return []

    try:
        st = os.stat(real_main)
    except OSError:
        return []
    if st.st_size <= 0:
        return []

    main_cid = extract_agy_conversation_id(real_main, extra_roots=extra_roots)
    start = max(0, st.st_size - _MAX_SCAN_BYTES)
    try:
        with open(real_main, "rb") as fh:
            if start > 0:
                fh.seek(start)
            raw = fh.read(_MAX_SCAN_BYTES)
    except OSError:
        return []

    lines = raw.split(b"\n")
    if start > 0 and lines:
        lines = lines[1:]

    pending_invocations: collections.deque[dict[str, str]] = collections.deque()
    discovered: dict[str, dict[str, Any]] = _discover_agy_swarm_members(real_main, main_cid)
    parent_completed_ts: dict[str, float] = {}
    parent_failed: set[str] = set()
    parent_stopped: set[str] = set()

    for lb in lines:
        stripped = lb.strip()
        if not stripped:
            continue
        if (
            b"invoke_subagent" not in stripped
            and b"conversationId" not in stripped
            and b"[Message]" not in stripped
            and b"manage_subagents" not in stripped
        ):
            continue
        try:
            rec = json.loads(stripped.decode("utf-8", errors="replace"))
        except ValueError:
            continue
        if not isinstance(rec, dict):
            continue

        rtype = str(rec.get("type") or "").upper()
        rec_ts_raw = rec.get("created_at") or rec.get("timestamp") or rec.get("ts")
        rec_ts = normalize_ts(rec_ts_raw) if rec_ts_raw is not None else 0.0

        if rtype == "PLANNER_RESPONSE":
            tool_calls = rec.get("tool_calls")
            if isinstance(tool_calls, list):
                for tc in tool_calls:
                    if not isinstance(tc, dict):
                        continue
                    tc_name = str(tc.get("name") or "")
                    if tc_name == "invoke_subagent":
                        args = _parse_agy_tool_args(tc.get("args"))
                        role = _decode_agy_arg(args.get("Role") or args.get("role"))
                        tname = _decode_agy_arg(args.get("TypeName") or args.get("type_name"))
                        model = _decode_agy_arg(args.get("Model") or args.get("model"))
                        prompt = _one_line(_decode_agy_arg(args.get("Prompt") or args.get("prompt")))
                        pending_invocations.append({
                            "name": role,
                            "agent_type": tname,
                            "model": model,
                            "description": prompt,
                        })
                    elif tc_name == "manage_subagents":
                        args = _parse_agy_tool_args(tc.get("args"))
                        action = _decode_agy_arg(args.get("Action") or args.get("action")).lower()
                        if action == "kill":
                            for cid in _decode_agy_arg_list(
                                args.get("ConversationIds") or args.get("conversation_ids")
                            ):
                                if _is_safe_agent_id(cid):
                                    parent_stopped.add(cid)
                        elif action == "kill_all":
                            for cid in list(discovered.keys()):
                                if cid not in parent_completed_ts and cid not in parent_failed:
                                    parent_stopped.add(cid)
            continue

        if rtype == "SYSTEM_MESSAGE":
            sys_content = str(rec.get("content") or "")
            if "[Message]" in sys_content:
                for m in _AGY_MSG_SENDER_RE.finditer(sys_content):
                    msg_ts_raw = m.group(1)
                    sender = m.group(2)
                    msg_ts = normalize_ts(msg_ts_raw) if msg_ts_raw else rec_ts
                    if sender.lower() == "system":
                        continue
                    if "/task-" in sender or sender.startswith("task-"):
                        continue
                    if _is_safe_agent_id(sender) and (not main_cid or sender != main_cid):
                        prev = parent_completed_ts.get(sender, 0.0)
                        if msg_ts >= prev:
                            parent_completed_ts[sender] = msg_ts
                for em in _AGY_SUBAGENT_ERR_ID_RE.finditer(sys_content):
                    err_cid = em.group(1)
                    if _is_safe_agent_id(err_cid):
                        parent_failed.add(err_cid)
                for im in _AGY_SUBAGENT_IDLE_ID_RE.finditer(sys_content):
                    idle_cid = im.group(1)
                    if _is_safe_agent_id(idle_cid) and idle_cid not in parent_completed_ts:
                        parent_completed_ts[idle_cid] = rec_ts
            continue

        text_parts: list[str] = []
        for field in ("content", "output"):
            val = rec.get(field)
            if isinstance(val, str) and "conversationId" in val:
                text_parts.append(val)
        if not text_parts:
            continue
        combined_text = "\n".join(text_parts)

        # 1. Enrich from `manage_subagents(Action='list')` JSON arrays when present.
        list_items = _extract_agy_list_array(combined_text)
        if list_items:
            for item in list_items:
                cid = str(item.get("conversationId") or "").strip()
                if not _is_safe_agent_id(cid) or (main_cid and cid == main_cid):
                    continue
                slot = discovered.setdefault(cid, {})
                if item.get("role") and not slot.get("name"):
                    slot["name"] = str(item["role"]).strip()
                if item.get("type") and not slot.get("agent_type"):
                    slot["agent_type"] = str(item["type"]).strip()
                if rec_ts and rec_ts > float(slot.get("seen_ts") or 0.0):
                    slot["seen_ts"] = rec_ts
            continue

        # 2. Extract `invoke_subagent` result conversationId(s).
        cids = _AGY_CONV_ID_RE.findall(combined_text)
        if not cids:
            continue
        is_creation = "created the following subagent" in combined_text.lower()
        for cid in cids:
            if not _is_safe_agent_id(cid) or (main_cid and cid == main_cid):
                continue
            slot = discovered.setdefault(cid, {})
            if (is_creation or len(cids) == 1) and pending_invocations:
                inv = pending_invocations.popleft()
                for k, v in inv.items():
                    if v and not slot.get(k):
                        slot[k] = v
            if rec_ts and rec_ts > float(slot.get("seen_ts") or 0.0):
                slot["seen_ts"] = rec_ts

    cap = max(1, int(limit))
    now = time.time()
    out: list[dict[str, Any]] = []

    for sub_cid, info in discovered.items():
        resolved = (
            resolve_provider_transcript("agy", session_id=sub_cid, extra_roots=extra_roots)
            or ""
        )
        has_transcript = bool(resolved and os.path.isfile(resolved))
        size = 0
        mtime = float(info.get("seen_ts") or 0.0)
        state = "idle"
        if has_transcript:
            try:
                sub_st = os.stat(resolved)
                size = int(sub_st.st_size)
                mtime = float(sub_st.st_mtime)
            except OSError:
                has_transcript = False

        if sub_cid in parent_stopped:
            state = "stopped"
        elif sub_cid in parent_failed:
            state = "failed"
        elif has_transcript:
            state = _infer_agy_subagent_state(resolved, mtime, now)
            if state != "completed" and sub_cid in parent_completed_ts:
                msg_ts = parent_completed_ts[sub_cid]
                if msg_ts <= 0.0 or msg_ts >= (mtime - 2.0):
                    state = "completed"
        elif sub_cid in parent_completed_ts:
            state = "completed"
        elif info.get("swarm_state"):
            state = str(info["swarm_state"])

        name = str(info.get("name") or "").strip()
        agent_type = str(info.get("agent_type") or "").strip()
        description = str(info.get("description") or "").strip()
        model = str(info.get("model") or "").strip()
        color = str(info.get("color") or "").strip()
        team_name = str(info.get("team_name") or "").strip()
        label = name or agent_type or sub_cid

        out.append({
            "agent_id": sub_cid,
            "name": name,
            "label": label,
            "agent_type": agent_type,
            "description": description,
            "model": model,
            "color": color,
            "team_name": team_name,
            "has_transcript": has_transcript,
            "size": size,
            "updated_at": round(mtime, 3),
            "state": state,
        })

    out.sort(key=lambda item: (item["updated_at"], item["agent_id"]), reverse=True)
    return out[:cap]


def _resolve_codex_child_transcript(
    real_main: str,
    agent_id: str,
    *,
    extra_roots: list[str] | None = None,
) -> str:
    """Resolve a Codex child rollout transcript O(1) via sibling dir then bounded sessions root."""
    if not _is_safe_agent_id(agent_id):
        return ""

    if real_main:
        parent_dir = os.path.dirname(real_main)
        if os.path.isdir(parent_dir):
            scanned = 0
            try:
                with os.scandir(parent_dir) as it:
                    for entry in it:
                        scanned += 1
                        if scanned > _MAX_SIBLING_CODEX_SCAN * 2:
                            break
                        name = entry.name
                        if not name.endswith(".jsonl"):
                            continue
                        if name == f"{agent_id}.jsonl" or agent_id in name:
                            try:
                                if not entry.is_file(follow_symlinks=False):
                                    continue
                                validated = validate_transcript_path(
                                    entry.path,
                                    provider="codex",
                                    extra_roots=extra_roots,
                                )
                                return validated
                            except (OSError, ValueError):
                                continue
            except OSError:
                pass

    resolved = (
        resolve_provider_transcript("codex", session_id=agent_id, extra_roots=extra_roots)
        or ""
    )
    return resolved if (resolved and os.path.isfile(resolved)) else ""


def _parse_codex_json_str(raw: Any) -> dict[str, Any]:
    if isinstance(raw, dict):
        return raw
    if isinstance(raw, str):
        s = raw.strip()
        if s.startswith("{"):
            try:
                obj = json.loads(s)
                if isinstance(obj, dict):
                    return obj
            except ValueError:
                pass
    return {}


def _list_codex_subagents(
    transcript_path: str,
    *,
    extra_roots: list[str] | None = None,
    limit: int = 64,
) -> list[dict[str, Any]]:
    """Discover Codex child rollouts from parent `spawn_agent` records + sibling `parent_thread_id`."""
    try:
        real_main = validate_transcript_path(
            transcript_path,
            provider="codex",
            extra_roots=extra_roots,
        )
    except ValueError:
        return []

    try:
        st = os.stat(real_main)
    except OSError:
        return []
    if st.st_size <= 0:
        return []

    first_rec = _read_first_jsonl_record(real_main)
    main_id = ""
    if isinstance(first_rec, dict) and first_rec.get("type") == "session_meta":
        meta_p = first_rec.get("payload") if isinstance(first_rec.get("payload"), dict) else {}
        main_id = str(meta_p.get("id") or meta_p.get("session_id") or "").strip()

    start = max(0, st.st_size - _MAX_SCAN_BYTES)
    try:
        with open(real_main, "rb") as fh:
            if start > 0:
                fh.seek(start)
            raw = fh.read(_MAX_SCAN_BYTES)
    except OSError:
        return []

    lines = raw.split(b"\n")
    if start > 0 and lines:
        lines = lines[1:]

    pending_by_call_id: dict[str, dict[str, str]] = {}
    pending_queue: collections.deque[dict[str, str]] = collections.deque()
    discovered: dict[str, dict[str, Any]] = {}
    stopped_ids: set[str] = set()

    for lb in lines:
        stripped = lb.strip()
        if not stripped:
            continue
        if (
            b"spawn_agent" not in stripped
            and b"spawn_subagent" not in stripped
            and b"agent_id" not in stripped
            and b"close_agent" not in stripped
            and b"session_meta" not in stripped
        ):
            continue
        try:
            rec = json.loads(stripped.decode("utf-8", errors="replace"))
        except ValueError:
            continue
        if not isinstance(rec, dict):
            continue

        rtype = str(rec.get("type") or "")
        payload = rec.get("payload") if isinstance(rec.get("payload"), dict) else {}
        rec_ts_raw = rec.get("timestamp") or rec.get("ts")
        rec_ts = normalize_ts(rec_ts_raw) if rec_ts_raw is not None else 0.0

        if rtype == "session_meta" and not main_id:
            main_id = str(payload.get("id") or payload.get("session_id") or "").strip()
            continue

        if rtype != "response_item":
            continue

        ptype = str(payload.get("type") or "")
        if ptype in ("function_call", "custom_tool_call"):
            fname = str(payload.get("name") or "")
            call_id = str(payload.get("call_id") or payload.get("id") or "")
            args = _parse_codex_json_str(payload.get("arguments") or payload.get("input"))
            if fname in ("spawn_agent", "spawn_subagent"):
                info = {
                    "name": str(args.get("nickname") or args.get("name") or args.get("role") or "").strip(),
                    "agent_type": str(args.get("agent_type") or args.get("type") or "").strip(),
                    "model": str(args.get("model") or "").strip(),
                    "description": _one_line(str(args.get("message") or args.get("prompt") or "")),
                }
                if call_id:
                    pending_by_call_id[call_id] = info
                pending_queue.append(info)
            elif fname in ("close_agent", "kill_agent"):
                aid = str(args.get("agent_id") or args.get("id") or "").strip()
                if _is_safe_agent_id(aid):
                    stopped_ids.add(aid)
            continue

        if ptype in ("function_call_output", "custom_tool_call_output"):
            call_id = str(payload.get("call_id") or payload.get("id") or "")
            out_raw = payload.get("output")
            parsed_out = _parse_codex_json_str(out_raw)
            aid = str(parsed_out.get("agent_id") or "").strip()
            nickname = str(parsed_out.get("nickname") or parsed_out.get("name") or "").strip()
            if not aid and isinstance(out_raw, str):
                m = _CODEX_AGENT_ID_RE.search(out_raw)
                if m:
                    aid = m.group(1).strip()
            if not _is_safe_agent_id(aid) or (main_id and aid == main_id):
                continue
            slot = discovered.setdefault(aid, {})
            inv = pending_by_call_id.pop(call_id, None) if call_id else None
            if inv is None and pending_queue:
                inv = pending_queue.popleft()
            if inv:
                for k, v in inv.items():
                    if v and not slot.get(k):
                        slot[k] = v
            if nickname and not slot.get("name"):
                slot["name"] = nickname
            if rec_ts and rec_ts > float(slot.get("seen_ts") or 0.0):
                slot["seen_ts"] = rec_ts

    # Also check sibling rollout files in the same directory for `parent_thread_id == main_id` (bounded O(1)).
    if main_id:
        parent_dir = os.path.dirname(real_main)
        scanned = 0
        try:
            with os.scandir(parent_dir) as it:
                for entry in it:
                    if not entry.name.endswith(".jsonl"):
                        continue
                    scanned += 1
                    if scanned > _MAX_SIBLING_CODEX_SCAN:
                        break
                    try:
                        if not entry.is_file(follow_symlinks=False):
                            continue
                        epath = os.path.realpath(entry.path)
                        if epath == real_main:
                            continue
                    except OSError:
                        continue
                    meta_rec = _read_first_jsonl_record(entry.path)
                    if not isinstance(meta_rec, dict) or meta_rec.get("type") != "session_meta":
                        continue
                    mp = meta_rec.get("payload") if isinstance(meta_rec.get("payload"), dict) else {}
                    if str(mp.get("parent_thread_id") or "").strip() != main_id:
                        continue
                    cid = str(mp.get("id") or "").strip()
                    if not _is_safe_agent_id(cid) or cid == main_id:
                        continue
                    slot = discovered.setdefault(cid, {})
                    try:
                        validated = validate_transcript_path(
                            entry.path,
                            provider="codex",
                            extra_roots=extra_roots,
                        )
                        slot["resolved_path"] = validated
                    except ValueError:
                        pass
        except OSError:
            pass

    cap = max(1, int(limit))
    now = time.time()
    out: list[dict[str, Any]] = []

    for child_id, info in discovered.items():
        resolved = info.get("resolved_path") or _resolve_codex_child_transcript(
            real_main, child_id, extra_roots=extra_roots
        )
        has_transcript = bool(resolved and os.path.isfile(resolved))
        size = 0
        mtime = float(info.get("seen_ts") or 0.0)
        state = "idle"
        if has_transcript:
            try:
                sub_st = os.stat(resolved)
                size = int(sub_st.st_size)
                mtime = float(sub_st.st_mtime)
            except OSError:
                has_transcript = False

        if child_id in stopped_ids:
            state = "stopped"
        elif has_transcript:
            state = _infer_codex_subagent_state(resolved, mtime, now)

        name = str(info.get("name") or "").strip()
        agent_type = str(info.get("agent_type") or "").strip()
        description = str(info.get("description") or "").strip()
        model = str(info.get("model") or "").strip()
        label = name or agent_type or child_id

        out.append({
            "agent_id": child_id,
            "name": name,
            "label": label,
            "agent_type": agent_type,
            "description": description,
            "model": model,
            "color": "",
            "team_name": "",
            "has_transcript": has_transcript,
            "size": size,
            "updated_at": round(mtime, 3),
            "state": state,
        })

    out.sort(key=lambda item: (item["updated_at"], item["agent_id"]), reverse=True)
    return out[:cap]


def list_session_subagents(
    provider: str,
    transcript_path: str,
    *,
    extra_roots: list[str] | None = None,
    limit: int = 64,
) -> list[dict[str, Any]]:
    """List subagents spawned by a main session transcript using O(1) bounded reads."""
    if not transcript_path or not isinstance(transcript_path, str):
        return []
    norm = _normalize_provider(provider)
    if norm == "claude":
        return _list_claude_subagents(transcript_path, extra_roots=extra_roots, limit=limit)
    if norm == "agy":
        return _list_agy_subagents(transcript_path, extra_roots=extra_roots, limit=limit)
    if norm == "codex":
        return _list_codex_subagents(transcript_path, extra_roots=extra_roots, limit=limit)
    return []


def resolve_subagent_transcript(
    provider: str,
    main_transcript_path: str,
    agent_id: str,
    *,
    extra_roots: list[str] | None = None,
) -> str:
    """Resolve and validate a single subagent transcript path, or return `""`."""
    if not _is_safe_agent_id(agent_id):
        return ""
    norm = _normalize_provider(provider)

    if norm == "claude":
        if not main_transcript_path or not isinstance(main_transcript_path, str):
            return ""
        try:
            real_main = validate_transcript_path(
                main_transcript_path,
                provider="claude",
                extra_roots=extra_roots,
            )
        except ValueError:
            return ""
        if not real_main.lower().endswith(".jsonl"):
            return ""
        fname = f"{agent_id}.jsonl" if agent_id.startswith("agent-") else f"agent-{agent_id}.jsonl"
        cand = os.path.join(real_main[:-6], "subagents", fname)
        try:
            validated = validate_transcript_path(
                cand,
                provider="claude",
                extra_roots=extra_roots,
            )
        except ValueError:
            return ""
        return validated if os.path.isfile(validated) else ""

    if norm == "agy":
        resolved = (
            resolve_provider_transcript("agy", session_id=agent_id, extra_roots=extra_roots)
            or ""
        )
        return resolved if (resolved and os.path.isfile(resolved)) else ""

    if norm == "codex":
        real_main = ""
        if main_transcript_path and isinstance(main_transcript_path, str):
            try:
                real_main = validate_transcript_path(
                    main_transcript_path,
                    provider="codex",
                    extra_roots=extra_roots,
                )
            except ValueError:
                real_main = ""
        return _resolve_codex_child_transcript(real_main, agent_id, extra_roots=extra_roots)

    return ""
