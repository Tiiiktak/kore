"""Claude Code JSONL transcript adapter -> ChatEvent v1. Pure stdlib."""
from __future__ import annotations

import difflib
import json
import re
from typing import Any

from ..events import make_event, stable_event_id
from . import TranscriptAdapter

_NOISE_TYPES = frozenset({
    "queue-operation",
    "api-request",
    "api-request-shape",
    "api-request-blob",
    "last-prompt",
    "cost-state",
    "atis-latch",
    "progress",
    "file-history-snapshot",
    "mode",
    "permission-mode",
    "tools-used",
})

_SYSTEM_REMINDER_RE = re.compile(
    r"<system-reminder>.*?</system-reminder>",
    flags=re.DOTALL | re.IGNORECASE,
)
_CMD_NAME_RE = re.compile(r"<command-name>(/[^<]+)</command-name>")
_CMD_ARGS_RE = re.compile(r"<command-args>(.*?)</command-args>", flags=re.DOTALL)

_INTERRUPTED_RE = re.compile(
    r"^\s*\[Request interrupted by user\b",
    flags=re.IGNORECASE,
)
_STOP_HOOK_FEEDBACK_RE = re.compile(
    r"^Stop hook feedback:\n",
    flags=re.IGNORECASE,
)
_TASK_NOTIF_BLOCK_RE = re.compile(
    r"<task-notification>(.*?)</task-notification>",
    flags=re.DOTALL | re.IGNORECASE,
)
_SUBAGENT_SUMMARY_RE = re.compile(
    r"(?:^|\s)(?:Agent|Subagent)\s+",
    flags=re.IGNORECASE,
)
_AGENT_ID_RE = re.compile(
    r"(?:^|[\s,(])agent_?id\s*[:=]\s*([A-Za-z0-9_.:-]+)",
    flags=re.IGNORECASE,
)
_BG_TASK_ID_RES = (
    re.compile(r"Command running in background with ID:\s*([A-Za-z0-9_.:-]+)", re.IGNORECASE),
    re.compile(
        r"Background\s+(?:task|command|shell)\s+(?:started\s+)?(?:with\s+)?(?:ID\s*[:=]?\s*)?([A-Za-z0-9_.:-]+)",
        re.IGNORECASE,
    ),
    re.compile(r"(?:^|[\s,(])task_id\s*[:=]\s*([A-Za-z0-9_.:-]+)", re.IGNORECASE),
)
_BG_OUTPUT_FILE_RE = re.compile(
    r"(?:Output is being written to|output[_-]?file)\s*[:=]\s*([^\s,)\"']+)",
    flags=re.IGNORECASE,
)
_TASK_CREATE_ID_RE = re.compile(r"Task\s*#([A-Za-z0-9_-]+)\s+created", re.IGNORECASE)

_SYSTEM_NOTIF_PREAMBLE = "[SYSTEM NOTIFICATION - NOT USER INPUT]"

_STRUCTURED_TOOLS = frozenset({
    "Agent",
    "Task",
    "Monitor",
    "TodoWrite",
    "TaskCreate",
    "TaskUpdate",
    "AskUserQuestion",
})


def _strip_system_reminders(text: str) -> str:
    """Remove <system-reminder> and local-command boilerplate from user display text."""
    if not text:
        return ""
    cleaned = _SYSTEM_REMINDER_RE.sub("", text).strip()
    if not cleaned:
        return ""
    m = _CMD_NAME_RE.search(cleaned)
    if m:
        cmd_name = m.group(1).strip()
        am = _CMD_ARGS_RE.search(cleaned)
        cmd_args = (am.group(1).strip() if am else "")[:200]
        return f"{cmd_name} {cmd_args}".strip()
    if cleaned.startswith((
        "<local-command-caveat>",
        "<local-command-stdout>",
        "<command-message>",
        "Caveat: The messages below",
    )):
        return ""
    if "<local-command-stdout>" in cleaned and len(cleaned) < 400:
        return ""
    return cleaned


def _one_line(s: str, max_len: int = 100) -> str:
    flat = re.sub(r"\s+", " ", s or "").strip()
    return (flat[: max_len - 1] + "…") if len(flat) > max_len else flat


def _tool_summary(name: str, tool_input: dict[str, Any]) -> str:
    """Scannable one-line label for a tool call card (aligned with claude-chat/cccr)."""
    pick = lambda k: str(tool_input.get(k) or "") if isinstance(tool_input.get(k), str) else ""
    if name == "Bash":
        return _one_line(pick("description") or pick("command"))
    if name in ("Read", "Write", "Edit", "MultiEdit", "NotebookEdit"):
        return _one_line(pick("file_path") or pick("path"))
    if name == "Grep":
        pat, pth = pick("pattern"), pick("path")
        return _one_line(f"{pat}  in  {pth}" if pth else pat)
    if name == "Glob":
        return _one_line(pick("pattern"))
    if name in ("Task", "Agent"):
        return _one_line(pick("description") or pick("prompt"))
    if name == "WebFetch":
        return _one_line(pick("url"))
    if name == "WebSearch":
        return _one_line(pick("query"))
    if name == "Skill":
        return _one_line(pick("skill"))
    if name == "TodoWrite":
        return "update task list"
    return _one_line(pick("description") or pick("path") or pick("command"), 80)


def _extract_content_text(content: Any) -> str:
    """Flatten string or Anthropic content-block list into display text."""
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        parts: list[str] = []
        for item in content:
            if isinstance(item, str):
                parts.append(item)
            elif isinstance(item, dict):
                btype = item.get("type")
                if btype == "text" and isinstance(item.get("text"), str):
                    parts.append(item["text"])
                elif btype == "image":
                    parts.append("[image]")
                elif isinstance(item.get("content"), str):
                    parts.append(item["content"])
                else:
                    try:
                        parts.append(json.dumps(item, ensure_ascii=False))
                    except (TypeError, ValueError):
                        parts.append(str(item))
        return "\n".join(p for p in parts if p)
    if content is None:
        return ""
    try:
        return json.dumps(content, ensure_ascii=False)
    except (TypeError, ValueError):
        return str(content)


