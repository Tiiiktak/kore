"""Antigravity (AGY) JSONL transcript adapter -> ChatEvent v1. Pure stdlib."""
from __future__ import annotations

import collections
import difflib
import json
import os
import re
from typing import Any

from ..events import make_event, stable_event_id
from . import TranscriptAdapter
from .claude import (
    _MAX_EVENT_TEXT_CHARS,
    _cap_text,
    _format_unified_diff_from_hunks,
    _normalize_questions,
    _one_line,
    _parse_int_opt,
)

_USER_REQUEST_RE = re.compile(
    r"<USER_REQUEST>\s*(.*?)\s*</USER_REQUEST>",
    flags=re.DOTALL,
)

_CONTEXT_SUMMARY_RE = re.compile(
    r"<CONTEXT_SUMMARY\b",
    flags=re.IGNORECASE,
)

_SYSTEM_MSG_TAG_RE = re.compile(
    r"<SYSTEM_MESSAGE\b",
    flags=re.IGNORECASE,
)

_AGY_NOISE_TAGS_RE = re.compile(
    r"<(?:ADDITIONAL_METADATA|USER_SETTINGS_CHANGE|SKILL)(?:\s+[^>]*)?>.*?"
    r"</(?:ADDITIONAL_METADATA|USER_SETTINGS_CHANGE|SKILL)>",
    flags=re.DOTALL | re.IGNORECASE,
)

_GENERIC_META_HEADER_RE = re.compile(
    r"^(?:(?:Created At|Completed At|Started At|Duration|Status)\s*:[^\n]*\n)+\s*",
    flags=re.IGNORECASE,
)

_CONVERSATION_ID_RE = re.compile(
    r"""["']?conversation(?:_i|I)d["']?\s*[:=]\s*["']?([A-Za-z0-9_-]{4,})["']?""",
)

_AGY_TASK_ID_RE = re.compile(
    r"""(?:task\s*id|TaskId|task_id)\s*[:=]\s*["']?([A-Za-z0-9_./:-]+)["']?""",
    flags=re.IGNORECASE,
)

_AGY_AUTO_BG_RE = re.compile(
    r"Tool is running as a background task with task id:\s*([A-Za-z0-9_./:-]+)",
    flags=re.IGNORECASE,
)

_AGY_TASK_LOG_RE = re.compile(
    r"(?:Task logs are available at|find the full output in a file at|Log)\s*:?\s*(?:file://)?([^\s\n\"'<>]+)",
    flags=re.IGNORECASE,
)

_AGY_TASK_DESC_RE = re.compile(
    r"(?m)^Task Description:\s*(.+)$",
)

_AGY_MSG_HEADER_RE = re.compile(
    r"(?m)^\[Message\]\s+timestamp=(\S+)\s+sender=(\S+)\s+priority=(\S+)\s+content=",
)

_INTER_MSG_WRAPPER_RE = re.compile(
    r"\s*</SYSTEM_MESSAGE>\s*(?:The following is a <SYSTEM_MESSAGE>.*?<SYSTEM_MESSAGE>\s*)?$",
    flags=re.DOTALL | re.IGNORECASE,
)

_AGY_TASK_RESULT_RE = re.compile(
    r"""Task id\s+"([^"]+)"\s+(finished|failed|canceled|cancelled|killed|stopped)""",
    flags=re.IGNORECASE,
)

_AGY_STILL_RUNNING_RE = re.compile(
    r"^Background command is still running(?:\s+after\s+([0-9a-zA-Z.]+))?\s*:?\s*(.*)",
    flags=re.IGNORECASE | re.DOTALL,
)

_AGY_DURATION_LINE_RE = re.compile(
    r"(?m)^Duration:\s*([^\n]+)$",
    flags=re.IGNORECASE,
)

_AGY_DURATION_PART_RE = re.compile(
    r"(\d+(?:\.\d+)?)\s*(ms|h|m|s)(?![a-zA-Z])",
    flags=re.IGNORECASE,
)

_AGY_EXIT_CODE_RE = re.compile(
    r"Command exited with code\s+(-?\d+)",
    flags=re.IGNORECASE,
)

_AGY_COMMAND_OUTPUT_SPLIT_RE = re.compile(
    r"(?m)^Command output:\s*\n?",
    flags=re.IGNORECASE,
)

_AGY_TRAILING_LOG_LINE_RE = re.compile(
    r"\n?\s*Log:\s*(?:file://)?[^\s\n]+\s*$",
    flags=re.IGNORECASE,
)

_AGY_SUBAGENT_IDLE_RE = re.compile(
    r"^Subagent\s+([A-Za-z0-9._-]{8,})\s+has gone idle\.?(?:\s*This was the subagent's most recent response:\s*(.*))?$",
    flags=re.IGNORECASE | re.DOTALL,
)

_AGY_SUBAGENT_ERR_RE = re.compile(
    r'^The subagent\s+(.+?)\s+with id\s+"([A-Za-z0-9._-]{8,})"\s+encountered an error[^:]*:\s*(.*)$',
    flags=re.IGNORECASE | re.DOTALL,
)

_UUID_RE = re.compile(
    r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
    flags=re.IGNORECASE,
)

_QUOTA_LIMIT_RE = re.compile(
    r"(?:RESOURCE_EXHAUSTED|quota|rate[_\s-]?limit|too many requests|code\s*429|\b429\b|usage[_\s-]?limit|credit balance)",
    flags=re.IGNORECASE,
)

_AGY_KEY_ALIASES: tuple[tuple[tuple[str, ...], str], ...] = (
    (("Path", "TargetFile", "AbsolutePath"), "file_path"),
    (("CommandLine",), "command"),
    (("Cwd",), "cwd"),
    (("Content", "CodeContent"), "content"),
    (("Target", "TargetContent"), "old_string"),
    (("Replacement", "ReplacementContent"), "new_string"),
    (("Edits", "ReplacementChunks"), "edits"),
)

_FILE_CHANGE_TOOLS = frozenset({
    "edit_file",
    "write_file",
    "write_to_file",
    "replace_file_content",
    "multi_replace_file_content",
})

_MAX_INLINE_MEDIA_CHARS = 64 * 1024


def _extract_agy_user_text(raw: str) -> str:
    if not raw:
        return ""
    m = _USER_REQUEST_RE.search(raw)
    if m:
        inner = _AGY_NOISE_TAGS_RE.sub("", m.group(1))
        return inner.strip()
    cleaned = _AGY_NOISE_TAGS_RE.sub("", raw)
    return cleaned.strip()


def _parse_agy_arg_value(val: Any) -> Any:
    """Decode JSON-stringified argument values such as '\"/path\"' -> '/path'."""
    if not isinstance(val, str):
        return val
    s = val.strip()
    if not s:
        return val
    try:
        return json.loads(s)
    except (json.JSONDecodeError, ValueError):
        return val


def _parse_agy_args(raw_args: Any) -> dict[str, Any]:
    if isinstance(raw_args, str):
        try:
            decoded = json.loads(raw_args)
            if isinstance(decoded, dict):
                raw_args = decoded
            else:
                return {"value": decoded}
        except (json.JSONDecodeError, ValueError):
            return {"raw": raw_args} if raw_args else {}
    if not isinstance(raw_args, dict):
        return {}
    return {str(k): _parse_agy_arg_value(v) for k, v in raw_args.items()}


