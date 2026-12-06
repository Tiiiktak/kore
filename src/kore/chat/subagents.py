"""Bounded, O(1) subagent transcript discovery and resolution (pure stdlib).

Supports:
  - Claude Code: single-directory `os.scandir` of `<session_stem>/subagents/agent-*.jsonl`
    paired with sibling `agent-<id>.meta.json`.
  - Antigravity (`agy`): bounded tail scan (<= 2 MiB) of the main conversation transcript
    for `invoke_subagent` results carrying `conversationId`, resolved O(1) under
    `~/.gemini/antigravity-cli/brain/<sub_cid>/.system_generated/logs/`.
  - Codex / shell: returns empty list / empty path.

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
_WS_RE = re.compile(r"\s+")

_WORKING_RECENCY_S = 15.0
_MAX_AGY_SCAN_BYTES = 2 * 1024 * 1024
_LAST_LINE_TAIL_BYTES = 16 * 1024
_META_MAX_BYTES = 64 * 1024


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


def _read_json_file(path: str, max_bytes: int = _META_MAX_BYTES) -> dict[str, Any]:
    try:
        st = os.stat(path)
        if st.st_size <= 0 or st.st_size > max_bytes:
            return {}
        with open(path, "r", encoding="utf-8", errors="replace") as fh:
            data = json.load(fh)
    except (OSError, ValueError):
        return {}
    return data if isinstance(data, dict) else {}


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
        meta = _read_json_file(meta_path) if os.path.isfile(meta_path) else {}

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
    start = max(0, st.st_size - _MAX_AGY_SCAN_BYTES)
    try:
        with open(real_main, "rb") as fh:
            if start > 0:
                fh.seek(start)
            raw = fh.read(_MAX_AGY_SCAN_BYTES)
    except OSError:
        return []

    lines = raw.split(b"\n")
    if start > 0 and lines:
        lines = lines[1:]

    pending_invocations: collections.deque[dict[str, str]] = collections.deque()
    discovered: dict[str, dict[str, Any]] = {}

    for lb in lines:
        stripped = lb.strip()
        if not stripped:
            continue
        if b"invoke_subagent" not in stripped and b"conversationId" not in stripped:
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
                    if str(tc.get("name") or "") != "invoke_subagent":
                        continue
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
            if has_transcript:
                state = _infer_agy_subagent_state(resolved, mtime, now)

        name = str(info.get("name") or "").strip()
        agent_type = str(info.get("agent_type") or "").strip()
        description = str(info.get("description") or "").strip()
        model = str(info.get("model") or "").strip()
        label = name or agent_type or sub_cid

        out.append({
            "agent_id": sub_cid,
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

    return ""