def _make_unified_diff(path: str, old_str: str, new_str: str) -> str:
    old_lines = (old_str or "").splitlines(keepends=True)
    new_lines = (new_str or "").splitlines(keepends=True)
    label = path or "file"
    diff_lines = list(
        difflib.unified_diff(
            old_lines,
            new_lines,
            fromfile=f"a/{label}",
            tofile=f"b/{label}",
            lineterm="",
        )
    )
    return "\n".join(line.rstrip("\n") for line in diff_lines)


def _build_file_change_fields(
    tool_name: str,
    tool_id: str,
    tool_input: dict[str, Any],
) -> dict[str, Any] | None:
    if tool_name not in ("Edit", "Write", "MultiEdit"):
        return None
    path = str(tool_input.get("file_path") or tool_input.get("path") or "")
    if tool_name == "Edit":
        old_s = str(tool_input.get("old_string") or "")
        new_s = str(tool_input.get("new_string") or "")
        return {
            "path": path,
            "action": "edit",
            "tool_id": tool_id,
            "diff": _make_unified_diff(path, old_s, new_s),
            "old_string": old_s,
            "new_string": new_s,
        }
    if tool_name == "Write":
        return {
            "path": path,
            "action": "write",
            "tool_id": tool_id,
            "content": str(tool_input.get("content") or ""),
        }
    # MultiEdit
    raw_edits = tool_input.get("edits")
    edits = raw_edits if isinstance(raw_edits, list) else []
    diff_parts: list[str] = []
    for edit in edits:
        if isinstance(edit, dict):
            old_s = str(edit.get("old_string") or "")
            new_s = str(edit.get("new_string") or "")
            d = _make_unified_diff(path, old_s, new_s)
            if d:
                diff_parts.append(d)
    return {
        "path": path,
        "action": "edit",
        "tool_id": tool_id,
        "diff": "\n".join(diff_parts),
        "edits": edits,
    }


def _record_key(record: dict[str, Any]) -> str:
    uid = record.get("uuid")
    if isinstance(uid, str) and uid:
        return uid
    msg = record.get("message")
    if isinstance(msg, dict) and isinstance(msg.get("id"), str) and msg["id"]:
        return msg["id"]
    ts = str(record.get("timestamp") or "")
    rtype = str(record.get("type") or "")
    return f"{rtype}:{ts}:{json.dumps(record, sort_keys=True, ensure_ascii=False)[:256]}"


# ------------------------------------------------------------------ Shared Orca-aligned helpers


def _is_sidechain_or_subagent_record(record: dict[str, Any]) -> bool:
    """Return True if *record* belongs to a subagent/sidechain rather than main conversation."""
    if record.get("isSidechain") is True:
        return True
    if record.get("parent_tool_use_id"):
        return True
    if record.get("parentToolUseID"):
        return True
    return False


def _is_injected_user_record(record: dict[str, Any]) -> bool:
    """Return True if a user record is synthetic/meta/compact-summary (Orca parity)."""
    return (
        record.get("isMeta") is True
        or record.get("isSynthetic") is True
        or record.get("isCompactSummary") is True
    )


def _record_origin_kind(record: dict[str, Any]) -> str:
    origin = record.get("origin")
    if isinstance(origin, dict):
        return str(origin.get("kind") or "")
    return ""


def _is_task_notification_text(record: dict[str, Any], text: str = "") -> bool:
    """Return True if *record* or *text* is a Claude task-notification / system-notification."""
    if _record_origin_kind(record) == "task-notification":
        return True
    if not text:
        return False
    low = text.lower()
    if "<task-notification>" in low:
        return True
    if text.lstrip().startswith(_SYSTEM_NOTIF_PREAMBLE):
        return True
    return False


def _unwrap_queued_prompt_attachment(record: dict[str, Any]) -> dict[str, Any] | None:
    """Decode human-authored queued_command prompt attachments as user records (Orca parity)."""
    if record.get("type") != "attachment":
        return None
    att = record.get("attachment")
    if not isinstance(att, dict):
        return None
    if att.get("type") != "queued_command" or att.get("commandMode") != "prompt":
        return None
    origin = att.get("origin")
    origin_kind = origin.get("kind") if isinstance(origin, dict) else None
    if origin_kind not in (None, "human"):
        return None
    prompt = att.get("prompt")
    if not isinstance(prompt, (str, list)):
        return None
    merged = dict(record)
    merged["type"] = "user"
    merged["message"] = {"role": "user", "content": prompt}
    return merged


def _extract_xml_tag(body: str, tag: str) -> str:
    m = re.search(rf"<{tag}>(.*?)</{tag}>", body, flags=re.DOTALL | re.IGNORECASE)
    return m.group(1).strip() if m else ""


def _parse_int_opt(val: Any) -> int | None:
    if isinstance(val, bool) or val is None:
        return None
    if isinstance(val, int):
        return val
    if isinstance(val, float):
        return int(val)
    if isinstance(val, str):
        s = val.strip()
        if s.isdigit():
            return int(s)
    return None