def _normalize_agy_edit_entry(entry: Any) -> Any:
    if not isinstance(entry, dict):
        return entry
    out = dict(entry)
    if "old_string" not in out:
        for src in ("Target", "TargetContent"):
            if src in out and out[src] is not None:
                out["old_string"] = out[src]
                break
    if "new_string" not in out:
        for src in ("Replacement", "ReplacementContent"):
            if src in out and out[src] is not None:
                out["new_string"] = out[src]
                break
    return out


def _normalize_agy_tool_input(name: str, args: Any) -> dict[str, Any]:
    """Normalize PascalCase AGY tool input keys into canonical keys while preserving originals."""
    if not isinstance(args, dict):
        return _parse_agy_args(args)
    out = dict(args)
    for src_keys, dst_key in _AGY_KEY_ALIASES:
        if dst_key in out and out[dst_key] is not None:
            continue
        for src in src_keys:
            if src in out and out[src] is not None:
                val = out[src]
                if dst_key == "edits" and isinstance(val, list):
                    val = [_normalize_agy_edit_entry(item) for item in val]
                out[dst_key] = val
                break
    if "edits" in out and isinstance(out["edits"], list):
        out["edits"] = [_normalize_agy_edit_entry(item) for item in out["edits"]]
    return out


_UNIFIED_HUNK_HDR_RE = re.compile(
    r"^@@\s+-(\d+)(?:,(\d+))?\s+\+(\d+)(?:,(\d+))?\s+@@"
)


def _diff_to_hunks(
    old_str: str,
    new_str: str,
    *,
    start_line: int | None = None,
) -> list[dict[str, Any]]:
    """Compute normalized unified diff hunk dicts for an old/new text pair."""
    old_lines = (old_str or "").splitlines(keepends=True)
    new_lines = (new_str or "").splitlines(keepends=True)
    diff_lines = list(
        difflib.unified_diff(
            old_lines,
            new_lines,
            fromfile="a/file",
            tofile="b/file",
            lineterm="",
        )
    )
    if not diff_lines:
        return []

    offset = (start_line - 1) if isinstance(start_line, int) and start_line > 1 else 0
    hunks: list[dict[str, Any]] = []
    cur: dict[str, Any] | None = None
    for raw_line in diff_lines:
        line = raw_line.rstrip("\r\n")
        if cur is None and line.startswith(("--- ", "+++ ")):
            continue
        m = _UNIFIED_HUNK_HDR_RE.match(line)
        if m:
            old_start = int(m.group(1))
            old_count = int(m.group(2)) if m.group(2) is not None else 1
            new_start = int(m.group(3))
            new_count = int(m.group(4)) if m.group(4) is not None else 1
            if offset:
                if old_start > 0:
                    old_start += offset
                if new_start > 0:
                    new_start += offset
            cur = {
                "old_start": old_start,
                "old_lines": old_count,
                "new_start": new_start,
                "new_lines": new_count,
                "lines": [],
            }
            hunks.append(cur)
        elif cur is not None:
            cur["lines"].append(line)
    return hunks


def _make_unified_diff(path: str, old_str: str, new_str: str) -> str:
    hunks = _diff_to_hunks(old_str, new_str)
    return _format_unified_diff_from_hunks(path, hunks) if hunks else ""


def _build_agy_file_change(
    name: str,
    tool_id: str,
    norm_input: dict[str, Any],
) -> dict[str, Any] | None:
    """Build canonical ChatEvent v1 file_change fields for AGY file-editing tools."""
    if name not in _FILE_CHANGE_TOOLS:
        return None
    path = str(norm_input.get("file_path") or norm_input.get("path") or "").strip()
    if not path:
        return None

    if name in ("write_file", "write_to_file"):
        content = str(norm_input.get("content") or "")
        overwrite = norm_input.get("Overwrite") is True or norm_input.get("overwrite") is True
        kind = "edit" if overwrite else "create"
        hunks = _diff_to_hunks("", content)
        payload: dict[str, Any] = {
            "path": path,
            "kind": kind,
            "action": kind,
            "tool_id": tool_id,
            "diff": _format_unified_diff_from_hunks(path, hunks) if hunks else "",
            "content": content,
        }
        if hunks:
            payload["hunks"] = hunks
        return payload

    # edit_file / replace_file_content / multi_replace_file_content
    raw_edits = norm_input.get("edits")
    if isinstance(raw_edits, list) and raw_edits:
        hunks: list[dict[str, Any]] = []
        for entry in raw_edits:
            if not isinstance(entry, dict):
                continue
            old_s = str(entry.get("old_string") or entry.get("Target") or entry.get("TargetContent") or "")
            new_s = str(entry.get("new_string") or entry.get("Replacement") or entry.get("ReplacementContent") or "")
            start_line = _parse_int_opt(entry.get("StartLine", entry.get("start_line")))
            hunks.extend(_diff_to_hunks(old_s, new_s, start_line=start_line))
        payload = {
            "path": path,
            "kind": "edit",
            "action": "edit",
            "tool_id": tool_id,
            "diff": _format_unified_diff_from_hunks(path, hunks) if hunks else "",
        }
        if hunks:
            payload["hunks"] = hunks
        return payload

    old_s = str(norm_input.get("old_string") or "")
    new_s = str(norm_input.get("new_string") or "")
    start_line = _parse_int_opt(norm_input.get("StartLine", norm_input.get("start_line")))
    hunks = _diff_to_hunks(old_s, new_s, start_line=start_line)
    payload = {
        "path": path,
        "kind": "edit",
        "action": "edit",
        "tool_id": tool_id,
        "diff": _format_unified_diff_from_hunks(path, hunks) if hunks else "",
    }
    if hunks:
        payload["hunks"] = hunks
    return payload


def _agy_tool_summary(name: str, norm_input: dict[str, Any]) -> str:
    """Build a crisp one-line summary for AGY tool_start cards."""
    pick = lambda *keys: next(
        (str(norm_input[k]).strip() for k in keys if isinstance(norm_input.get(k), str) and norm_input[k].strip()),
        "",
    )
    if name == "run_command":
        return _one_line(pick("toolSummary", "command", "CommandLine"))
    if name in _FILE_CHANGE_TOOLS or name in ("read_file", "view_file", "view_file_outline", "view_code_item"):
        return _one_line(pick("file_path", "path", "Path", "TargetFile", "AbsolutePath"))
    if name == "schedule":
        cron = pick("CronExpression")
        dur = norm_input.get("DurationSeconds")
        prompt = pick("Prompt")
        if cron:
            return _one_line(f"cron {cron}: {prompt}" if prompt else f"cron {cron}")
        if dur is not None:
            return _one_line(f"timer {dur}s: {prompt}" if prompt else f"timer {dur}s")
        return _one_line(prompt)
    return _one_line(pick("toolSummary", "file_path", "command", "Query", "query", "Url", "url", "Action"), 100)


def _clean_generic_output(text: str) -> str:
    if not text:
        return ""
    return _GENERIC_META_HEADER_RE.sub("", text, count=1)


def _extract_conversation_id(output: str) -> str:
    s = (output or "").strip()
    if not s:
        return ""
    if s.startswith("{"):
        try:
            obj = json.loads(s)
            if isinstance(obj, dict):
                for key in ("conversationId", "conversation_id"):
                    val = obj.get(key)
                    if isinstance(val, str) and val.strip():
                        return val.strip()
        except (json.JSONDecodeError, ValueError):
            pass
    m = _CONVERSATION_ID_RE.search(s)
    return m.group(1).strip() if m else ""


