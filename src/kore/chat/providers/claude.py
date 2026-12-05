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
    "attachment",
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
    if cleaned.startswith(("<local-command-caveat>", "<local-command-stdout>",
                           "<command-message>", "Caveat: The messages below")):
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


class ClaudeTranscriptAdapter(TranscriptAdapter):
    """Parses Claude Code JSONL transcript records into ChatEvent v1 dicts."""

    provider = "claude"

    def __init__(self) -> None:
        super().__init__()
        self._tool_names: dict[str, str] = {}

    def reset(self) -> None:
        super().reset()
        self._tool_names.clear()

    def _parse_record(
        self,
        record: dict[str, Any],
        *,
        session_id: str = "",
    ) -> list[dict[str, Any]]:
        rtype = str(record.get("type") or "")
        if not rtype or rtype in _NOISE_TYPES:
            return []
        if record.get("isSidechain") is True:
            return []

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

    def _parse_user(
        self,
        record: dict[str, Any],
        *,
        sid: str,
        ts: Any,
        rec_uuid: str,
    ) -> list[dict[str, Any]]:
        if record.get("isMeta") is True:
            return []

        msg = record.get("message")
        content = msg.get("content") if isinstance(msg, dict) else record.get("content")
        events: list[dict[str, Any]] = []

        if isinstance(content, str):
            cleaned = _strip_system_reminders(content)
            if cleaned:
                events.append(
                    make_event(
                        "user_message",
                        session_id=sid,
                        seq=self._next_seq(),
                        event_id=stable_event_id("claude", rec_uuid, 0, "user_message"),
                        ts=ts,
                        provider=self.provider,
                        text=cleaned,
                    )
                )
            return events

        if not isinstance(content, list):
            return events

        for idx, block in enumerate(content):
            if isinstance(block, str):
                cleaned = _strip_system_reminders(block)
                if cleaned:
                    events.append(
                        make_event(
                            "user_message",
                            session_id=sid,
                            seq=self._next_seq(),
                            event_id=stable_event_id("claude", rec_uuid, idx, "user_message"),
                            ts=ts,
                            provider=self.provider,
                            text=cleaned,
                        )
                    )
                continue

            if not isinstance(block, dict):
                continue

            btype = str(block.get("type") or "")
            if btype == "text":
                cleaned = _strip_system_reminders(str(block.get("text") or ""))
                if cleaned:
                    events.append(
                        make_event(
                            "user_message",
                            session_id=sid,
                            seq=self._next_seq(),
                            event_id=stable_event_id("claude", rec_uuid, idx, "user_message"),
                            ts=ts,
                            provider=self.provider,
                            text=cleaned,
                        )
                    )
            elif btype == "tool_result":
                tool_id = str(block.get("tool_use_id") or "")
                tool_name = self._tool_names.get(tool_id, "")
                output = _extract_content_text(block.get("content"))
                is_error = bool(block.get("is_error", False))
                events.append(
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
                    tool_id = str(block.get("id") or "")
                    name = str(block.get("name") or "")
                    raw_input = block.get("input")
                    tool_input = raw_input if isinstance(raw_input, dict) else {}
                    if tool_id and name:
                        self._tool_names[tool_id] = name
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