def _parse_task_notification_xml(text: str) -> list[dict[str, Any]]:
    """Extract all `<task-notification>...</task-notification>` XML blocks from *text*."""
    items: list[dict[str, Any]] = []
    for match in _TASK_NOTIF_BLOCK_RE.finditer(text or ""):
        body = match.group(1)
        usage_body = _extract_xml_tag(body, "usage")
        tokens = (
            _parse_int_opt(_extract_xml_tag(usage_body, "total_tokens"))
            or _parse_int_opt(_extract_xml_tag(usage_body, "total-tokens"))
            or _parse_int_opt(_extract_xml_tag(body, "total_tokens"))
            or _parse_int_opt(_extract_xml_tag(body, "total-tokens"))
        )
        duration_ms = (
            _parse_int_opt(_extract_xml_tag(usage_body, "duration_ms"))
            or _parse_int_opt(_extract_xml_tag(usage_body, "duration-ms"))
            or _parse_int_opt(_extract_xml_tag(body, "duration_ms"))
            or _parse_int_opt(_extract_xml_tag(body, "duration-ms"))
        )
        items.append({
            "task_id": _extract_xml_tag(body, "task-id") or _extract_xml_tag(body, "task_id"),
            "tool_use_id": _extract_xml_tag(body, "tool-use-id") or _extract_xml_tag(body, "tool_use_id"),
            "output_file": _extract_xml_tag(body, "output-file") or _extract_xml_tag(body, "output_file"),
            "status": _extract_xml_tag(body, "status"),
            "summary": _extract_xml_tag(body, "summary"),
            "result": _extract_xml_tag(body, "result"),
            "tokens": tokens,
            "duration_ms": duration_ms,
        })
    return items


def _map_task_status(raw_status: Any, *, default: str = "completed") -> str:
    """Normalize Claude task/subagent status into ChatEvent state."""
    s = str(raw_status or "").strip().lower()
    if s in ("completed", "done", "success", "succeeded"):
        return "completed"
    if s in ("failed", "error"):
        return "failed"
    if s in ("killed", "stopped", "cancelled", "canceled"):
        return "stopped"
    if s in ("running", "pending", "working", "in_progress", "started", "paused"):
        return "working"
    return default


def _normalize_todo_status(raw_status: Any) -> str:
    s = str(raw_status or "").strip().lower()
    if s in ("completed", "done"):
        return "completed"
    if s in ("in_progress", "working", "running"):
        return "in_progress"
    return "pending"


def _normalize_todos(raw_todos: Any) -> list[dict[str, Any]]:
    if not isinstance(raw_todos, list):
        return []
    tasks: list[dict[str, Any]] = []
    for item in raw_todos:
        if not isinstance(item, dict):
            continue
        content = str(item.get("content") or item.get("subject") or item.get("title") or "").strip()
        if not content:
            continue
        entry: dict[str, Any] = {
            "content": content,
            "status": _normalize_todo_status(item.get("status")),
        }
        tid = str(item.get("id") or "").strip()
        if tid:
            entry["id"] = tid
        active_form = str(item.get("activeForm") or item.get("active_form") or "").strip()
        if active_form:
            entry["active_form"] = active_form
        tasks.append(entry)
    return tasks


def _normalize_questions(raw_questions: Any) -> list[dict[str, Any]]:
    if not isinstance(raw_questions, list):
        return []
    out: list[dict[str, Any]] = []
    for q in raw_questions:
        if not isinstance(q, dict):
            continue
        q_text = str(q.get("question") or "").strip()
        if not q_text:
            continue
        opts: list[dict[str, Any]] = []
        raw_opts = q.get("options")
        if isinstance(raw_opts, list):
            for opt in raw_opts:
                if isinstance(opt, str) and opt.strip():
                    opts.append({"label": opt.strip()})
                elif isinstance(opt, dict):
                    lbl = str(opt.get("label") or opt.get("value") or "").strip()
                    if not lbl:
                        continue
                    o_entry: dict[str, Any] = {"label": lbl}
                    desc = str(opt.get("description") or "").strip()
                    if desc:
                        o_entry["description"] = desc
                    opts.append(o_entry)
        item: dict[str, Any] = {
            "question": q_text,
            "multi_select": bool(
                q.get("multiSelect", q.get("multi_select", q.get("is_multi_select", False)))
            ),
            "options": opts,
        }
        header = str(q.get("header") or "").strip()
        if header:
            item["header"] = header
        out.append(item)
    return out


def _extract_compaction_tokens(record: dict[str, Any]) -> tuple[int | None, int | None]:
    """Read pre/post token counts from snake_case (stream) or camelCase (JSONL) compaction metadata."""
    live = record.get("compact_metadata") if isinstance(record.get("compact_metadata"), dict) else {}
    saved = record.get("compactMetadata") if isinstance(record.get("compactMetadata"), dict) else {}
    pre = _parse_int_opt(live.get("pre_tokens"))
    if pre is None:
        pre = _parse_int_opt(saved.get("preTokens"))
    if pre is None:
        pre = _parse_int_opt(saved.get("pre_tokens"))
    post = _parse_int_opt(live.get("post_tokens"))
    if post is None:
        post = _parse_int_opt(saved.get("postTokens"))
    if post is None:
        post = _parse_int_opt(saved.get("post_tokens"))
    return pre, post


def _parse_agent_tool_use(tool_id: str, tool_input: dict[str, Any]) -> dict[str, Any]:
    name_field = str(tool_input.get("name") or "").strip()
    description = str(tool_input.get("description") or "").strip()
    agent_type = str(tool_input.get("subagent_type") or tool_input.get("agent_type") or "").strip()
    model = str(tool_input.get("model") or "").strip()
    label = _one_line(name_field or description or agent_type or "Subagent", 100)
    return {
        "agent_id": tool_id,
        "tool_id": tool_id,
        "label": label,
        "agent_type": agent_type or None,
        "model": model or None,
        "description": description or None,
    }


def _parse_bg_tool_use(name: str, tool_id: str, tool_input: dict[str, Any]) -> dict[str, Any]:
    command = str(tool_input.get("command") or "").strip()
    description = str(tool_input.get("description") or "").strip()
    kind = "monitor" if name == "Monitor" else "shell"
    label = _one_line(description or command[:100] or name, 100)
    return {
        "task_id": tool_id,
        "tool_id": tool_id,
        "kind": kind,
        "label": label,
        "command": command or None,
    }