def _extract_agy_bg_task_id(output: str) -> str:
    m = _AGY_AUTO_BG_RE.search(output or "")
    if m:
        return m.group(1).strip().rstrip(".,;:)")
    m = _AGY_TASK_ID_RE.search(output or "")
    return m.group(1).strip().rstrip(".,;:)") if m else ""


def _extract_agy_task_log_path(text: str) -> str:
    m = _AGY_TASK_LOG_RE.search(text or "")
    if not m:
        return ""
    return m.group(1).strip().rstrip(".,;)")


def _parse_duration_ms(raw: str) -> int | None:
    """Parse human duration strings such as '31s', '1m37s', '1h2m3s', '450ms' into milliseconds."""
    if not raw:
        return None
    matches = list(_AGY_DURATION_PART_RE.finditer(raw.strip()))
    if not matches:
        return None
    total_ms = 0.0
    for m in matches:
        val = float(m.group(1))
        unit = m.group(2).lower()
        if unit == "ms":
            total_ms += val
        elif unit == "s":
            total_ms += val * 1000.0
        elif unit == "m":
            total_ms += val * 60_000.0
        elif unit == "h":
            total_ms += val * 3_600_000.0
    return int(round(total_ms))


def _parse_agy_message_envelopes(raw: str) -> list[dict[str, str]]:
    """Extract one or more `[Message] timestamp=... sender=... priority=... content=...` envelopes."""
    if not raw or "[Message]" not in raw:
        return []
    matches = list(_AGY_MSG_HEADER_RE.finditer(raw))
    if not matches:
        return []
    envelopes: list[dict[str, str]] = []
    for i, m in enumerate(matches):
        end = matches[i + 1].start() if (i + 1) < len(matches) else len(raw)
        body = raw[m.end() : end]
        body = _INTER_MSG_WRAPPER_RE.sub("", body).strip()
        envelopes.append({
            "timestamp": m.group(1).strip(),
            "sender": m.group(2).strip(),
            "priority": m.group(3).strip(),
            "content": body,
        })
    return envelopes


def _parse_bg_task_notification(sender: str, body: str) -> dict[str, Any] | None:
    """Parse a background task notification envelope into structured metadata, or None."""
    is_task_sender = "/task-" in sender or sender.startswith("task-")
    res_match = _AGY_TASK_RESULT_RE.search(body)
    still_match = _AGY_STILL_RUNNING_RE.match(body)
    if not (is_task_sender or res_match or still_match):
        return None

    task_id = (res_match.group(1).strip() if res_match else "") or (sender if is_task_sender else "")
    if not task_id:
        task_id = _extract_agy_bg_task_id(body) or sender

    output_file = _extract_agy_task_log_path(body)
    duration_ms: int | None = None
    dur_match = _AGY_DURATION_LINE_RE.search(body)
    if dur_match:
        duration_ms = _parse_duration_ms(dur_match.group(1))
    elif still_match and still_match.group(1):
        duration_ms = _parse_duration_ms(still_match.group(1))

    exit_code: int | None = None
    ec_match = _AGY_EXIT_CODE_RE.search(body)
    if ec_match:
        try:
            exit_code = int(ec_match.group(1))
        except ValueError:
            exit_code = None

    command_hint = ""
    if still_match:
        state = "working"
        command_hint = (still_match.group(2) or "").strip()
        output_text = _AGY_TRAILING_LOG_LINE_RE.sub("", body).strip()
    else:
        verb = (res_match.group(2) if res_match else "").lower()
        header_part = _AGY_COMMAND_OUTPUT_SPLIT_RE.split(body, maxsplit=1)[0]
        header_low = header_part.lower()
        if verb in ("canceled", "cancelled", "killed", "stopped") or any(
            w in header_low for w in ("canceled", "cancelled", "killed", "terminated by user")
        ):
            state = "stopped"
        elif exit_code is not None and exit_code != 0:
            state = "failed"
        elif verb == "failed" or "failed with error" in header_low:
            state = "failed"
        else:
            state = "completed"

        parts = _AGY_COMMAND_OUTPUT_SPLIT_RE.split(body, maxsplit=1)
        if len(parts) == 2:
            output_text = _AGY_TRAILING_LOG_LINE_RE.sub("", parts[1]).strip()
        else:
            # Strip the leading Task id "..." finished with result: line when no explicit Command output section exists.
            stripped = re.sub(r"^Task id\s+\"[^\"]+\"[^\n]*\n?", "", body, count=1, flags=re.IGNORECASE)
            output_text = _AGY_TRAILING_LOG_LINE_RE.sub("", stripped).strip()

    return {
        "task_id": task_id,
        "state": state,
        "exit_code": exit_code,
        "duration_ms": duration_ms,
        "output_file": output_file or None,
        "output": _cap_text(output_text, _MAX_EVENT_TEXT_CHARS),
        "command_hint": command_hint,
    }


def _normalize_agy_media(raw_media: Any) -> list[dict[str, Any]]:
    """Normalize GENERIC.media items into ChatEvent v1 MediaAttachment dicts without huge blobs."""
    if not isinstance(raw_media, list):
        return []
    out: list[dict[str, Any]] = []
    for item in raw_media:
        if not isinstance(item, dict):
            continue
        mime = str(item.get("mime_type") or item.get("mimeType") or "").strip()
        uri = str(item.get("uri") or item.get("Uri") or "").strip()
        path = str(item.get("path") or item.get("Path") or "").strip()
        if not path and uri.startswith("file://"):
            path = uri[len("file://") :]
        label = str(item.get("label") or item.get("name") or "").strip()
        if not label and path:
            label = os.path.basename(path)

        entry: dict[str, Any] = {
            "mime_type": mime or "application/octet-stream",
        }
        if uri:
            entry["uri"] = uri
        if path:
            entry["path"] = path
        if label:
            entry["label"] = label

        # Only inline data_url when no uri/path exists and payload is small/bounded.
        if not uri and not path:
            data_url = item.get("data_url") or item.get("dataUrl")
            if isinstance(data_url, str) and data_url and len(data_url) <= _MAX_INLINE_MEDIA_CHARS:
                entry["data_url"] = data_url
            else:
                raw_data = item.get("data")
                if isinstance(raw_data, str) and raw_data and len(raw_data) <= _MAX_INLINE_MEDIA_CHARS:
                    if raw_data.startswith("data:"):
                        entry["data_url"] = raw_data
                    elif mime:
                        entry["data_url"] = f"data:{mime};base64,{raw_data}"

        if uri or path or "data_url" in entry:
            out.append(entry)
    return out


def _normalize_agy_steps(raw_steps: Any) -> list[dict[str, Any]]:
    if not isinstance(raw_steps, list):
        return []
    tasks: list[dict[str, Any]] = []
    for step in raw_steps:
        if not isinstance(step, dict):
            continue
        title = str(step.get("title") or step.get("content") or "").strip()
        if not title:
            continue
        raw_st = str(step.get("status") or "").strip().lower()
        if raw_st in ("done", "completed"):
            status = "completed"
        elif raw_st == "in_progress":
            status = "in_progress"
        else:
            status = "pending"
        tasks.append({"content": title, "status": status})
    return tasks