def _extract_agent_id(output: str, tool_use_result: Any = None) -> str:
    if isinstance(tool_use_result, dict):
        for k in ("agentId", "agent_id"):
            v = tool_use_result.get(k)
            if isinstance(v, str) and v.strip():
                return v.strip()
    m = _AGENT_ID_RE.search(output or "")
    return m.group(1).strip().rstrip(".,;:)") if m else ""


def _is_async_agent_spawn_result(output: str, tool_use_result: Any = None) -> bool:
    if isinstance(tool_use_result, dict):
        if tool_use_result.get("isAsync") is True:
            return True
        if str(tool_use_result.get("status") or "").lower() in ("async_launched", "spawned", "running"):
            return True
    low = (output or "").lower()
    return (
        "spawned successfully" in low
        or "async agent launched" in low
        or "running in the background" in low
    )


def _extract_bg_task_id(output: str, tool_use_result: Any = None) -> str:
    if isinstance(tool_use_result, dict):
        for k in ("backgroundTaskId", "taskId", "task_id"):
            v = tool_use_result.get(k)
            if isinstance(v, str) and v.strip():
                return v.strip()
    for rx in _BG_TASK_ID_RES:
        m = rx.search(output or "")
        if m:
            return m.group(1).strip().rstrip(".,;:)")
    return ""


def _extract_bg_output_file(output: str, tool_use_result: Any = None) -> str:
    if isinstance(tool_use_result, dict):
        for k in ("outputFile", "output_file"):
            v = tool_use_result.get(k)
            if isinstance(v, str) and v.strip():
                return v.strip()
    m = _BG_OUTPUT_FILE_RE.search(output or "")
    return m.group(1).strip().rstrip(".,;:)") if m else ""


def _format_api_retry_detail(record: dict[str, Any]) -> str:
    attempt = record.get("attempt")
    max_retries = record.get("max_retries")
    err_status = record.get("error_status")
    if err_status is None or err_status == "":
        err_val = record.get("error")
        if isinstance(err_val, dict):
            err_status = err_val.get("message") or err_val.get("type") or ""
        else:
            err_status = err_val or ""
    if attempt is not None or max_retries is not None:
        a = attempt if attempt is not None else "?"
        m = max_retries if max_retries is not None else "?"
        return f"重试 {a}/{m} ({err_status})" if err_status else f"重试 {a}/{m}"
    return _one_line(str(err_status or record.get("message") or record.get("content") or ""), 160)


class ClaudeTranscriptAdapter(TranscriptAdapter):
    """Parses Claude Code JSONL transcript records into ChatEvent v1 dicts."""

    provider = "claude"

    def __init__(self, *, allow_sidechain: bool = False) -> None:
        super().__init__()
        self._allow_sidechain = bool(allow_sidechain)
        self._tool_names: dict[str, str] = {}
        self._subagents: dict[str, dict[str, Any]] = {}
        self._subagent_by_agent_id: dict[str, dict[str, Any]] = {}
        self._bg_tasks: dict[str, dict[str, Any]] = {}
        self._bg_task_by_task_id: dict[str, dict[str, Any]] = {}
        self._questions: dict[str, list[dict[str, Any]]] = {}
        self._suppressed_tool_results: set[str] = set()
        self._tasks: dict[str, dict[str, Any]] = {}
        self._task_seq: int = 0
        self._task_create_tool_map: dict[str, str] = {}

    def reset(self) -> None:
        super().reset()
        self._tool_names.clear()
        self._subagents.clear()
        self._subagent_by_agent_id.clear()
        self._bg_tasks.clear()
        self._bg_task_by_task_id.clear()
        self._questions.clear()
        self._suppressed_tool_results.clear()
        self._tasks.clear()
        self._task_seq = 0
        self._task_create_tool_map.clear()

    def _snapshot_tasks(self) -> list[dict[str, Any]]:
        return [dict(v) for v in self._tasks.values()]

    def _parse_record(
        self,
        record: dict[str, Any],
        *,
        session_id: str = "",
    ) -> list[dict[str, Any]]:
        if not self._allow_sidechain and _is_sidechain_or_subagent_record(record):
            return []

        rtype = str(record.get("type") or "")
        if not rtype or rtype in _NOISE_TYPES:
            return []

        if rtype == "attachment":
            unwrapped = _unwrap_queued_prompt_attachment(record)
            if unwrapped is None:
                return []
            record = unwrapped
            rtype = "user"

        sid = session_id or str(record.get("sessionId") or "")
        ts = record.get("timestamp")
        rec_uuid = _record_key(record)

        if rtype == "user":
            return self._parse_user(record, sid=sid, ts=ts, rec_uuid=rec_uuid)
        if rtype == "assistant":
            return self._parse_assistant(record, sid=sid, ts=ts, rec_uuid=rec_uuid)
        if rtype == "system":
            return self._parse_system(record, sid=sid, ts=ts, rec_uuid=rec_uuid)
        return []

    def _parse_task_notification(
        self,
        text: str,
        *,
        sid: str,
        ts: Any,
        rec_uuid: str,
        block_idx: int,
    ) -> list[dict[str, Any]]:
        """Parse `<task-notification>` XML blocks into `subagent_update` or `background_task`."""
        parsed_items = _parse_task_notification_xml(text)
        if not parsed_items:
            # Pure `[SYSTEM NOTIFICATION - NOT USER INPUT]` preamble without XML body -> suppress.
            return []

        events: list[dict[str, Any]] = []
        for n_idx, item in enumerate(parsed_items):
            task_id = item["task_id"]
            tool_use_id = item["tool_use_id"]
            summary = item["summary"]
            result = item["result"]
            output_file = item["output_file"]
            state = _map_task_status(item["status"], default="completed")
            tokens = item["tokens"]
            duration_ms = item["duration_ms"]

            sub_meta = (
                (self._subagents.get(tool_use_id) if tool_use_id else None)
                or (self._subagent_by_agent_id.get(task_id) if task_id else None)
            )
            bg_meta = (
                (self._bg_tasks.get(tool_use_id) if tool_use_id else None)
                or (self._bg_task_by_task_id.get(task_id) if task_id else None)
            )

            is_subagent = (
                sub_meta is not None
                or (bg_meta is None and bool(_SUBAGENT_SUMMARY_RE.search(summary)))
            )

            id_part = f"{block_idx}:{n_idx}"
            if is_subagent:
                agent_id = task_id or (sub_meta["agent_id"] if sub_meta else "") or tool_use_id
                resolved_tool_id = tool_use_id or (sub_meta["tool_id"] if sub_meta else "") or None
                label = (
                    (sub_meta["label"] if sub_meta else "")
                    or _one_line(summary or agent_id, 100)
                    or "Subagent"
                )
                if sub_meta is not None and agent_id:
                    sub_meta["agent_id"] = agent_id
                    self._subagent_by_agent_id[agent_id] = sub_meta
                events.append(
                    make_event(
                        "subagent_update",
                        session_id=sid,
                        seq=self._next_seq(),
                        event_id=stable_event_id("claude", rec_uuid, id_part, "subagent_update"),
                        ts=ts,
                        provider=self.provider,
                        agent_id=agent_id,
                        tool_id=resolved_tool_id,
                        label=label,
                        agent_type=sub_meta.get("agent_type") if sub_meta else None,
                        model=sub_meta.get("model") if sub_meta else None,
                        state=state,
                        description=sub_meta.get("description") if sub_meta else None,
                        summary=summary or None,
                        result=(result[:4000] if result else None),
                        tokens=tokens,
                        duration_ms=duration_ms,
                        has_transcript=True,
                    )
                )
            else:
                resolved_task_id = task_id or (bg_meta["task_id"] if bg_meta else "") or tool_use_id
                resolved_tool_id = tool_use_id or (bg_meta["tool_id"] if bg_meta else "") or None
                kind = (bg_meta.get("kind") if bg_meta else None) or "shell"
                label = _one_line(
                    summary or (bg_meta["label"] if bg_meta else "") or resolved_task_id,
                    120,
                )
                events.append(
                    make_event(
                        "background_task",
                        session_id=sid,
                        seq=self._next_seq(),
                        event_id=stable_event_id("claude", rec_uuid, id_part, "background_task"),
                        ts=ts,
                        provider=self.provider,
                        task_id=resolved_task_id,
                        tool_id=resolved_tool_id,
                        kind=kind,
                        label=label,
                        state=state,
                        command=bg_meta.get("command") if bg_meta else None,
                        summary=summary or None,
                        output=(result[:4000] if result else None),
                        output_file=output_file or None,
                        duration_ms=duration_ms,
                    )
                )
        return events

    def _emit_user_text(
        self,
        raw_text: str,
        *,
        record: dict[str, Any],
        sid: str,
        ts: Any,
        rec_uuid: str,
        idx: int,
    ) -> list[dict[str, Any]]:
        if _is_task_notification_text(record, raw_text):
            return self._parse_task_notification(
                raw_text, sid=sid, ts=ts, rec_uuid=rec_uuid, block_idx=idx
            )

        stripped = raw_text.strip()
        if record.get("interruptedMessageId") or _INTERRUPTED_RE.match(stripped):
            return [
                make_event(
                    "notice",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("claude", rec_uuid, idx, "notice"),
                    ts=ts,
                    provider=self.provider,
                    kind="interrupted",
                    label="已中断当前轮次",
                    detail=_one_line(stripped, 160) if stripped else None,
                    tone="info",
                )
            ]

        cleaned = _strip_system_reminders(raw_text)
        if not cleaned:
            return []
        if _INTERRUPTED_RE.match(cleaned):
            return [
                make_event(
                    "notice",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("claude", rec_uuid, idx, "notice"),
                    ts=ts,
                    provider=self.provider,
                    kind="interrupted",
                    label="已中断当前轮次",
                    detail=_one_line(cleaned, 160),
                    tone="info",
                )
            ]

        return [
            make_event(
                "user_message",
                session_id=sid,
                seq=self._next_seq(),
                event_id=stable_event_id("claude", rec_uuid, idx, "user_message"),
                ts=ts,
                provider=self.provider,
                text=cleaned,
            )
        ]

    def _parse_tool_result_block(
        self,
        block: dict[str, Any],
        *,
        record: dict[str, Any],
        sid: str,
        ts: Any,
        rec_uuid: str,
        idx: int,
    ) -> list[dict[str, Any]]:
        tool_id = str(block.get("tool_use_id") or "")
        tool_name = self._tool_names.get(tool_id, "")
        output = _extract_content_text(block.get("content"))
        is_error = bool(block.get("is_error", False))
        tool_use_result = record.get("toolUseResult")

        # 1. Agent / Task subagent result
        if tool_id in self._subagents or tool_name in ("Agent", "Task"):
            meta = self._subagents.get(tool_id) or {
                "agent_id": tool_id,
                "tool_id": tool_id,
                "label": "Subagent",
                "agent_type": None,
                "model": None,
                "description": None,
            }
            parsed_agent_id = _extract_agent_id(output, tool_use_result)
            if parsed_agent_id:
                meta["agent_id"] = parsed_agent_id
                self._subagent_by_agent_id[parsed_agent_id] = meta

            is_async = (not is_error) and _is_async_agent_spawn_result(output, tool_use_result)
            resolved_agent_id = parsed_agent_id or meta["agent_id"] or tool_id

            tokens: int | None = None
            duration_ms: int | None = None
            if isinstance(tool_use_result, dict):
                tokens = _parse_int_opt(
                    tool_use_result.get("totalTokens", tool_use_result.get("total_tokens"))
                )
                duration_ms = _parse_int_opt(
                    tool_use_result.get("totalDurationMs", tool_use_result.get("duration_ms"))
                )

            if is_async:
                # Suppress raw "Spawned successfully. (This tool result is internal metadata...)"
                return [
                    make_event(
                        "subagent_update",
                        session_id=sid,
                        seq=self._next_seq(),
                        event_id=stable_event_id("claude", rec_uuid, idx, "subagent_update"),
                        ts=ts,
                        provider=self.provider,
                        agent_id=resolved_agent_id,
                        tool_id=tool_id,
                        label=meta["label"],
                        agent_type=meta.get("agent_type"),
                        model=meta.get("model"),
                        state="working",
                        description=meta.get("description"),
                        has_transcript=bool(parsed_agent_id),
                    )
                ]

            return [
                make_event(
                    "subagent_update",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("claude", rec_uuid, idx, "subagent_update"),
                    ts=ts,
                    provider=self.provider,
                    agent_id=resolved_agent_id,
                    tool_id=tool_id,
                    label=meta["label"],
                    agent_type=meta.get("agent_type"),
                    model=meta.get("model"),
                    state="failed" if is_error else "completed",
                    description=meta.get("description"),
                    result=(output[:4000] if output else None),
                    tokens=tokens,
                    duration_ms=duration_ms,
                    has_transcript=True if parsed_agent_id else None,
                )
            ]

        # 2. Background Bash / Monitor result
        if tool_id in self._bg_tasks:
            meta = self._bg_tasks[tool_id]
            parsed_task_id = _extract_bg_task_id(output, tool_use_result)
            output_file = _extract_bg_output_file(output, tool_use_result)
            if parsed_task_id:
                meta["task_id"] = parsed_task_id
                self._bg_task_by_task_id[parsed_task_id] = meta

            still_bg = (not is_error) and (
                bool(parsed_task_id) or "running in background" in output.lower()
            )
            resolved_task_id = parsed_task_id or meta["task_id"] or tool_id
            return [
                make_event(
                    "background_task",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("claude", rec_uuid, idx, "background_task"),
                    ts=ts,
                    provider=self.provider,
                    task_id=resolved_task_id,
                    tool_id=tool_id,
                    kind=meta["kind"],
                    label=meta["label"],
                    state="working" if still_bg else ("failed" if is_error else "completed"),
                    command=meta.get("command"),
                    output=None if still_bg else (output[:4000] if output else None),
                    output_file=output_file or None,
                )
            ]

        # 3. AskUserQuestion answer
        if tool_id in self._questions or tool_name == "AskUserQuestion":
            questions = self._questions.get(tool_id, [])
            return [
                make_event(
                    "question",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("claude", rec_uuid, idx, "question"),
                    ts=ts,
                    provider=self.provider,
                    tool_id=tool_id,
                    questions=questions,
                    answered=True,
                    answer_text=output,
                )
            ]

        # 4. TodoWrite / TaskCreate / TaskUpdate trivial acks
        if tool_id in self._suppressed_tool_results:
            if tool_id in self._task_create_tool_map and output:
                m = _TASK_CREATE_ID_RE.search(output)
                if m:
                    real_tid = m.group(1)
                    old_tid = self._task_create_tool_map.pop(tool_id)
                    if real_tid != old_tid and old_tid in self._tasks:
                        entry = self._tasks.pop(old_tid)
                        entry["id"] = real_tid
                        self._tasks[real_tid] = entry
            if not is_error:
                return []

        # 5. Default tool_result
        return [
            make_event(
                "tool_result",
                session_id=sid,
                seq=self._next_seq(),
                event_id=stable_event_id("claude", rec_uuid, idx, "tool_result"),
                ts=ts,
                provider=self.provider,
                tool_id=tool_id,
                name=tool_name,
                output=output,
                is_error=is_error,
            )
        ]

    def _parse_user(
        self,
        record: dict[str, Any],
        *,
        sid: str,
        ts: Any,
        rec_uuid: str,
    ) -> list[dict[str, Any]]:
        injected = _is_injected_user_record(record)
        msg = record.get("message")
        content = msg.get("content") if isinstance(msg, dict) else record.get("content")
        events: list[dict[str, Any]] = []

        if isinstance(content, str):
            if injected:
                if _STOP_HOOK_FEEDBACK_RE.match(content):
                    detail = _STOP_HOOK_FEEDBACK_RE.sub("", content, count=1).strip()
                    return [
                        make_event(
                            "notice",
                            session_id=sid,
                            seq=self._next_seq(),
                            event_id=stable_event_id("claude", rec_uuid, 0, "notice"),
                            ts=ts,
                            provider=self.provider,
                            kind="stop_hook",
                            label="Stop hook 反馈",
                            detail=_one_line(detail, 240) if detail else None,
                            tone="warn",
                        )
                    ]
                return []
            return self._emit_user_text(
                content, record=record, sid=sid, ts=ts, rec_uuid=rec_uuid, idx=0
            )

        if not isinstance(content, list):
            if not injected and record.get("interruptedMessageId"):
                return [
                    make_event(
                        "notice",
                        session_id=sid,
                        seq=self._next_seq(),
                        event_id=stable_event_id("claude", rec_uuid, 0, "notice"),
                        ts=ts,
                        provider=self.provider,
                        kind="interrupted",
                        label="已中断当前轮次",
                        tone="info",
                    )
                ]
            return events

        for idx, block in enumerate(content):
            if isinstance(block, str):
                if injected:
                    if _STOP_HOOK_FEEDBACK_RE.match(block):
                        detail = _STOP_HOOK_FEEDBACK_RE.sub("", block, count=1).strip()
                        events.append(
                            make_event(
                                "notice",
                                session_id=sid,
                                seq=self._next_seq(),
                                event_id=stable_event_id("claude", rec_uuid, idx, "notice"),
                                ts=ts,
                                provider=self.provider,
                                kind="stop_hook",
                                label="Stop hook 反馈",
                                detail=_one_line(detail, 240) if detail else None,
                                tone="warn",
                            )
                        )
                    continue
                events.extend(
                    self._emit_user_text(
                        block, record=record, sid=sid, ts=ts, rec_uuid=rec_uuid, idx=idx
                    )
                )
                continue

            if not isinstance(block, dict):
                continue

            btype = str(block.get("type") or "")
            if btype == "tool_result":
                events.extend(
                    self._parse_tool_result_block(
                        block, record=record, sid=sid, ts=ts, rec_uuid=rec_uuid, idx=idx
                    )
                )
            elif btype == "text":
                raw_text = str(block.get("text") or "")
                if injected:
                    if _STOP_HOOK_FEEDBACK_RE.match(raw_text):
                        detail = _STOP_HOOK_FEEDBACK_RE.sub("", raw_text, count=1).strip()
                        events.append(
                            make_event(
                                "notice",
                                session_id=sid,
                                seq=self._next_seq(),
                                event_id=stable_event_id("claude", rec_uuid, idx, "notice"),
                                ts=ts,
                                provider=self.provider,
                                kind="stop_hook",
                                label="Stop hook 反馈",
                                detail=_one_line(detail, 240) if detail else None,
                                tone="warn",
                            )
                        )
                    continue
                events.extend(
                    self._emit_user_text(
                        raw_text, record=record, sid=sid, ts=ts, rec_uuid=rec_uuid, idx=idx
                    )
                )

        return events

    def _parse_tool_use_block(
        self,
        block: dict[str, Any],
        *,
        sid: str,
        ts: Any,
        rec_uuid: str,
        idx: int,
    ) -> list[dict[str, Any]]:
        tool_id = str(block.get("id") or "")
        name = str(block.get("name") or "")
        raw_input = block.get("input")
        tool_input = raw_input if isinstance(raw_input, dict) else {}
        if tool_id and name:
            self._tool_names[tool_id] = name

        # 1. Agent / Task -> subagent_update
        if name in ("Agent", "Task"):
            meta = _parse_agent_tool_use(tool_id, tool_input)
            if tool_id:
                self._subagents[tool_id] = meta
            return [
                make_event(
                    "subagent_update",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("claude", rec_uuid, idx, "subagent_update"),
                    ts=ts,
                    provider=self.provider,
                    agent_id=meta["agent_id"],
                    tool_id=tool_id or None,
                    label=meta["label"],
                    agent_type=meta["agent_type"],
                    model=meta["model"],
                    state="working",
                    description=meta["description"],
                )
            ]

        # 2. Bash(run_in_background=True) / Monitor -> background_task
        if (name == "Bash" and tool_input.get("run_in_background") is True) or name == "Monitor":
            meta = _parse_bg_tool_use(name, tool_id, tool_input)
            if tool_id:
                self._bg_tasks[tool_id] = meta
            return [
                make_event(
                    "background_task",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("claude", rec_uuid, idx, "background_task"),
                    ts=ts,
                    provider=self.provider,
                    task_id=meta["task_id"],
                    tool_id=tool_id or None,
                    kind=meta["kind"],
                    label=meta["label"],
                    state="working",
                    command=meta["command"],
                )
            ]

        # 3. TodoWrite -> task_list
        if name == "TodoWrite":
            if tool_id:
                self._suppressed_tool_results.add(tool_id)
            tasks = _normalize_todos(tool_input.get("todos"))
            return [
                make_event(
                    "task_list",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("claude", rec_uuid, idx, "task_list"),
                    ts=ts,
                    provider=self.provider,
                    tasks=tasks,
                )
            ]

        # 4. TaskCreate -> stateful task_list
        if name == "TaskCreate":
            if tool_id:
                self._suppressed_tool_results.add(tool_id)
            self._task_seq += 1
            tid = str(tool_input.get("id") or tool_input.get("taskId") or self._task_seq)
            content = str(
                tool_input.get("subject")
                or tool_input.get("content")
                or tool_input.get("description")
                or ""
            ).strip()
            entry: dict[str, Any] = {
                "id": tid,
                "content": content or f"Task #{tid}",
                "status": _normalize_todo_status(tool_input.get("status") or "pending"),
            }
            active_form = str(tool_input.get("activeForm") or tool_input.get("active_form") or "").strip()
            if active_form:
                entry["active_form"] = active_form
            self._tasks[tid] = entry
            if tool_id:
                self._task_create_tool_map[tool_id] = tid
            return [
                make_event(
                    "task_list",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("claude", rec_uuid, idx, "task_list"),
                    ts=ts,
                    provider=self.provider,
                    tasks=self._snapshot_tasks(),
                )
            ]

        # 5. TaskUpdate -> stateful task_list
        if name == "TaskUpdate":
            if tool_id:
                self._suppressed_tool_results.add(tool_id)
            tid = str(tool_input.get("taskId") or tool_input.get("id") or "").strip()
            raw_status = str(tool_input.get("status") or "").strip().lower()
            if tid:
                if raw_status == "deleted":
                    self._tasks.pop(tid, None)
                else:
                    entry = self._tasks.get(tid) or {
                        "id": tid,
                        "content": str(tool_input.get("subject") or tool_input.get("content") or f"Task #{tid}").strip(),
                        "status": "pending",
                    }
                    new_content = str(tool_input.get("subject") or tool_input.get("content") or "").strip()
                    if new_content:
                        entry["content"] = new_content
                    if raw_status:
                        entry["status"] = _normalize_todo_status(raw_status)
                    active_form = str(tool_input.get("activeForm") or tool_input.get("active_form") or "").strip()
                    if active_form:
                        entry["active_form"] = active_form
                    self._tasks[tid] = entry
            return [
                make_event(
                    "task_list",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("claude", rec_uuid, idx, "task_list"),
                    ts=ts,
                    provider=self.provider,
                    tasks=self._snapshot_tasks(),
                )
            ]

        # 6. AskUserQuestion -> question
        if name == "AskUserQuestion":
            questions = _normalize_questions(tool_input.get("questions"))
            if tool_id:
                self._questions[tool_id] = questions
            return [
                make_event(
                    "question",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("claude", rec_uuid, idx, "question"),
                    ts=ts,
                    provider=self.provider,
                    tool_id=tool_id,
                    questions=questions,
                    answered=False,
                )
            ]

        # 7. Standard tool_start + optional file_change
        events: list[dict[str, Any]] = []
        summary = _tool_summary(name, tool_input)
        events.append(
            make_event(
                "tool_start",
                session_id=sid,
                seq=self._next_seq(),
                event_id=stable_event_id("claude", rec_uuid, idx, "tool_start"),
                ts=ts,
                provider=self.provider,
                tool_id=tool_id,
                name=name,
                input=tool_input,
                summary=summary or None,
            )
        )
        fc_fields = _build_file_change_fields(name, tool_id, tool_input)
        if fc_fields is not None:
            events.append(
                make_event(
                    "file_change",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("claude", rec_uuid, idx, "file_change"),
                    ts=ts,
                    provider=self.provider,
                    **fc_fields,
                )
            )
        return events

    def _parse_assistant(
        self,
        record: dict[str, Any],
        *,
        sid: str,
        ts: Any,
        rec_uuid: str,
    ) -> list[dict[str, Any]]:
        msg = record.get("message") if isinstance(record.get("message"), dict) else {}
        model = str(msg.get("model") or record.get("model") or "")
        events: list[dict[str, Any]] = []

        if record.get("isApiErrorMessage"):
            err_text = _extract_content_text(msg.get("content")).strip()
            if not err_text:
                err_text = str(record.get("error") or "API error")
            events.append(
                make_event(
                    "error",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("claude", rec_uuid, 0, "error"),
                    ts=ts,
                    provider=self.provider,
                    message=err_text,
                    recoverable=True,
                )
            )
            return events

        content = msg.get("content")
        if isinstance(content, str) and content.strip():
            events.append(
                make_event(
                    "assistant_message",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("claude", rec_uuid, 0, "assistant_message"),
                    ts=ts,
                    provider=self.provider,
                    text=content,
                    model=model or None,
                )
            )
        elif isinstance(content, list):
            for idx, block in enumerate(content):
                if not isinstance(block, dict):
                    continue
                btype = str(block.get("type") or "")
                if btype == "thinking":
                    t_text = str(block.get("thinking") or block.get("text") or "")
                    if t_text.strip():
                        events.append(
                            make_event(
                                "thinking",
                                session_id=sid,
                                seq=self._next_seq(),
                                event_id=stable_event_id("claude", rec_uuid, idx, "thinking"),
                                ts=ts,
                                provider=self.provider,
                                text=t_text,
                            )
                        )
                elif btype == "text":
                    text = str(block.get("text") or "")
                    if text.strip():
                        events.append(
                            make_event(
                                "assistant_message",
                                session_id=sid,
                                seq=self._next_seq(),
                                event_id=stable_event_id("claude", rec_uuid, idx, "assistant_message"),
                                ts=ts,
                                provider=self.provider,
                                text=text,
                                model=model or None,
                            )
                        )
                elif btype == "tool_use":
                    events.extend(
                        self._parse_tool_use_block(
                            block, sid=sid, ts=ts, rec_uuid=rec_uuid, idx=idx
                        )
                    )

        usage = msg.get("usage")
        if isinstance(usage, dict):
            in_tok = int(usage.get("input_tokens") or 0)
            out_tok = int(usage.get("output_tokens") or 0)
            cache_read = int(usage.get("cache_read_input_tokens") or 0)
            cache_create = int(usage.get("cache_creation_input_tokens") or 0)
            if (in_tok + out_tok + cache_read + cache_create) > 0:
                events.append(
                    make_event(
                        "usage",
                        session_id=sid,
                        seq=self._next_seq(),
                        event_id=stable_event_id("claude", rec_uuid, "usage", "usage"),
                        ts=ts,
                        provider=self.provider,
                        input_tokens=in_tok,
                        output_tokens=out_tok,
                        cache_read_tokens=cache_read,
                        cache_creation_tokens=cache_create,
                        model=model or None,
                    )
                )

        return events

    def _parse_system(
        self,
        record: dict[str, Any],
        *,
        sid: str,
        ts: Any,
        rec_uuid: str,
    ) -> list[dict[str, Any]]:
        subtype = str(record.get("subtype") or "")
        level = str(record.get("level") or "").lower()

        if subtype == "compact_boundary":
            pre_tok, post_tok = _extract_compaction_tokens(record)
            return [
                make_event(
                    "notice",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("claude", rec_uuid, 0, "notice"),
                    ts=ts,
                    provider=self.provider,
                    kind="compaction",
                    label="上下文已压缩",
                    tokens_before=pre_tok,
                    tokens_after=post_tok,
                    tone="info",
                )
            ]

        if subtype in ("api_retry", "retry"):
            detail = _format_api_retry_detail(record)
            return [
                make_event(
                    "notice",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("claude", rec_uuid, 0, "notice"),
                    ts=ts,
                    provider=self.provider,
                    kind="api_retry",
                    label="API 重试中",
                    detail=detail or None,
                    tone="warn",
                )
            ]

        if subtype != "api_error" and level != "error":
            return []

        err_val = record.get("error")
        if isinstance(err_val, dict):
            msg = str(err_val.get("message") or json.dumps(err_val, ensure_ascii=False))
        elif err_val:
            msg = str(err_val)
        else:
            msg = str(record.get("content") or record.get("message") or subtype or "system error")

        return [
            make_event(
                "error",
                session_id=sid,
                seq=self._next_seq(),
                event_id=stable_event_id("claude", rec_uuid, 0, "error"),
                ts=ts,
                provider=self.provider,
                message=msg,
                recoverable=True,
                subtype=subtype or None,
            )
        ]