def _step_key(record: dict[str, Any]) -> str:
    for field in ("step_index", "index", "id", "uuid"):
        v = record.get(field)
        if v is not None and str(v) != "":
            return str(v)
    ts = str(record.get("timestamp") or record.get("created_at") or "")
    rtype = str(record.get("type") or "")
    snippet = str(record.get("content") or record.get("thinking") or "")[:128]
    return f"{rtype}:{ts}:{snippet}"


class AgyTranscriptAdapter(TranscriptAdapter):
    """Parses Antigravity transcript_full.jsonl / transcript.jsonl into ChatEvent v1."""

    provider = "agy"

    def __init__(self) -> None:
        super().__init__()
        self._pending_tools: collections.deque[tuple[str, str]] = collections.deque()
        self._subagents: dict[str, dict[str, Any]] = {}
        self._subagents_by_conv_id: dict[str, dict[str, Any]] = {}
        self._bg_tasks: dict[str, dict[str, Any]] = {}
        self._bg_tasks_by_task_id: dict[str, dict[str, Any]] = {}
        self._run_command_args: dict[str, dict[str, Any]] = {}
        self._questions: dict[str, list[dict[str, Any]]] = {}
        self._suppressed_tool_results: set[str] = set()

    def reset(self) -> None:
        super().reset()
        self._pending_tools.clear()
        self._subagents.clear()
        self._subagents_by_conv_id.clear()
        self._bg_tasks.clear()
        self._bg_tasks_by_task_id.clear()
        self._run_command_args.clear()
        self._questions.clear()
        self._suppressed_tool_results.clear()

    def _lookup_subagent(self, agent_id: str) -> dict[str, Any] | None:
        if not agent_id:
            return None
        meta = self._subagents_by_conv_id.get(agent_id)
        if meta is not None:
            return meta
        for item in self._subagents.values():
            if item.get("agent_id") == agent_id or item.get("tool_id") == agent_id:
                return item
        return None

    def _lookup_bg_task(self, task_id: str) -> dict[str, Any] | None:
        if not task_id:
            return None
        meta = self._bg_tasks_by_task_id.get(task_id)
        if meta is not None:
            return meta
        for item in self._bg_tasks.values():
            if item.get("task_id") == task_id or item.get("tool_id") == task_id:
                return item
        return None

    def _parse_record(
        self,
        record: dict[str, Any],
        *,
        session_id: str = "",
    ) -> list[dict[str, Any]]:
        rtype = str(record.get("type") or "").upper()
        if not rtype:
            return []

        sid = session_id or str(record.get("conversation_id") or record.get("session_id") or "")
        ts = record.get("timestamp") or record.get("created_at") or record.get("ts")
        skey = _step_key(record)

        if rtype == "USER_INPUT":
            return self._parse_user_input(record, sid=sid, ts=ts, skey=skey)
        if rtype == "PLANNER_RESPONSE":
            return self._parse_planner_response(record, sid=sid, ts=ts, skey=skey)
        if rtype == "GENERIC":
            return self._parse_generic(record, sid=sid, ts=ts, skey=skey)
        if rtype == "SYSTEM_MESSAGE":
            return self._parse_system_message(record, sid=sid, ts=ts, skey=skey)
        if rtype == "CHECKPOINT":
            return self._parse_checkpoint(record, sid=sid, ts=ts, skey=skey)
        return []

    def _parse_checkpoint(
        self,
        record: dict[str, Any],
        *,
        sid: str,
        ts: Any,
        skey: str,
    ) -> list[dict[str, Any]]:
        in_tok = int(record.get("input_tokens") or 0)
        cache_tok = int(record.get("cache_read_tokens") or 0)
        out_tok = int(record.get("output_tokens") or 0)
        tokens_before = record.get("tokens_before")
        if tokens_before is None and (in_tok + cache_tok) > 0:
            tokens_before = in_tok + cache_tok
        tokens_after = record.get("tokens_after")
        if tokens_after is None and out_tok > 0:
            tokens_after = out_tok
        return [
            make_event(
                "notice",
                session_id=sid,
                seq=self._next_seq(),
                event_id=stable_event_id("agy", skey, 0, "notice"),
                ts=ts,
                provider=self.provider,
                kind="compaction",
                label="上下文已压缩",
                tokens_before=tokens_before,
                tokens_after=tokens_after,
                tone="info",
            )
        ]

    def _parse_user_input(
        self,
        record: dict[str, Any],
        *,
        sid: str,
        ts: Any,
        skey: str,
    ) -> list[dict[str, Any]]:
        raw = str(record.get("content") or "")
        if not raw:
            return []

        if _CONTEXT_SUMMARY_RE.search(raw):
            events = [
                make_event(
                    "notice",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("agy", skey, 0, "notice"),
                    ts=ts,
                    provider=self.provider,
                    kind="compaction",
                    label="上下文已压缩",
                    tone="info",
                )
            ]
            # If a genuine <USER_REQUEST> accompanies the summary, keep that user prompt cleanly.
            m = _USER_REQUEST_RE.search(raw)
            if m and m.group(1).strip():
                cleaned_req = _AGY_NOISE_TAGS_RE.sub("", m.group(1)).strip()
                if cleaned_req:
                    events.append(
                        make_event(
                            "user_message",
                            session_id=sid,
                            seq=self._next_seq(),
                            event_id=stable_event_id("agy", skey, 1, "user_message"),
                            ts=ts,
                            provider=self.provider,
                            text=cleaned_req,
                        )
                    )
            return events

        # Never leak an injected <SYSTEM_MESSAGE> or [Message] envelope as a human user bubble.
        if not _USER_REQUEST_RE.search(raw) and (
            _SYSTEM_MSG_TAG_RE.search(raw) or _AGY_MSG_HEADER_RE.search(raw)
        ):
            return self._parse_system_message(record, sid=sid, ts=ts, skey=skey)

        text = _extract_agy_user_text(raw)
        if not text:
            return []
        return [
            make_event(
                "user_message",
                session_id=sid,
                seq=self._next_seq(),
                event_id=stable_event_id("agy", skey, 0, "user_message"),
                ts=ts,
                provider=self.provider,
                text=text,
            )
        ]

    def _parse_tool_call(
        self,
        tc: dict[str, Any],
        *,
        sid: str,
        ts: Any,
        skey: str,
        idx: int,
    ) -> list[dict[str, Any]]:
        name = str(tc.get("name") or "")
        tool_id = str(tc.get("id") or stable_event_id("agy", skey, idx, "tool_call"))
        parsed_args = _parse_agy_args(tc.get("args"))
        norm_input = _normalize_agy_tool_input(name, parsed_args)
        self._pending_tools.append((tool_id, name))

        # 1. invoke_subagent -> subagent_update
        if name == "invoke_subagent":
            role = str(parsed_args.get("Role") or "").strip()
            type_name = str(parsed_args.get("TypeName") or "").strip()
            model_arg = str(parsed_args.get("Model") or "").strip()
            prompt = str(parsed_args.get("Prompt") or "").strip()
            label = _one_line(role or type_name or "Subagent", 100)
            desc = prompt[:200] if prompt else None
            meta = {
                "agent_id": tool_id,
                "tool_id": tool_id,
                "label": label,
                "agent_type": type_name or None,
                "model": model_arg or None,
                "description": desc,
                "state": "working",
            }
            self._subagents[tool_id] = meta
            return [
                make_event(
                    "subagent_update",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("agy", skey, idx, "subagent_update"),
                    ts=ts,
                    provider=self.provider,
                    agent_id=tool_id,
                    tool_id=tool_id,
                    label=label,
                    agent_type=meta["agent_type"],
                    model=meta["model"],
                    state="working",
                    description=desc,
                )
            ]

        # 2. update_steps -> task_list
        if name == "update_steps":
            self._suppressed_tool_results.add(tool_id)
            tasks = _normalize_agy_steps(parsed_args.get("steps"))
            return [
                make_event(
                    "task_list",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("agy", skey, idx, "task_list"),
                    ts=ts,
                    provider=self.provider,
                    tasks=tasks,
                )
            ]

        # 3. ask_question -> question
        if name == "ask_question":
            questions = _normalize_questions(parsed_args.get("questions"))
            self._questions[tool_id] = questions
            return [
                make_event(
                    "question",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("agy", skey, idx, "question"),
                    ts=ts,
                    provider=self.provider,
                    tool_id=tool_id,
                    questions=questions,
                    answered=False,
                )
            ]

        # 4. send_message -> outbound agent_message
        if name == "send_message":
            self._suppressed_tool_results.add(tool_id)
            recipient = str(parsed_args.get("Recipient") or parsed_args.get("recipient") or "").strip()
            message = str(parsed_args.get("Message") or parsed_args.get("message") or "").strip()
            target_meta = self._lookup_subagent(recipient)
            target_label = (target_meta["label"] if target_meta else recipient) or "Agent"
            return [
                make_event(
                    "agent_message",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("agy", skey, idx, "agent_message"),
                    ts=ts,
                    provider=self.provider,
                    sender_id=sid or None,
                    sender_label="主 Agent",
                    sender_kind="parent",
                    target=target_label,
                    direction="outbound",
                    summary=_one_line(message, 160),
                    text=message,
                    has_transcript=bool(_UUID_RE.match(recipient)),
                )
            ]

        # 5. manage_task(Action="kill") -> background_task(state="stopped")
        if name == "manage_task":
            action = str(parsed_args.get("Action") or parsed_args.get("action") or "").strip().lower()
            target_tid = str(parsed_args.get("TaskId") or parsed_args.get("task_id") or "").strip()
            if action == "kill" and target_tid:
                self._suppressed_tool_results.add(tool_id)
                meta = self._lookup_bg_task(target_tid) or {
                    "task_id": target_tid,
                    "tool_id": tool_id,
                    "kind": "shell",
                    "label": target_tid.rsplit("/", 1)[-1],
                    "command": None,
                }
                meta["state"] = "stopped"
                self._bg_tasks_by_task_id[target_tid] = meta
                return [
                    make_event(
                        "background_task",
                        session_id=sid,
                        seq=self._next_seq(),
                        event_id=stable_event_id("agy", skey, idx, "background_task"),
                        ts=ts,
                        provider=self.provider,
                        task_id=target_tid,
                        tool_id=meta.get("tool_id") or tool_id,
                        kind=meta.get("kind") or "shell",
                        label=meta.get("label") or target_tid.rsplit("/", 1)[-1],
                        state="stopped",
                        command=meta.get("command"),
                        output_file=meta.get("output_file"),
                        summary="已终止后台任务",
                    )
                ]

        # 6. manage_subagents(Action="kill"|"kill_all") -> subagent_update(state="stopped")
        if name == "manage_subagents":
            action = str(parsed_args.get("Action") or parsed_args.get("action") or "").strip().lower()
            if action in ("kill", "kill_all"):
                self._suppressed_tool_results.add(tool_id)
                targets: list[tuple[str, dict[str, Any]]] = []
                if action == "kill":
                    raw_cids = parsed_args.get("ConversationIds") or parsed_args.get("conversation_ids") or []
                    if isinstance(raw_cids, str):
                        raw_cids = [raw_cids]
                    if isinstance(raw_cids, list):
                        for raw_cid in raw_cids:
                            cid = str(raw_cid or "").strip()
                            if not cid:
                                continue
                            meta = self._lookup_subagent(cid) or {
                                "agent_id": cid,
                                "tool_id": None,
                                "label": cid[:8],
                                "agent_type": None,
                                "model": None,
                                "description": None,
                            }
                            targets.append((cid, meta))
                else:
                    seen_ids: set[str] = set()
                    for cid, meta in list(self._subagents_by_conv_id.items()):
                        if meta.get("state") in ("completed", "failed", "stopped"):
                            continue
                        seen_ids.add(cid)
                        targets.append((cid, meta))
                    for tid, meta in list(self._subagents.items()):
                        aid = str(meta.get("agent_id") or tid)
                        if aid in seen_ids or meta.get("state") in ("completed", "failed", "stopped"):
                            continue
                        seen_ids.add(aid)
                        targets.append((aid, meta))

                events: list[dict[str, Any]] = []
                for t_idx, (cid, meta) in enumerate(targets):
                    meta["state"] = "stopped"
                    events.append(
                        make_event(
                            "subagent_update",
                            session_id=sid,
                            seq=self._next_seq(),
                            event_id=stable_event_id("agy", skey, idx, f"subagent_stop_{t_idx}"),
                            ts=ts,
                            provider=self.provider,
                            agent_id=cid,
                            tool_id=meta.get("tool_id"),
                            label=meta.get("label") or cid[:8],
                            agent_type=meta.get("agent_type"),
                            model=meta.get("model"),
                            state="stopped",
                            description=meta.get("description"),
                            summary="已终止子 Agent",
                            has_transcript=bool(_UUID_RE.match(cid) or cid in self._subagents_by_conv_id),
                        )
                    )
                return events

        # 6b. AGY native swarm tool (add / kill / title) -> subagent_update / notice
        if name == "swarm":
            action = str(parsed_args.get("action") or "").strip().lower()
            wname = str(parsed_args.get("name") or "").strip()
            if action == "add" and wname:
                brief = str(parsed_args.get("brief") or "").strip()
                model_arg = str(parsed_args.get("model") or "").strip()
                tasks_arg = parsed_args.get("tasks")
                count_n = parsed_args.get("n")
                names: list[str] = []
                if isinstance(tasks_arg, list) and len(tasks_arg) > 0:
                    names = [f"{wname}-{i + 1}" for i in range(len(tasks_arg))]
                elif isinstance(count_n, int) and count_n > 1:
                    names = [f"{wname}-{i + 1}" for i in range(min(count_n, 16))]
                else:
                    names = [wname]
                events: list[dict[str, Any]] = []
                for w_idx, member in enumerate(names):
                    aid = f"swarm:{member}"
                    meta = {
                        "agent_id": aid,
                        "tool_id": tool_id,
                        "label": member,
                        "agent_type": "swarm",
                        "model": model_arg or None,
                        "description": brief[:200] if brief else None,
                        "state": "working",
                    }
                    self._subagents[aid] = meta
                    events.append(
                        make_event(
                            "subagent_update",
                            session_id=sid,
                            seq=self._next_seq(),
                            event_id=stable_event_id("agy", skey, idx, f"swarm_add_{w_idx}"),
                            ts=ts,
                            provider=self.provider,
                            agent_id=aid,
                            tool_id=tool_id,
                            label=member,
                            agent_type="swarm",
                            model=model_arg or None,
                            state="working",
                            description=brief[:200] if brief else None,
                        )
                    )
                return events
            if action == "kill" and wname:
                self._suppressed_tool_results.add(tool_id)
                aid = f"swarm:{wname}"
                meta = self._subagents.get(aid) or {"agent_id": aid, "label": wname, "agent_type": "swarm"}
                meta["state"] = "stopped"
                return [
                    make_event(
                        "subagent_update",
                        session_id=sid,
                        seq=self._next_seq(),
                        event_id=stable_event_id("agy", skey, idx, "swarm_kill"),
                        ts=ts,
                        provider=self.provider,
                        agent_id=aid,
                        tool_id=tool_id,
                        label=wname,
                        agent_type="swarm",
                        model=meta.get("model"),
                        state="stopped",
                        summary="Swarm 成员已结束",
                    )
                ]
            if action == "title":
                title_str = str(parsed_args.get("title") or "").strip()
                if title_str:
                    self._suppressed_tool_results.add(tool_id)
                    return [
                        make_event(
                            "notice",
                            session_id=sid,
                            seq=self._next_seq(),
                            event_id=stable_event_id("agy", skey, idx, "swarm_title"),
                            ts=ts,
                            provider=self.provider,
                            kind="info",
                            label=f"Swarm 群组：{title_str}",
                            tone="info",
                        )
                    ]

        # 7. run_command(IsDaemon=True) -> background_task; also track regular run_command / schedule for auto-bg
        if name == "run_command":
            command = str(norm_input.get("command") or "").strip()
            summary = str(parsed_args.get("toolSummary") or "").strip()
            self._run_command_args[tool_id] = {
                "command": command,
                "summary": summary,
                "kind": "shell",
            }
            if parsed_args.get("IsDaemon") is True:
                label = _one_line(summary or command[:100] or "Daemon", 100)
                meta = {
                    "task_id": tool_id,
                    "tool_id": tool_id,
                    "kind": "shell",
                    "label": label,
                    "command": command or None,
                    "state": "working",
                }
                self._bg_tasks[tool_id] = meta
                return [
                    make_event(
                        "background_task",
                        session_id=sid,
                        seq=self._next_seq(),
                        event_id=stable_event_id("agy", skey, idx, "background_task"),
                        ts=ts,
                        provider=self.provider,
                        task_id=tool_id,
                        tool_id=tool_id,
                        kind="shell",
                        label=label,
                        state="working",
                        command=command or None,
                    )
                ]

        if name == "schedule":
            prompt = str(parsed_args.get("Prompt") or "").strip()
            cron = str(parsed_args.get("CronExpression") or "").strip()
            dur = parsed_args.get("DurationSeconds")
            sched_desc = (f"cron {cron}" if cron else (f"timer {dur}s" if dur is not None else "schedule"))
            self._run_command_args[tool_id] = {
                "command": sched_desc,
                "summary": _one_line(f"{sched_desc}: {prompt}" if prompt else sched_desc, 100),
                "kind": "monitor",
            }

        # 8. Standard tool_start (+ optional file_change for edit/write tools)
        summary_str = _agy_tool_summary(name, norm_input)
        out_events = [
            make_event(
                "tool_start",
                session_id=sid,
                seq=self._next_seq(),
                event_id=stable_event_id("agy", skey, idx, "tool_start"),
                ts=ts,
                provider=self.provider,
                tool_id=tool_id,
                name=name,
                input=norm_input,
                summary=summary_str or None,
            )
        ]

        fc_fields = _build_agy_file_change(name, tool_id, norm_input)
        if fc_fields is not None:
            art_meta = parsed_args.get("ArtifactMetadata")
            if isinstance(art_meta, dict):
                fc_fields["is_artifact"] = True
                art_sum = str(art_meta.get("Summary") or "").strip()
                if art_sum:
                    fc_fields["artifact_summary"] = _one_line(art_sum, 180)
            out_events.append(
                make_event(
                    "file_change",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("agy", skey, idx, "file_change"),
                    ts=ts,
                    provider=self.provider,
                    **fc_fields,
                )
            )
        return out_events

    def _parse_planner_response(
        self,
        record: dict[str, Any],
        *,
        sid: str,
        ts: Any,
        skey: str,
    ) -> list[dict[str, Any]]:
        events: list[dict[str, Any]] = []
        model = str(record.get("model") or "")

        thinking = record.get("thinking")
        if isinstance(thinking, str) and thinking.strip():
            events.append(
                make_event(
                    "thinking",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("agy", skey, 0, "thinking"),
                    ts=ts,
                    provider=self.provider,
                    text=thinking,
                )
            )

        raw_tool_calls = record.get("tool_calls")
        tool_calls = raw_tool_calls if isinstance(raw_tool_calls, list) else []
        for idx, tc in enumerate(tool_calls):
            if not isinstance(tc, dict):
                continue
            events.extend(self._parse_tool_call(tc, sid=sid, ts=ts, skey=skey, idx=idx))

        content = record.get("content")
        has_content = isinstance(content, str) and bool(content.strip())
        if has_content:
            events.append(
                make_event(
                    "assistant_message",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("agy", skey, 0, "assistant_message"),
                    ts=ts,
                    provider=self.provider,
                    text=content,
                    model=model or None,
                )
            )

        in_tok = int(record.get("input_tokens") or 0)
        out_tok = int(record.get("output_tokens") or 0)
        cache_tok = int(record.get("cache_read_tokens") or 0)
        if (in_tok + out_tok + cache_tok) > 0:
            ctx_tokens = in_tok + cache_tok
            raw_win = record.get("context_window") or record.get("model_context_window")
            if isinstance(raw_win, (int, float)) and raw_win > 0:
                ctx_window = int(raw_win)
            else:
                ml = model.lower()
                if "gemini" in ml or not ml:
                    ctx_window = 1_000_000
                elif "claude" in ml:
                    ctx_window = 200_000
                else:
                    ctx_window = 1_000_000
            ctx_pct = max(0, min(100, round(ctx_tokens * 100 / ctx_window))) if ctx_tokens > 0 else None
            events.append(
                make_event(
                    "usage",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("agy", skey, "usage", "usage"),
                    ts=ts,
                    provider=self.provider,
                    input_tokens=in_tok,
                    output_tokens=out_tok,
                    cache_read_tokens=cache_tok,
                    context_tokens=ctx_tokens,
                    context_window=ctx_window,
                    context_pct=ctx_pct,
                    model=model or None,
                )
            )

        if not tool_calls and has_content:
            events.append(
                make_event(
                    "turn_end",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("agy", skey, "end", "turn_end"),
                    ts=ts,
                    provider=self.provider,
                )
            )

        return events

    def _parse_generic(
        self,
        record: dict[str, Any],
        *,
        sid: str,
        ts: Any,
        skey: str,
    ) -> list[dict[str, Any]]:
        source = str(record.get("source") or "").upper()
        if source and source != "MODEL":
            return []

        if self._pending_tools:
            tool_id, tool_name = self._pending_tools.popleft()
        else:
            tool_id = str(record.get("tool_id") or stable_event_id("agy", skey, 0, "tool_result_id"))
            tool_name = str(record.get("tool_name") or record.get("name") or "")

        raw_output = record.get("content")
        if raw_output is None:
            raw_output = record.get("output") or ""
        output = _clean_generic_output(str(raw_output))

        truncated_fields = record.get("truncated_fields")
        truncated = bool(truncated_fields)
        is_error = bool(record.get("is_error") or record.get("error"))
        media = _normalize_agy_media(record.get("media"))

        # 1. invoke_subagent result -> subagent_update with conversationId
        if tool_id in self._subagents or tool_name == "invoke_subagent":
            meta = self._subagents.get(tool_id) or {
                "agent_id": tool_id,
                "tool_id": tool_id,
                "label": "Subagent",
                "agent_type": None,
                "model": None,
                "description": None,
            }
            conv_id = _extract_conversation_id(output)
            if conv_id:
                meta["agent_id"] = conv_id
                meta["has_transcript"] = True
                self._subagents_by_conv_id[conv_id] = meta
            meta["state"] = "failed" if is_error else "working"
            return [
                make_event(
                    "subagent_update",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("agy", skey, 0, "subagent_update"),
                    ts=ts,
                    provider=self.provider,
                    agent_id=conv_id or tool_id,
                    tool_id=tool_id,
                    label=meta["label"],
                    agent_type=meta.get("agent_type"),
                    model=meta.get("model"),
                    state=meta["state"],
                    description=meta.get("description"),
                    has_transcript=bool(conv_id),
                )
            ]

        # 2. ask_question answer -> question(answered=True)
        if tool_id in self._questions or tool_name == "ask_question":
            questions = self._questions.get(tool_id, [])
            return [
                make_event(
                    "question",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("agy", skey, 0, "question"),
                    ts=ts,
                    provider=self.provider,
                    tool_id=tool_id,
                    questions=questions,
                    answered=True,
                    answer_text=output,
                )
            ]

        # 3. Daemon or auto-backgrounded run_command / schedule -> background_task
        cmd_meta = self._run_command_args.pop(tool_id, None)
        auto_bg_match = _AGY_AUTO_BG_RE.search(output)
        if tool_id in self._bg_tasks or (auto_bg_match and tool_name in ("run_command", "schedule", "")):
            output_file = _extract_agy_task_log_path(output) or None
            if tool_id in self._bg_tasks:
                meta = self._bg_tasks[tool_id]
                parsed_tid = _extract_agy_bg_task_id(output)
                if parsed_tid:
                    meta["task_id"] = parsed_tid
                    self._bg_tasks_by_task_id[parsed_tid] = meta
                if output_file:
                    meta["output_file"] = output_file
            else:
                parsed_tid = auto_bg_match.group(1).strip().rstrip(".,;:)") if auto_bg_match else tool_id
                desc_match = _AGY_TASK_DESC_RE.search(output)
                desc_text = desc_match.group(1).strip() if desc_match else ""
                command = (cmd_meta.get("command") if cmd_meta else "") or desc_text
                summary = (cmd_meta.get("summary") if cmd_meta else "") or command
                kind = (cmd_meta.get("kind") if cmd_meta else None) or ("monitor" if tool_name == "schedule" else "shell")
                label = _one_line(summary or parsed_tid.rsplit("/", 1)[-1], 100)
                meta = {
                    "task_id": parsed_tid,
                    "tool_id": tool_id,
                    "kind": kind,
                    "label": label,
                    "command": command or None,
                    "output_file": output_file,
                }
                self._bg_tasks[tool_id] = meta
                self._bg_tasks_by_task_id[parsed_tid] = meta

            meta["state"] = "failed" if is_error else "working"
            return [
                make_event(
                    "background_task",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("agy", skey, 0, "background_task"),
                    ts=ts,
                    provider=self.provider,
                    task_id=meta["task_id"],
                    tool_id=tool_id,
                    kind=meta["kind"],
                    label=meta["label"],
                    state=meta["state"],
                    command=meta.get("command"),
                    output_file=meta.get("output_file"),
                    output=_cap_text(output, _MAX_EVENT_TEXT_CHARS),
                )
            ]

        # 4. Suppressed trivial acks (update_steps, send_message, manage_task kill, manage_subagents kill)
        if tool_id in self._suppressed_tool_results and not is_error:
            return []

        return [
            make_event(
                "tool_result",
                session_id=sid,
                seq=self._next_seq(),
                event_id=stable_event_id("agy", skey, 0, "tool_result"),
                ts=ts,
                provider=self.provider,
                tool_id=tool_id,
                name=tool_name,
                output=output,
                is_error=is_error,
                truncated=truncated,
                media=media or None,
            )
        ]

    def _parse_system_message(
        self,
        record: dict[str, Any],
        *,
        sid: str,
        ts: Any,
        skey: str,
    ) -> list[dict[str, Any]]:
        raw = str(record.get("content") or record.get("message") or "")
        is_error_rec = bool(record.get("is_error") or str(record.get("level") or "").lower() == "error")

        events: list[dict[str, Any]] = []

        # 1. <CONTEXT_SUMMARY> inside SYSTEM_MESSAGE -> compaction notice
        if raw and _CONTEXT_SUMMARY_RE.search(raw):
            events.append(
                make_event(
                    "notice",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("agy", skey, "ctx", "notice"),
                    ts=ts,
                    provider=self.provider,
                    kind="compaction",
                    label="上下文已压缩",
                    tone="info",
                )
            )
            if "[Message]" not in raw:
                return events

        # 2. Structured `[Message] timestamp=... sender=... priority=... content=...` envelopes
        envelopes = _parse_agy_message_envelopes(raw)
        if envelopes:
            for m_idx, env in enumerate(envelopes):
                sender = env["sender"]
                priority = env["priority"]
                body = env["content"]
                env_ts = env["timestamp"] or ts

                # Case 2a: Background task notification
                bg = _parse_bg_task_notification(sender, body)
                if bg is not None:
                    task_id = bg["task_id"]
                    meta = self._lookup_bg_task(task_id)
                    if meta is None:
                        label = _one_line(bg.get("command_hint") or task_id.rsplit("/", 1)[-1], 100)
                        meta = {
                            "task_id": task_id,
                            "tool_id": None,
                            "kind": "shell",
                            "label": label,
                            "command": bg.get("command_hint") or None,
                            "output_file": bg.get("output_file"),
                        }
                        self._bg_tasks_by_task_id[task_id] = meta
                    else:
                        if bg.get("output_file"):
                            meta["output_file"] = bg["output_file"]
                        if bg.get("command_hint") and not meta.get("command"):
                            meta["command"] = bg["command_hint"]

                    meta["state"] = bg["state"]
                    if bg["exit_code"] is not None:
                        meta["exit_code"] = bg["exit_code"]
                    if bg["duration_ms"] is not None:
                        meta["duration_ms"] = bg["duration_ms"]

                    if bg["state"] == "working":
                        summary = _one_line(body, 160)
                    elif bg["exit_code"] is not None:
                        summary = f"exit {bg['exit_code']}"
                        if bg.get("output"):
                            summary = _one_line(f"exit {bg['exit_code']} · {bg['output']}", 160)
                    else:
                        summary = _one_line(bg.get("output") or bg["state"], 160)

                    events.append(
                        make_event(
                            "background_task",
                            session_id=sid,
                            seq=self._next_seq(),
                            event_id=stable_event_id("agy", skey, m_idx, "background_task"),
                            ts=env_ts,
                            provider=self.provider,
                            task_id=task_id,
                            tool_id=meta.get("tool_id"),
                            kind=meta.get("kind") or "shell",
                            label=meta.get("label") or task_id.rsplit("/", 1)[-1],
                            state=bg["state"],
                            command=meta.get("command"),
                            exit_code=bg["exit_code"],
                            duration_ms=bg["duration_ms"],
                            output_file=meta.get("output_file"),
                            output=bg["output"],
                            summary=summary or None,
                        )
                    )
                    continue

                # Case 2b: sender=system (subagent idle/error, quota/rate limit, or system notice)
                if sender.lower() == "system":
                    err_match = _AGY_SUBAGENT_ERR_RE.match(body)
                    if err_match:
                        sub_role = err_match.group(1).strip()
                        sub_id = err_match.group(2).strip()
                        err_detail = err_match.group(3).strip()
                        meta = self._lookup_subagent(sub_id)
                        label = meta["label"] if meta else _one_line(sub_role or sub_id[:8], 100)
                        if meta is not None:
                            meta["state"] = "failed"
                        events.append(
                            make_event(
                                "subagent_update",
                                session_id=sid,
                                seq=self._next_seq(),
                                event_id=stable_event_id("agy", skey, m_idx, "subagent_error"),
                                ts=env_ts,
                                provider=self.provider,
                                agent_id=sub_id,
                                tool_id=meta.get("tool_id") if meta else None,
                                label=label,
                                agent_type=meta.get("agent_type") if meta else None,
                                model=meta.get("model") if meta else None,
                                state="failed",
                                summary=_one_line(err_detail or body, 160),
                                result=_cap_text(err_detail or body, _MAX_EVENT_TEXT_CHARS),
                                has_transcript=bool(_UUID_RE.match(sub_id)),
                            )
                        )
                        if _QUOTA_LIMIT_RE.search(err_detail or body):
                            events.append(
                                make_event(
                                    "notice",
                                    session_id=sid,
                                    seq=self._next_seq(),
                                    event_id=stable_event_id("agy", skey, m_idx, "usage_limit"),
                                    ts=env_ts,
                                    provider=self.provider,
                                    kind="usage_limit",
                                    label="配额或频率受限",
                                    detail=_one_line(err_detail or body, 240),
                                    tone="warn",
                                    can_continue=True,
                                )
                            )
                        continue

                    idle_match = _AGY_SUBAGENT_IDLE_RE.match(body)
                    if idle_match:
                        sub_id = idle_match.group(1).strip()
                        last_resp = (idle_match.group(2) or "").strip()
                        meta = self._lookup_subagent(sub_id)
                        if meta is not None and meta.get("state") == "working":
                            meta["state"] = "completed"
                            events.append(
                                make_event(
                                    "subagent_update",
                                    session_id=sid,
                                    seq=self._next_seq(),
                                    event_id=stable_event_id("agy", skey, m_idx, "subagent_idle"),
                                    ts=env_ts,
                                    provider=self.provider,
                                    agent_id=sub_id,
                                    tool_id=meta.get("tool_id"),
                                    label=meta["label"],
                                    agent_type=meta.get("agent_type"),
                                    model=meta.get("model"),
                                    state="completed",
                                    summary=_one_line(last_resp or "子 Agent 已完成", 160),
                                    result=_cap_text(last_resp, _MAX_EVENT_TEXT_CHARS),
                                    has_transcript=True,
                                )
                            )
                        continue

                    if body and _QUOTA_LIMIT_RE.search(body):
                        events.append(
                            make_event(
                                "notice",
                                session_id=sid,
                                seq=self._next_seq(),
                                event_id=stable_event_id("agy", skey, m_idx, "usage_limit"),
                                ts=env_ts,
                                provider=self.provider,
                                kind="usage_limit",
                                label="配额或频率受限",
                                detail=_one_line(body, 240),
                                tone="warn",
                                can_continue=True,
                            )
                        )
                    elif body and not _is_trivial_system_boilerplate(body):
                        events.append(
                            make_event(
                                "notice",
                                session_id=sid,
                                seq=self._next_seq(),
                                event_id=stable_event_id("agy", skey, m_idx, "system_notice"),
                                ts=env_ts,
                                provider=self.provider,
                                kind="system",
                                label=_one_line(body, 100),
                                detail=(body[:500] if len(body) > 100 else None),
                                tone="warn" if is_error_rec else "info",
                            )
                        )
                    continue

                # Case 2c: Subagent / Peer / Parent message
                is_uuid = bool(_UUID_RE.match(sender))
                meta = self._lookup_subagent(sender)
                if meta is not None:
                    sender_kind = "subagent"
                    sender_label = meta["label"]
                elif is_uuid or sender.lower() == "parent":
                    sender_kind = "parent"
                    sender_label = "主 Agent" if sender.lower() == "parent" else sender[:8]
                else:
                    sender_kind = "system"
                    sender_label = sender

                summary = _one_line(body, 160)
                events.append(
                    make_event(
                        "agent_message",
                        session_id=sid,
                        seq=self._next_seq(),
                        event_id=stable_event_id("agy", skey, m_idx, "agent_message"),
                        ts=env_ts,
                        provider=self.provider,
                        sender_id=sender,
                        sender_label=sender_label,
                        sender_kind=sender_kind,
                        direction="inbound",
                        summary=summary,
                        text=body,
                        priority=priority or None,
                        has_transcript=bool(is_uuid or (meta is not None and meta.get("has_transcript"))),
                    )
                )

                if meta is not None:
                    sub_state = "failed" if is_error_rec else "completed"
                    meta["state"] = sub_state
                    events.append(
                        make_event(
                            "subagent_update",
                            session_id=sid,
                            seq=self._next_seq(),
                            event_id=stable_event_id("agy", skey, m_idx, "subagent_done"),
                            ts=env_ts,
                            provider=self.provider,
                            agent_id=sender,
                            tool_id=meta.get("tool_id"),
                            label=meta["label"],
                            agent_type=meta.get("agent_type"),
                            model=meta.get("model"),
                            state=sub_state,
                            description=meta.get("description"),
                            summary=summary,
                            result=_cap_text(body, _MAX_EVENT_TEXT_CHARS),
                            has_transcript=True,
                        )
                    )

            return events

        # 3. Raw error SYSTEM_MESSAGE (non-envelope)
        if is_error_rec:
            msg = raw or "system error"
            if _QUOTA_LIMIT_RE.search(msg):
                events.append(
                    make_event(
                        "notice",
                        session_id=sid,
                        seq=self._next_seq(),
                        event_id=stable_event_id("agy", skey, 0, "usage_limit"),
                        ts=ts,
                        provider=self.provider,
                        kind="usage_limit",
                        label="配额或频率受限",
                        detail=_one_line(msg, 240),
                        tone="warn",
                        can_continue=True,
                    )
                )
                return events
            events.append(
                make_event(
                    "error",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("agy", skey, 0, "error"),
                    ts=ts,
                    provider=self.provider,
                    message=msg,
                    recoverable=True,
                )
            )
            return events

        return events


def _is_trivial_system_boilerplate(text: str) -> bool:
    low = (text or "").strip().lower()
    if not low:
        return True
    if low.startswith((
        "internal bootstrap",
        "you are running as a subagent",
        "the following is a <system_message>",
    )):
        return True
    return False
