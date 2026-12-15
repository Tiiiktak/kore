"""Pure-stdlib structured runtime for Claude Code ``stream-json`` mode.

Drives::

    claude -p --verbose --input-format stream-json --output-format stream-json \
        [--resume <sid>] [--fork-session] [--permission-mode <mode>]

and translates newline-delimited stdout frames into Kore ``ChatEvent`` v1 dicts.
"""
from __future__ import annotations

import base64
import collections
import json
import mimetypes
import os
import signal
import subprocess
import threading
from typing import Any, Callable

from ..events import make_event
from ..providers.claude import (
    _MAX_EVENT_TEXT_CHARS,
    _STRUCTURED_TOOLS,
    _SUBAGENT_SUMMARY_RE,
    _cap_text,
    _classify_limit_or_refusal,
    _decode_teammate_protocol_body,
    _extract_agent_id,
    _extract_bash_edit_diffs,
    _extract_bg_output_file,
    _extract_bg_task_id,
    _extract_compaction_tokens,
    _extract_send_message_text,
    _format_unified_diff_from_hunks,
    _has_teammate_message,
    _is_async_agent_spawn_result,
    _is_auto_backgrounded_bash,
    _is_sidechain_or_subagent_record,
    _is_task_notification_text,
    _make_unified_diff,
    _map_task_status,
    _normalize_patch_hunks,
    _normalize_questions,
    _normalize_todo_status,
    _normalize_todos,
    _one_line,
    _parse_agent_tool_use,
    _parse_bg_tool_use,
    _parse_int_opt,
    _parse_task_notification_xml,
    _parse_teammate_messages,
    _tool_summary,
)


class ClaudeStreamError(RuntimeError):
    """Raised on Claude stream-json transport or lifecycle errors."""


_FILE_WRITE_TOOLS = frozenset({"write", "edit", "multiedit", "notebookedit", "create", "str_replace_editor"})
_SYSTEM_TASK_SUBTYPES = frozenset({"task_started", "task_updated", "task_progress", "task_notification"})
_AGENT_TASK_TYPES = frozenset({"local_agent", "remote_agent", "in_process_teammate", "agent"})

CLAUDE_DEFAULT_MODELS: tuple[str, ...] = (
    "claude-sonnet-4-5",
    "claude-opus-4-1",
    "claude-haiku-4-5",
)
_DEFAULT_CLAUDE_CONTEXT_WINDOW = 200_000


def map_claude_permission_mode(runtime_mode: str = "", interaction_mode: str = "default") -> str:
    """Map canonical T3 RuntimeMode + InteractionMode (or legacy mode) to Claude CLI permission mode."""
    if (interaction_mode or "").strip().lower() == "plan":
        return "plan"
    raw = (runtime_mode or "").strip()
    if not raw:
        return ""
    low = raw.lower().replace("_", "-")
    if low in ("approval-required", "default", "suggest", "ask", "interactive"):
        return "default"
    if low in ("auto-accept-edits", "auto-edit", "acceptedits", "accept-edits", "auto"):
        return "acceptEdits"
    if low in ("full-access", "full-auto", "bypasspermissions", "bypass", "yolo", "never"):
        return "bypassPermissions"
    if low == "plan":
        return "plan"
    return raw


def claude_mode_to_canonical(mode: str) -> tuple[str, str]:
    """Return ``(runtime_mode, interaction_mode)`` from a Claude or canonical mode string."""
    raw = (mode or "").strip()
    low = raw.lower().replace("_", "-")
    if low == "plan":
        return "approval-required", "plan"
    if low in ("bypasspermissions", "bypass", "full-access", "full-auto", "yolo"):
        return "full-access", "default"
    if low in ("acceptedits", "accept-edits", "auto-accept-edits", "auto-edit"):
        return "auto-accept-edits", "default"
    if low == "auto":
        return "auto", "default"
    return "approval-required", "default"


def _compute_claude_context_pct(usage: dict[str, Any], context_window: int = _DEFAULT_CLAUDE_CONTEXT_WINDOW) -> int | None:
    if not isinstance(usage, dict) or context_window <= 0:
        return None
    inp = usage.get("input_tokens")
    cache_read = usage.get("cache_read_input_tokens")
    cache_create = usage.get("cache_creation_input_tokens")
    used = 0
    has_val = False
    for v in (inp, cache_read, cache_create):
        if isinstance(v, int) and not isinstance(v, bool) and v > 0:
            used += v
            has_val = True
    if not has_val or used <= 0:
        return None
    return max(0, min(100, round(used * 100 / context_window)))


def _build_claude_user_content(text: str, attachments: list[dict[str, Any]] | None = None) -> Any:
    """Build Claude stream-json ``message.content`` string or multimodal content-block list."""
    if not attachments:
        return text
    blocks: list[dict[str, Any]] = []
    if text:
        blocks.append({"type": "text", "text": text})
    for att in attachments:
        if not isinstance(att, dict):
            continue
        atype = str(att.get("type") or "").strip().lower()
        if atype in ("text", "image", "document") and (
            "source" in att or "text" in att
        ):
            blocks.append(dict(att))
            continue
        mime = str(att.get("mimeType") or att.get("mime_type") or att.get("media_type") or "").strip()
        raw_b64 = att.get("data") or att.get("base64")
        if isinstance(raw_b64, str) and raw_b64:
            eff_mime = mime or "image/png"
            if eff_mime.startswith("image/"):
                blocks.append({
                    "type": "image",
                    "source": {"type": "base64", "media_type": eff_mime, "data": raw_b64},
                })
                continue
        url = str(att.get("url") or "").strip()
        if url and (atype == "image" or mime.startswith("image/")):
            blocks.append({"type": "image", "source": {"type": "url", "url": url}})
            continue
        fpath = str(att.get("path") or "").strip()
        if fpath:
            guessed_mime = mime or (mimetypes.guess_type(fpath)[0] or "")
            if guessed_mime.startswith("image/") and os.path.isfile(fpath):
                try:
                    if os.path.getsize(fpath) <= 10 * 1024 * 1024:
                        with open(fpath, "rb") as fh:
                            b64 = base64.b64encode(fh.read()).decode("ascii")
                        blocks.append({
                            "type": "image",
                            "source": {"type": "base64", "media_type": guessed_mime, "data": b64},
                        })
                        continue
                except OSError:
                    pass
            blocks.append({"type": "text", "text": f"[attachment: {fpath}]"})
            continue
        if isinstance(att.get("text"), str):
            blocks.append({"type": "text", "text": att["text"]})
    if not blocks:
        return text
    return blocks


class _ClaudeStreamState:
    """Per-session correlation state for Claude stream-json structured events."""

    def __init__(self) -> None:
        self.tool_names: dict[str, str] = {}
        self.tool_inputs: dict[str, dict[str, Any]] = {}
        self.subagents: dict[str, dict[str, Any]] = {}
        self.subagent_by_agent_id: dict[str, dict[str, Any]] = {}
        self.bg_tasks: dict[str, dict[str, Any]] = {}
        self.bg_task_by_task_id: dict[str, dict[str, Any]] = {}
        self.questions: dict[str, list[dict[str, Any]]] = {}
        self.plan_reviews: dict[str, dict[str, Any]] = {}
        self.suppressed_tool_results: set[str] = set()
        self.tasks: dict[str, dict[str, Any]] = {}
        self.task_seq: int = 0


def _is_forked_command_task(msg: dict[str, Any]) -> bool:
    desc = str(msg.get("description") or "").strip()
    return (
        msg.get("subtype") == "task_started"
        and msg.get("task_type") == "local_agent"
        and msg.get("is_backgrounded") is False
        and msg.get("spawn_depth") == 1
        and not msg.get("tool_use_id")
        and desc.startswith("/")
    )


def _translate_system_task_frame(
    msg: dict[str, Any],
    *,
    provider: str,
    sid: str,
    seq_fn: Callable[[], int],
    state: _ClaudeStreamState | None = None,
) -> list[dict[str, Any]]:
    """Translate Claude stream-json system task_started/task_updated/task_notification frames."""
    subtype = str(msg.get("subtype") or "")
    if not _is_forked_command_task(msg) and (
        msg.get("ambient") is True or msg.get("skip_transcript") is True
    ):
        return []

    patch = msg.get("patch") if isinstance(msg.get("patch"), dict) else {}
    task_id = str(msg.get("task_id") or "").strip()
    tool_use_id = str(msg.get("tool_use_id") or patch.get("tool_use_id") or "").strip()
    if not task_id and not tool_use_id:
        return []

    task_type = str(msg.get("task_type") or "").strip().lower()
    agent_type = str(msg.get("agent_type") or msg.get("subagent_type") or "").strip()
    name_field = str(msg.get("name") or "").strip()
    description = str(msg.get("description") or patch.get("description") or "").strip()
    summary = str(msg.get("summary") or "").strip()
    result_text = str(msg.get("result") or msg.get("output") or "").strip()
    output_file = str(msg.get("output_file") or "").strip()

    usage = msg.get("usage") if isinstance(msg.get("usage"), dict) else {}
    tokens = _parse_int_opt(usage.get("total_tokens")) or _parse_int_opt(usage.get("subagent_tokens"))
    tool_uses = _parse_int_opt(usage.get("tool_uses"))
    duration_ms = _parse_int_opt(usage.get("duration_ms"))
    if duration_ms is None:
        duration_ms = _parse_int_opt(msg.get("duration_ms"))

    sub_meta = None
    bg_meta = None
    if state is not None:
        sub_meta = (
            (state.subagents.get(tool_use_id) if tool_use_id else None)
            or (state.subagent_by_agent_id.get(task_id) if task_id else None)
        )
        bg_meta = (
            (state.bg_tasks.get(tool_use_id) if tool_use_id else None)
            or (state.bg_task_by_task_id.get(task_id) if task_id else None)
        )

    is_subagent = (
        task_type in _AGENT_TASK_TYPES
        or (not task_type and bool(agent_type))
        or sub_meta is not None
        or (bg_meta is None and bool(_SUBAGENT_SUMMARY_RE.search(summary)))
    )

    if subtype == "task_started":
        ev_state = "working"
    elif subtype in ("task_updated", "task_progress"):
        ev_state = _map_task_status(msg.get("status") or patch.get("status"), default="working")
    else:
        ev_state = _map_task_status(msg.get("status"), default="completed")

    if is_subagent:
        resolved_id = task_id or (sub_meta["agent_id"] if sub_meta else "") or tool_use_id
        resolved_tool_id = tool_use_id or (sub_meta["tool_id"] if sub_meta else "") or None
        label = _one_line(
            name_field
            or (sub_meta["label"] if sub_meta else "")
            or description
            or summary
            or agent_type
            or resolved_id
            or "Subagent",
            100,
        )
        eff_agent_type = agent_type or (sub_meta.get("agent_type") if sub_meta else None) or None
        eff_model = str(msg.get("model") or "") or (sub_meta.get("model") if sub_meta else None) or None
        eff_desc = description or (sub_meta.get("description") if sub_meta else None) or None
        if state is not None:
            meta = sub_meta or {
                "agent_id": resolved_id,
                "tool_id": resolved_tool_id or "",
                "label": label,
                "agent_type": eff_agent_type,
                "model": eff_model,
                "description": eff_desc,
            }
            meta["agent_id"] = resolved_id
            if resolved_tool_id:
                state.subagents[resolved_tool_id] = meta
            if resolved_id:
                state.subagent_by_agent_id[resolved_id] = meta
        return [
            make_event(
                "subagent_update",
                session_id=sid,
                seq=seq_fn(),
                provider=provider,
                agent_id=resolved_id,
                tool_id=resolved_tool_id,
                label=label,
                agent_type=eff_agent_type,
                model=eff_model,
                state=ev_state,
                description=eff_desc,
                summary=summary or None,
                result=_cap_text(result_text, _MAX_EVENT_TEXT_CHARS),
                tokens=tokens,
                tool_uses=tool_uses,
                duration_ms=duration_ms,
                has_transcript=True,
            )
        ]

    resolved_tid = task_id or (bg_meta["task_id"] if bg_meta else "") or tool_use_id
    resolved_tool_id = tool_use_id or (bg_meta["tool_id"] if bg_meta else "") or None
    if "monitor" in task_type:
        kind = "monitor"
    elif "workflow" in task_type:
        kind = "workflow"
    else:
        kind = (bg_meta.get("kind") if bg_meta else None) or "shell"
    label = _one_line(
        summary
        or description
        or (bg_meta["label"] if bg_meta else "")
        or resolved_tid,
        120,
    )
    command = str(msg.get("command") or "") or (bg_meta.get("command") if bg_meta else None) or None
    if state is not None:
        meta = bg_meta or {
            "task_id": resolved_tid,
            "tool_id": resolved_tool_id or "",
            "kind": kind,
            "label": label,
            "command": command,
        }
        meta["task_id"] = resolved_tid
        if resolved_tool_id:
            state.bg_tasks[resolved_tool_id] = meta
        if resolved_tid:
            state.bg_task_by_task_id[resolved_tid] = meta
    return [
        make_event(
            "background_task",
            session_id=sid,
            seq=seq_fn(),
            provider=provider,
            task_id=resolved_tid,
            tool_id=resolved_tool_id,
            kind=kind,
            label=label,
            state=ev_state,
            command=command,
            summary=summary or None,
            output=_cap_text(result_text, _MAX_EVENT_TEXT_CHARS),
            output_file=output_file or None,
            duration_ms=duration_ms,
        )
    ]


def _translate_stream_task_notifications(
    text: str,
    *,
    provider: str,
    sid: str,
    seq_fn: Callable[[], int],
    state: _ClaudeStreamState | None = None,
) -> list[dict[str, Any]]:
    items = _parse_task_notification_xml(text)
    if not items:
        return []
    events: list[dict[str, Any]] = []
    for item in items:
        task_id = item["task_id"]
        tool_use_id = item["tool_use_id"]
        summary = item["summary"]
        result = item["result"]
        ev_state = _map_task_status(item["status"], default="completed")
        sub_meta = (
            ((state.subagents.get(tool_use_id) if tool_use_id else None)
             or (state.subagent_by_agent_id.get(task_id) if task_id else None))
            if state is not None
            else None
        )
        bg_meta = (
            ((state.bg_tasks.get(tool_use_id) if tool_use_id else None)
             or (state.bg_task_by_task_id.get(task_id) if task_id else None))
            if state is not None
            else None
        )
        is_subagent = sub_meta is not None or (
            bg_meta is None and bool(_SUBAGENT_SUMMARY_RE.search(summary))
        )
        if is_subagent:
            agent_id = task_id or (sub_meta["agent_id"] if sub_meta else "") or tool_use_id
            label = (sub_meta["label"] if sub_meta else "") or _one_line(summary or agent_id, 100) or "Subagent"
            events.append(
                make_event(
                    "subagent_update",
                    session_id=sid,
                    seq=seq_fn(),
                    provider=provider,
                    agent_id=agent_id,
                    tool_id=tool_use_id or (sub_meta["tool_id"] if sub_meta else None) or None,
                    label=label,
                    agent_type=sub_meta.get("agent_type") if sub_meta else None,
                    model=sub_meta.get("model") if sub_meta else None,
                    state=ev_state,
                    description=sub_meta.get("description") if sub_meta else None,
                    summary=summary or None,
                    result=_cap_text(result, _MAX_EVENT_TEXT_CHARS),
                    tokens=item["tokens"],
                    tool_uses=item.get("tool_uses"),
                    duration_ms=item["duration_ms"],
                    has_transcript=True,
                )
            )
        else:
            resolved_tid = task_id or (bg_meta["task_id"] if bg_meta else "") or tool_use_id
            events.append(
                make_event(
                    "background_task",
                    session_id=sid,
                    seq=seq_fn(),
                    provider=provider,
                    task_id=resolved_tid,
                    tool_id=tool_use_id or (bg_meta["tool_id"] if bg_meta else None) or None,
                    kind=(bg_meta.get("kind") if bg_meta else None) or ("monitor" if item.get("event") else "shell"),
                    label=_one_line(summary or (bg_meta["label"] if bg_meta else "") or resolved_tid, 120),
                    state=ev_state,
                    command=bg_meta.get("command") if bg_meta else None,
                    summary=summary or None,
                    output=_cap_text(result, _MAX_EVENT_TEXT_CHARS),
                    output_file=item["output_file"] or None,
                    duration_ms=item["duration_ms"],
                )
            )
    return events


def _translate_child_tool_activity(
    msg: dict[str, Any],
    *,
    provider: str,
    sid: str,
    seq_fn: Callable[[], int],
    state: _ClaudeStreamState | None = None,
) -> list[dict[str, Any]]:
    """Surface lightweight `current_tool` updates for subagent child tool_use frames."""
    parent_id = str(msg.get("parent_tool_use_id") or msg.get("parentToolUseID") or "").strip()
    if not parent_id:
        return []

    msg_type = str(msg.get("type") or "")
    tool_calls: list[tuple[str, dict[str, Any] | None]] = []

    if msg_type == "stream_event":
        inner = msg.get("event") if isinstance(msg.get("event"), dict) else msg
        if str(inner.get("type") or "") == "content_block_start":
            block = inner.get("content_block") if isinstance(inner.get("content_block"), dict) else {}
            if block.get("type") == "tool_use":
                tname = str(block.get("name") or "").strip()
                tinput = block.get("input") if isinstance(block.get("input"), dict) else None
                if tname:
                    tool_calls.append((tname, tinput))
    elif msg_type == "assistant":
        message = msg.get("message") if isinstance(msg.get("message"), dict) else {}
        content = message.get("content")
        if isinstance(content, list):
            for block in content:
                if isinstance(block, dict) and block.get("type") == "tool_use":
                    tname = str(block.get("name") or "").strip()
                    tinput = block.get("input") if isinstance(block.get("input"), dict) else None
                    if tname:
                        tool_calls.append((tname, tinput))

    if not tool_calls:
        return []

    sub_meta = (
        (state.subagents.get(parent_id) or state.subagent_by_agent_id.get(parent_id))
        if state is not None
        else None
    )
    resolved_agent_id = (sub_meta["agent_id"] if sub_meta else "") or parent_id
    label = (sub_meta["label"] if sub_meta else "") or parent_id

    events: list[dict[str, Any]] = []
    for tname, tinput in tool_calls:
        tsummary = _tool_summary(tname, tinput) if isinstance(tinput, dict) and tinput else ""
        events.append(
            make_event(
                "subagent_update",
                session_id=sid,
                seq=seq_fn(),
                provider=provider,
                agent_id=resolved_agent_id,
                tool_id=parent_id,
                label=label,
                agent_type=sub_meta.get("agent_type") if sub_meta else None,
                model=sub_meta.get("model") if sub_meta else None,
                state="working",
                description=sub_meta.get("description") if sub_meta else None,
                current_tool=tname,
                current_tool_summary=tsummary or None,
            )
        )
    return events


def _translate_stream_teammate_messages(
    text: str,
    *,
    provider: str,
    sid: str,
    seq_fn: Callable[[], int],
) -> list[dict[str, Any]]:
    items = _parse_teammate_messages(text)
    events: list[dict[str, Any]] = []
    for item in items:
        decoded = _decode_teammate_protocol_body(item["body"])
        body = decoded["text"]
        summary = item["summary"] or decoded["summary"] or (_one_line(body, 160) if body else "")
        teammate_id = item["teammate_id"]
        color = item["color"] or None
        events.append(
            make_event(
                "agent_message",
                session_id=sid,
                seq=seq_fn(),
                provider=provider,
                sender_id=teammate_id,
                sender_label=teammate_id,
                sender_kind="teammate",
                direction="inbound",
                color=color,
                summary=summary or None,
                text=body,
            )
        )
        if decoded["subagent_state"]:
            events.append(
                make_event(
                    "subagent_update",
                    session_id=sid,
                    seq=seq_fn(),
                    provider=provider,
                    agent_id=teammate_id,
                    label=teammate_id,
                    state=decoded["subagent_state"],
                    summary=summary or None,
                    color=color,
                )
            )
    return events


def _extract_tool_result_text(content: Any) -> Any:
    """Convert Claude tool_result content (string or content-block list) into readable output."""
    if content is None:
        return ""
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        text_parts: list[str] = []
        for item in content:
            if isinstance(item, str):
                text_parts.append(item)
            elif isinstance(item, dict):
                if isinstance(item.get("text"), str):
                    text_parts.append(item["text"])
                elif item.get("type") == "image":
                    text_parts.append("[image]")
                else:
                    text_parts.append(json.dumps(item, ensure_ascii=False))
        return "\n".join(text_parts)
    return content


def _usage_fields(usage: dict[str, Any], cost_usd: Any = None) -> dict[str, Any]:
    """Normalize Claude token usage fields into ChatEvent usage kwargs."""
    inp = usage.get("input_tokens")
    out = usage.get("output_tokens")
    cache_read = usage.get("cache_read_input_tokens")
    cache_create = usage.get("cache_creation_input_tokens")
    total: int | None = None
    if isinstance(inp, int) and isinstance(out, int):
        total = inp + out + (cache_read if isinstance(cache_read, int) else 0) + (
            cache_create if isinstance(cache_create, int) else 0
        )
    fields: dict[str, Any] = {
        "input_tokens": inp,
        "output_tokens": out,
        "cache_read_tokens": cache_read,
        "cache_creation_tokens": cache_create,
        "total_tokens": total,
        "cost_usd": cost_usd,
        "usage": dict(usage) if usage else None,
    }
    return fields


def translate_claude_message(
    msg: dict[str, Any],
    *,
    provider: str = "claude",
    session_id: str = "",
    seq_fn: Callable[[], int] | None = None,
    state: _ClaudeStreamState | None = None,
) -> list[dict[str, Any]]:
    """Translate a single Claude Code stream-json frame into ChatEvent v1 dicts."""
    if not isinstance(msg, dict):
        return []

    msg_type = str(msg.get("type") or "")
    sid = session_id or str(msg.get("session_id") or "")

    def _seq() -> int:
        return seq_fn() if seq_fn is not None else 0

    events: list[dict[str, Any]] = []

    if msg_type == "system":
        subtype = str(msg.get("subtype") or "system")
        if subtype in ("hook_started", "hook_response"):
            return events
        if subtype == "compact_boundary":
            if _is_sidechain_or_subagent_record(msg):
                return events
            pre_tok, post_tok = _extract_compaction_tokens(msg)
            events.append(
                make_event(
                    "notice",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    kind="compaction",
                    label="上下文已压缩",
                    tokens_before=pre_tok,
                    tokens_after=post_tok,
                    tone="info",
                )
            )
            return events
        if subtype in _SYSTEM_TASK_SUBTYPES:
            return _translate_system_task_frame(
                msg, provider=provider, sid=sid, seq_fn=_seq, state=state
            )
        if subtype == "api_retry":
            attempt = msg.get("attempt", "?")
            max_retries = msg.get("max_retries", "?")
            error_status = msg.get("error_status")
            if error_status is None or error_status == "":
                error_status = msg.get("error") or ""
            detail = (
                f"API 重试 {attempt}/{max_retries} ({error_status})"
                if error_status != ""
                else f"API 重试 {attempt}/{max_retries}"
            )
            events.append(
                make_event(
                    "notice",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    kind="api_retry",
                    label="API 重试中",
                    detail=detail,
                    tone="warn",
                    state="busy",
                )
            )
            return events
        if subtype in ("rate_limit_event", "rate_limit", "usage_limit", "usage_limit_reached"):
            rli = msg.get("rate_limit_info") if isinstance(msg.get("rate_limit_info"), dict) else {}
            if str(rli.get("status") or "").strip().lower() == "allowed":
                return events
            err_text = str(msg.get("message") or msg.get("detail") or msg.get("error") or "")
            notice_fields = _classify_limit_or_refusal(msg, err_text)
            if notice_fields is not None:
                events.append(
                    make_event(
                        "notice",
                        session_id=sid,
                        seq=_seq(),
                        provider=provider,
                        **notice_fields,
                    )
                )
            return events
        sys_state = "ready" if subtype == "init" else subtype
        events.append(
            make_event(
                "status",
                session_id=sid,
                seq=_seq(),
                provider=provider,
                state=sys_state,
                detail=subtype,
                model=msg.get("model"),
                tools=msg.get("tools") if isinstance(msg.get("tools"), list) else None,
                permission_mode=msg.get("permissionMode"),
                provider_session_id=msg.get("session_id"),
            )
        )
        return events

    if msg_type in ("rate_limit_event", "usage_limit", "usage_limit_reached"):
        rli = msg.get("rate_limit_info") if isinstance(msg.get("rate_limit_info"), dict) else {}
        if str(rli.get("status") or "").strip().lower() == "allowed":
            return events
        err_text = str(msg.get("message") or msg.get("detail") or msg.get("error") or "")
        notice_fields = _classify_limit_or_refusal(msg, err_text)
        if notice_fields is not None:
            events.append(
                make_event(
                    "notice",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    **notice_fields,
                )
            )
        return events

    # Isolate subagent / sidechain turns from the main conversation stream,
    # while surfacing lightweight current_tool updates for child tool_use frames.
    if msg_type in ("stream_event", "assistant", "user") and _is_sidechain_or_subagent_record(msg):
        return _translate_child_tool_activity(
            msg, provider=provider, sid=sid, seq_fn=_seq, state=state
        )

    if msg_type == "stream_event":
        inner = msg.get("event") if isinstance(msg.get("event"), dict) else msg
        inner_type = str(inner.get("type") or "")
        if inner_type == "content_block_delta":
            delta = inner.get("delta") if isinstance(inner.get("delta"), dict) else {}
            delta_type = str(delta.get("type") or "")
            if delta_type == "text_delta":
                events.append(
                    make_event(
                        "assistant_delta",
                        session_id=sid,
                        seq=_seq(),
                        provider=provider,
                        text=str(delta.get("text") or ""),
                        delta=True,
                        index=inner.get("index"),
                    )
                )
            elif delta_type == "thinking_delta":
                events.append(
                    make_event(
                        "thinking",
                        session_id=sid,
                        seq=_seq(),
                        provider=provider,
                        text=str(delta.get("thinking") or delta.get("text") or ""),
                        delta=True,
                        index=inner.get("index"),
                    )
                )
        elif inner_type == "content_block_start":
            block = inner.get("content_block") if isinstance(inner.get("content_block"), dict) else {}
            if block.get("type") == "tool_use":
                tool_call_id = str(block.get("id") or "")
                tool_name = str(block.get("name") or "tool")
                if tool_name in _STRUCTURED_TOOLS:
                    return events
                tool_input = block.get("input")
                summary = _tool_summary(tool_name, tool_input) if isinstance(tool_input, dict) else ""
                events.append(
                    make_event(
                        "tool_start",
                        session_id=sid,
                        seq=_seq(),
                        provider=provider,
                        tool_id=tool_call_id,
                        tool_call_id=tool_call_id,
                        name=tool_name,
                        tool=tool_name,
                        summary=summary or None,
                        input=tool_input,
                        status="running",
                    )
                )
        return events

    if msg_type == "assistant":
        message = msg.get("message") if isinstance(msg.get("message"), dict) else {}
        message_id = str(message.get("id") or msg.get("uuid") or "")
        content = message.get("content")
        if isinstance(content, str) and content:
            events.append(
                make_event(
                    "assistant_message",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    text=content,
                    message_id=message_id or None,
                )
            )
        elif isinstance(content, list):
            for block in content:
                if not isinstance(block, dict):
                    continue
                btype = str(block.get("type") or "")
                if btype == "thinking":
                    text = str(block.get("thinking") or block.get("text") or "")
                    if text:
                        events.append(
                            make_event(
                                "thinking",
                                session_id=sid,
                                seq=_seq(),
                                provider=provider,
                                text=text,
                                delta=False,
                            )
                        )
                elif btype == "text":
                    text = str(block.get("text") or "")
                    if text:
                        events.append(
                            make_event(
                                "assistant_message",
                                session_id=sid,
                                seq=_seq(),
                                provider=provider,
                                text=text,
                                message_id=message_id or None,
                            )
                        )
                elif btype == "tool_use":
                    tool_call_id = str(block.get("id") or "")
                    tool_name = str(block.get("name") or "tool")
                    raw_input = block.get("input")
                    tool_input = raw_input if isinstance(raw_input, dict) else {}
                    if state is not None and tool_call_id:
                        state.tool_names[tool_call_id] = tool_name
                        if tool_input:
                            state.tool_inputs[tool_call_id] = tool_input

                    if tool_name == "SendMessage":
                        if state is not None and tool_call_id:
                            state.suppressed_tool_results.add(tool_call_id)
                        recipient = str(
                            tool_input.get("recipient")
                            or tool_input.get("to")
                            or tool_input.get("target")
                            or ""
                        ).strip()
                        msg_text = _extract_send_message_text(tool_input)
                        summary = str(tool_input.get("summary") or "").strip() or (
                            _one_line(msg_text, 160) if msg_text else ""
                        )
                        events.append(
                            make_event(
                                "agent_message",
                                session_id=sid,
                                seq=_seq(),
                                provider=provider,
                                tool_id=tool_call_id or None,
                                direction="outbound",
                                sender_kind="parent",
                                sender_label="主 Agent",
                                target=recipient or None,
                                summary=summary or None,
                                text=msg_text,
                            )
                        )
                        continue

                    if tool_name == "EnterPlanMode":
                        if state is not None and tool_call_id:
                            state.suppressed_tool_results.add(tool_call_id)
                        events.append(
                            make_event(
                                "notice",
                                session_id=sid,
                                seq=_seq(),
                                provider=provider,
                                kind="plan_mode",
                                label="已进入规划模式",
                                tone="info",
                            )
                        )
                        continue

                    if tool_name == "ExitPlanMode":
                        plan_text = str(
                            tool_input.get("plan")
                            or tool_input.get("planText")
                            or tool_input.get("content")
                            or ""
                        ).strip()
                        plan_path = str(
                            tool_input.get("planFilePath")
                            or tool_input.get("plan_path")
                            or tool_input.get("file_path")
                            or ""
                        ).strip()
                        title = str(tool_input.get("title") or "").strip() or "执行计划"
                        if state is not None and tool_call_id:
                            state.plan_reviews[tool_call_id] = {
                                "title": title,
                                "plan_path": plan_path or None,
                                "plan_text": plan_text or None,
                            }
                        events.append(
                            make_event(
                                "plan_review",
                                session_id=sid,
                                seq=_seq(),
                                provider=provider,
                                tool_id=tool_call_id or None,
                                title=title,
                                plan_path=plan_path or None,
                                plan_text=plan_text or None,
                                status="presented",
                            )
                        )
                        continue

                    if tool_name == "TaskStop":
                        if state is not None and tool_call_id:
                            state.suppressed_tool_results.add(tool_call_id)
                        target_id = str(
                            tool_input.get("task_id")
                            or tool_input.get("taskId")
                            or tool_input.get("shell_id")
                            or tool_input.get("id")
                            or ""
                        ).strip()
                        bg_meta = (
                            (state.bg_task_by_task_id.get(target_id) or state.bg_tasks.get(target_id))
                            if (state is not None and target_id)
                            else None
                        )
                        resolved_tid = target_id or (bg_meta["task_id"] if bg_meta else tool_call_id)
                        events.append(
                            make_event(
                                "background_task",
                                session_id=sid,
                                seq=_seq(),
                                provider=provider,
                                task_id=resolved_tid,
                                tool_id=(bg_meta.get("tool_id") if bg_meta else None) or tool_call_id or None,
                                kind=(bg_meta.get("kind") if bg_meta else None) or "shell",
                                label=(bg_meta.get("label") if bg_meta else None)
                                or _one_line(resolved_tid or "Background task", 120),
                                state="stopped",
                                command=bg_meta.get("command") if bg_meta else None,
                            )
                        )
                        continue

                    if tool_name in ("Agent", "Task"):
                        meta = _parse_agent_tool_use(tool_call_id, tool_input)
                        if state is not None and tool_call_id:
                            state.subagents[tool_call_id] = meta
                        events.append(
                            make_event(
                                "subagent_update",
                                session_id=sid,
                                seq=_seq(),
                                provider=provider,
                                agent_id=meta["agent_id"],
                                tool_id=tool_call_id or None,
                                label=meta["label"],
                                agent_type=meta["agent_type"],
                                model=meta["model"],
                                state="working",
                                description=meta["description"],
                            )
                        )
                        continue

                    if (tool_name == "Bash" and tool_input.get("run_in_background") is True) or tool_name == "Monitor":
                        meta = _parse_bg_tool_use(tool_name, tool_call_id, tool_input)
                        if state is not None and tool_call_id:
                            state.bg_tasks[tool_call_id] = meta
                        events.append(
                            make_event(
                                "background_task",
                                session_id=sid,
                                seq=_seq(),
                                provider=provider,
                                task_id=meta["task_id"],
                                tool_id=tool_call_id or None,
                                kind=meta["kind"],
                                label=meta["label"],
                                state="working",
                                command=meta["command"],
                            )
                        )
                        continue

                    if tool_name == "TodoWrite":
                        if state is not None and tool_call_id:
                            state.suppressed_tool_results.add(tool_call_id)
                        events.append(
                            make_event(
                                "task_list",
                                session_id=sid,
                                seq=_seq(),
                                provider=provider,
                                tasks=_normalize_todos(tool_input.get("todos")),
                            )
                        )
                        continue

                    if tool_name in ("TaskCreate", "TaskUpdate"):
                        if state is not None and tool_call_id:
                            state.suppressed_tool_results.add(tool_call_id)
                        if state is not None:
                            if tool_name == "TaskCreate":
                                state.task_seq += 1
                                tid = str(tool_input.get("id") or tool_input.get("taskId") or state.task_seq)
                                entry: dict[str, Any] = {
                                    "id": tid,
                                    "content": str(
                                        tool_input.get("subject")
                                        or tool_input.get("content")
                                        or tool_input.get("description")
                                        or f"Task #{tid}"
                                    ).strip(),
                                    "status": _normalize_todo_status(tool_input.get("status") or "pending"),
                                }
                                af = str(tool_input.get("activeForm") or tool_input.get("active_form") or "").strip()
                                if af:
                                    entry["active_form"] = af
                                state.tasks[tid] = entry
                            else:
                                tid = str(tool_input.get("taskId") or tool_input.get("id") or "").strip()
                                raw_st = str(tool_input.get("status") or "").strip().lower()
                                if tid:
                                    if raw_st == "deleted":
                                        state.tasks.pop(tid, None)
                                    else:
                                        entry = state.tasks.get(tid) or {
                                            "id": tid,
                                            "content": str(tool_input.get("subject") or tool_input.get("content") or f"Task #{tid}").strip(),
                                            "status": "pending",
                                        }
                                        new_c = str(tool_input.get("subject") or tool_input.get("content") or "").strip()
                                        if new_c:
                                            entry["content"] = new_c
                                        if raw_st:
                                            entry["status"] = _normalize_todo_status(raw_st)
                                        af = str(tool_input.get("activeForm") or tool_input.get("active_form") or "").strip()
                                        if af:
                                            entry["active_form"] = af
                                        state.tasks[tid] = entry
                            task_snapshot = [dict(v) for v in state.tasks.values()]
                        else:
                            tid = str(tool_input.get("taskId") or tool_input.get("id") or "1")
                            task_snapshot = [
                                {
                                    "id": tid,
                                    "content": str(tool_input.get("subject") or tool_input.get("content") or f"Task #{tid}").strip(),
                                    "status": _normalize_todo_status(tool_input.get("status") or "pending"),
                                }
                            ]
                        events.append(
                            make_event(
                                "task_list",
                                session_id=sid,
                                seq=_seq(),
                                provider=provider,
                                tasks=task_snapshot,
                            )
                        )
                        continue

                    if tool_name == "AskUserQuestion":
                        questions = _normalize_questions(tool_input.get("questions"))
                        if state is not None and tool_call_id:
                            state.questions[tool_call_id] = questions
                        events.append(
                            make_event(
                                "question",
                                session_id=sid,
                                seq=_seq(),
                                provider=provider,
                                tool_id=tool_call_id,
                                questions=questions,
                                answered=False,
                            )
                        )
                        continue

                    summary = _tool_summary(tool_name, tool_input) if isinstance(raw_input, dict) else ""
                    events.append(
                        make_event(
                            "tool_start",
                            session_id=sid,
                            seq=_seq(),
                            provider=provider,
                            tool_id=tool_call_id,
                            tool_call_id=tool_call_id,
                            name=tool_name,
                            tool=tool_name,
                            summary=summary or None,
                            input=raw_input,
                            status="running",
                        )
                    )
                    if tool_name.lower() in _FILE_WRITE_TOOLS and isinstance(raw_input, dict):
                        file_path = tool_input.get("file_path") or tool_input.get("path") or tool_input.get("notebook_path")
                        if file_path:
                            fpath = str(file_path)
                            action = "write" if tool_name.lower() in ("write", "create") else "edit"
                            fc_kind = "create" if action == "write" else "edit"
                            diff_str = ""
                            if tool_name.lower() == "edit" or (
                                "old_string" in tool_input or "new_string" in tool_input
                            ):
                                diff_str = _make_unified_diff(
                                    fpath,
                                    str(tool_input.get("old_string") or ""),
                                    str(tool_input.get("new_string") or ""),
                                )
                            elif tool_name.lower() == "multiedit" and isinstance(tool_input.get("edits"), list):
                                parts = [
                                    _make_unified_diff(
                                        fpath,
                                        str(ed.get("old_string") or ""),
                                        str(ed.get("new_string") or ""),
                                    )
                                    for ed in tool_input["edits"]
                                    if isinstance(ed, dict)
                                ]
                                diff_str = "\n".join(p for p in parts if p)
                            events.append(
                                make_event(
                                    "file_change",
                                    session_id=sid,
                                    seq=_seq(),
                                    provider=provider,
                                    path=fpath,
                                    tool=tool_name,
                                    tool_id=tool_call_id,
                                    tool_call_id=tool_call_id,
                                    kind=fc_kind,
                                    diff=diff_str,
                                    action=action,
                                )
                            )
        usage = message.get("usage")
        if isinstance(usage, dict) and usage:
            events.append(
                make_event(
                    "usage",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    **_usage_fields(usage),
                )
            )
        return events

    if msg_type == "user":
        message = msg.get("message") if isinstance(msg.get("message"), dict) else {}
        content = message.get("content")
        tool_use_result = msg.get("toolUseResult")
        if isinstance(content, str):
            if _has_teammate_message(content):
                return _translate_stream_teammate_messages(
                    content, provider=provider, sid=sid, seq_fn=_seq
                )
            if _is_task_notification_text(msg, content):
                return _translate_stream_task_notifications(
                    content, provider=provider, sid=sid, seq_fn=_seq, state=state
                )
            return events
        if isinstance(content, list):
            for block in content:
                if isinstance(block, str):
                    if _has_teammate_message(block):
                        events.extend(
                            _translate_stream_teammate_messages(
                                block, provider=provider, sid=sid, seq_fn=_seq
                            )
                        )
                    elif _is_task_notification_text(msg, block):
                        events.extend(
                            _translate_stream_task_notifications(
                                block, provider=provider, sid=sid, seq_fn=_seq, state=state
                            )
                        )
                    continue
                if not isinstance(block, dict):
                    continue
                btype = str(block.get("type") or "")
                if btype == "text":
                    raw_text = str(block.get("text") or "")
                    if _has_teammate_message(raw_text):
                        events.extend(
                            _translate_stream_teammate_messages(
                                raw_text, provider=provider, sid=sid, seq_fn=_seq
                            )
                        )
                    elif _is_task_notification_text(msg, raw_text):
                        events.extend(
                            _translate_stream_task_notifications(
                                raw_text, provider=provider, sid=sid, seq_fn=_seq, state=state
                            )
                        )
                    continue
                if btype == "tool_result":
                    tool_use_id = str(block.get("tool_use_id") or "")
                    tool_name = state.tool_names.get(tool_use_id, "") if state is not None else ""
                    output = _extract_tool_result_text(block.get("content"))
                    output_str = output if isinstance(output, str) else str(output)
                    is_error = bool(block.get("is_error", False))

                    if state is not None and tool_use_id in state.subagents:
                        meta = state.subagents[tool_use_id]
                        parsed_aid = _extract_agent_id(output_str, tool_use_result)
                        if parsed_aid:
                            meta["agent_id"] = parsed_aid
                            state.subagent_by_agent_id[parsed_aid] = meta
                        is_async = (not is_error) and _is_async_agent_spawn_result(output_str, tool_use_result)
                        events.append(
                            make_event(
                                "subagent_update",
                                session_id=sid,
                                seq=_seq(),
                                provider=provider,
                                agent_id=parsed_aid or meta["agent_id"] or tool_use_id,
                                tool_id=tool_use_id,
                                label=meta["label"],
                                agent_type=meta.get("agent_type"),
                                model=meta.get("model"),
                                state="working" if is_async else ("failed" if is_error else "completed"),
                                description=meta.get("description"),
                                result=None if is_async else _cap_text(output_str, _MAX_EVENT_TEXT_CHARS),
                                has_transcript=bool(parsed_aid) if is_async else (True if parsed_aid else None),
                            )
                        )
                        continue

                    if state is not None and tool_use_id in state.bg_tasks:
                        meta = state.bg_tasks[tool_use_id]
                        parsed_tid = _extract_bg_task_id(output_str, tool_use_result)
                        out_file = _extract_bg_output_file(output_str, tool_use_result)
                        if parsed_tid:
                            meta["task_id"] = parsed_tid
                            state.bg_task_by_task_id[parsed_tid] = meta
                        still_bg = (not is_error) and (
                            bool(parsed_tid) or "running in background" in output_str.lower()
                        )
                        events.append(
                            make_event(
                                "background_task",
                                session_id=sid,
                                seq=_seq(),
                                provider=provider,
                                task_id=parsed_tid or meta["task_id"] or tool_use_id,
                                tool_id=tool_use_id,
                                kind=meta["kind"],
                                label=meta["label"],
                                state="working" if still_bg else ("failed" if is_error else "completed"),
                                command=meta.get("command"),
                                output=None if still_bg else _cap_text(output_str, _MAX_EVENT_TEXT_CHARS),
                                output_file=out_file or None,
                            )
                        )
                        continue

                    if (not is_error) and _is_auto_backgrounded_bash(tool_name, output_str, tool_use_result):
                        prev_input = (state.tool_inputs.get(tool_use_id) or {}) if state is not None else {}
                        meta = _parse_bg_tool_use("Bash", tool_use_id, prev_input)
                        parsed_tid = _extract_bg_task_id(output_str, tool_use_result)
                        out_file = _extract_bg_output_file(output_str, tool_use_result)
                        resolved_tid = parsed_tid or tool_use_id
                        meta["task_id"] = resolved_tid
                        if state is not None:
                            if tool_use_id:
                                state.bg_tasks[tool_use_id] = meta
                            if resolved_tid:
                                state.bg_task_by_task_id[resolved_tid] = meta
                        events.append(
                            make_event(
                                "background_task",
                                session_id=sid,
                                seq=_seq(),
                                provider=provider,
                                task_id=resolved_tid,
                                tool_id=tool_use_id or None,
                                kind="shell",
                                label=meta["label"],
                                state="working",
                                command=meta.get("command"),
                                output_file=out_file or None,
                            )
                        )
                        continue

                    if state is not None and tool_use_id in state.questions:
                        events.append(
                            make_event(
                                "question",
                                session_id=sid,
                                seq=_seq(),
                                provider=provider,
                                tool_id=tool_use_id,
                                questions=state.questions[tool_use_id],
                                answered=True,
                                answer_text=output_str,
                            )
                        )
                        continue

                    if state is not None and tool_use_id in state.plan_reviews:
                        meta = state.plan_reviews[tool_use_id]
                        events.append(
                            make_event(
                                "plan_review",
                                session_id=sid,
                                seq=_seq(),
                                provider=provider,
                                tool_id=tool_use_id,
                                title=meta.get("title") or "执行计划",
                                plan_path=meta.get("plan_path"),
                                plan_text=meta.get("plan_text"),
                                status="rejected" if is_error else "approved",
                                feedback=output_str.strip() if output_str.strip() else None,
                            )
                        )
                        continue

                    if state is not None and tool_use_id in state.suppressed_tool_results and not is_error:
                        continue

                    if isinstance(tool_use_result, dict):
                        hunks = _normalize_patch_hunks(tool_use_result.get("structuredPatch"))
                        if hunks:
                            prev_input = (state.tool_inputs.get(tool_use_id) or {}) if state is not None else {}
                            fpath = str(
                                tool_use_result.get("filePath")
                                or tool_use_result.get("file_path")
                                or prev_input.get("file_path")
                                or prev_input.get("path")
                                or ""
                            )
                            action = "write" if tool_name == "Write" else "edit"
                            events.append(
                                make_event(
                                    "file_change",
                                    session_id=sid,
                                    seq=_seq(),
                                    provider=provider,
                                    path=fpath,
                                    action=action,
                                    kind="create" if action == "write" else "edit",
                                    tool=tool_name or None,
                                    tool_id=tool_use_id,
                                    tool_call_id=tool_use_id,
                                    diff=_format_unified_diff_from_hunks(fpath, hunks),
                                    hunks=hunks,
                                )
                            )
                        bash_diff = tool_use_result.get("bashEditDiff")
                        if bash_diff:
                            for diff_item in _extract_bash_edit_diffs(bash_diff):
                                events.append(
                                    make_event(
                                        "file_change",
                                        session_id=sid,
                                        seq=_seq(),
                                        provider=provider,
                                        tool_id=tool_use_id,
                                        tool_call_id=tool_use_id,
                                        kind="edit",
                                        **diff_item,
                                    )
                                )

                    events.append(
                        make_event(
                            "tool_result",
                            session_id=sid,
                            seq=_seq(),
                            provider=provider,
                            tool_id=tool_use_id,
                            tool_call_id=tool_use_id,
                            output=output,
                            is_error=is_error,
                            status="failed" if is_error else "completed",
                        )
                    )
        return events

    if msg_type == "result":
        usage = msg.get("usage") if isinstance(msg.get("usage"), dict) else {}
        cost_usd = msg.get("total_cost_usd", msg.get("cost_usd"))
        if usage or cost_usd is not None:
            events.append(
                make_event(
                    "usage",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    **_usage_fields(usage, cost_usd=cost_usd),
                )
            )
        is_error = bool(msg.get("is_error", False))
        if is_error:
            events.append(
                make_event(
                    "error",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    message=str(msg.get("result") or msg.get("error") or msg.get("subtype") or "turn failed"),
                    subtype=msg.get("subtype"),
                    is_error=True,
                )
            )
        else:
            events.append(
                make_event(
                    "turn_end",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    stop_reason=str(msg.get("subtype") or "success"),
                    result=msg.get("result"),
                    duration_ms=msg.get("duration_ms"),
                    num_turns=msg.get("num_turns"),
                    cost_usd=cost_usd,
                )
            )
        return events

    if msg_type == "control_request":
        request_id = str(msg.get("request_id") or "")
        req = msg.get("request") if isinstance(msg.get("request"), dict) else {}
        tool_name = str(req.get("tool_name") or req.get("tool") or req.get("subtype") or "tool")
        tool_input = req.get("input") if "input" in req else req.get("tool_input")
        tool_use_id = str(req.get("tool_use_id") or req.get("toolUseId") or request_id)
        if tool_name == "ExitPlanMode":
            ti = tool_input if isinstance(tool_input, dict) else {}
            plan_text = str(
                ti.get("plan") or ti.get("planText") or ti.get("content") or ""
            ).strip()
            plan_path = str(
                ti.get("planFilePath") or ti.get("plan_path") or ti.get("file_path") or ""
            ).strip()
            title = str(ti.get("title") or "").strip() or "执行计划"
            events.append(
                make_event(
                    "plan_review",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    request_id=request_id,
                    tool_id=tool_use_id or None,
                    title=title,
                    plan_path=plan_path or None,
                    plan_text=plan_text or None,
                    status="pending",
                    options=[
                        {"id": "accept", "label": "Approve", "optionId": "accept", "name": "Approve", "kind": "allow_once"},
                        {"id": "decline", "label": "Revise", "optionId": "decline", "name": "Revise", "kind": "reject_once"},
                    ],
                )
            )
            return events
        if tool_name == "AskUserQuestion":
            ti = tool_input if isinstance(tool_input, dict) else {}
            questions = _normalize_questions(ti.get("questions"))
            events.append(
                make_event(
                    "question",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    request_id=request_id,
                    tool_id=tool_use_id or None,
                    questions=questions,
                    answered=False,
                )
            )
            return events
        description = ""
        if isinstance(tool_input, dict):
            description = _tool_summary(tool_name, tool_input)
            if not description and tool_input:
                try:
                    description = _one_line(json.dumps(tool_input, ensure_ascii=False), 240)
                except (TypeError, ValueError):
                    description = ""
        elif isinstance(tool_input, str) and tool_input.strip():
            description = _one_line(tool_input, 240)
        if not description:
            description = _one_line(str(req.get("description") or req.get("subtype") or tool_name), 240)
        options = [
            {"id": "allow", "label": "Allow", "optionId": "allow", "name": "Allow", "kind": "allow_once"},
            {"id": "deny", "label": "Deny", "optionId": "deny", "name": "Deny", "kind": "reject_once"},
        ]
        perm_suggestions = req.get("permission_suggestions") or req.get("permissionSuggestions")
        events.append(
            make_event(
                "permission_request",
                session_id=sid,
                seq=_seq(),
                provider=provider,
                request_id=request_id,
                tool_name=tool_name,
                tool=tool_name,
                description=description,
                input=tool_input,
                subtype=req.get("subtype"),
                options=options,
                permission_suggestions=perm_suggestions if isinstance(perm_suggestions, list) else None,
            )
        )
        return events

    return events


class ClaudeStreamSession:
    """Structured runtime driving Claude Code via stdin/stdout ``stream-json``."""

    def __init__(
        self,
        cwd: str,
        *,
        binary: str = "claude",
        command: list[str] | None = None,
        resume_id: str = "",
        fork_session: bool = False,
        fork: bool = False,
        permission_mode: str = "",
        runtime_mode: str = "",
        interaction_mode: str = "default",
        model: str = "",
        effort: str = "",
        service_tier: str = "",
        additional_dirs: list[str] | None = None,
        extra_args: list[str] | None = None,
        permission_prompt_tool: str | None = None,
        include_partial_messages: bool = True,
        env: dict[str, str] | None = None,
        provider: str = "claude",
        on_event: Callable[[dict[str, Any]], None] | None = None,
        on_stderr: Callable[[str], None] | None = None,
    ) -> None:
        self.cwd = cwd
        self.binary = binary
        self.resume_id = resume_id
        self.fork_session = bool(fork_session or fork)
        eff_interaction = (interaction_mode or "default").strip().lower()
        if eff_interaction not in ("default", "plan"):
            eff_interaction = "default"
        raw_mode = (runtime_mode or permission_mode or "").strip()
        if raw_mode and not runtime_mode:
            inferred_rt, inferred_inter = claude_mode_to_canonical(raw_mode)
            self.runtime_mode = inferred_rt
            if interaction_mode == "default" and inferred_inter == "plan":
                eff_interaction = "plan"
        else:
            self.runtime_mode = runtime_mode or "approval-required"
        self.interaction_mode = eff_interaction
        self.permission_mode = map_claude_permission_mode(raw_mode or self.runtime_mode, self.interaction_mode) if (raw_mode or self.interaction_mode == "plan") else ""
        self.model = (model or "").strip()
        self.effort = (effort or "").strip()
        self.service_tier = (service_tier or "").strip()
        self.additional_dirs = [str(d) for d in (additional_dirs or []) if str(d)]
        self.extra_args = [str(a) for a in (extra_args or []) if str(a)]
        self.include_partial_messages = include_partial_messages
        self.env = dict(env) if env is not None else None
        self.provider = provider
        self._on_event = on_event
        self._on_stderr = on_stderr

        if command is not None:
            self.command = list(command)
        else:
            cmd = [
                binary,
                "-p",
                "--verbose",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
            ]
            if include_partial_messages:
                cmd.append("--include-partial-messages")
            if self.permission_mode != "bypassPermissions" and permission_prompt_tool != "":
                cmd.extend(["--permission-prompt-tool", permission_prompt_tool or "stdio"])
            if self.permission_mode:
                cmd.extend(["--permission-mode", self.permission_mode])
            if self.model:
                cmd.extend(["--model", self.model])
            if self.effort:
                cmd.extend(["--effort", self.effort])
            for add_dir in self.additional_dirs:
                cmd.extend(["--add-dir", add_dir])
            if resume_id:
                cmd.extend(["--resume", resume_id])
                if self.fork_session:
                    cmd.append("--fork-session")
            if self.extra_args:
                cmd.extend(self.extra_args)
            self.command = cmd

        self._proc: subprocess.Popen[str] | None = None
        self._write_lock = threading.Lock()
        self._state_lock = threading.Lock()
        self._seq = 0
        self._ctrl_seq = 0
        self._closed = False
        self._busy = False
        self._turn_done = threading.Event()
        self._turn_done.set()
        self._last_result: dict[str, Any] | None = None

        self.provider_session_id: str = resume_id or ""
        self.tools: list[str] = []
        self.context_pct: int | None = None
        self._context_window: int = _DEFAULT_CLAUDE_CONTEXT_WINDOW
        self._pending_permissions: dict[str, dict[str, Any]] = {}
        self._stderr_lines: collections.deque[str] = collections.deque(maxlen=200)
        self._translator_state = _ClaudeStreamState()

        self._stdout_thread: threading.Thread | None = None
        self._stderr_thread: threading.Thread | None = None

    @property
    def alive(self) -> bool:
        proc = self._proc
        return proc is not None and proc.poll() is None and not self._closed

    @property
    def busy(self) -> bool:
        return self._busy

    @property
    def pid(self) -> int | None:
        return self._proc.pid if self._proc is not None else None

    @property
    def capabilities(self) -> dict[str, Any]:
        return {
            "streaming": True,
            "resume": True,
            "fork": True,
            "permissions": True,
            "model": self.model,
            "effort": self.effort,
            "runtime_mode": self.runtime_mode,
            "interaction_mode": self.interaction_mode,
            "service_tier": self.service_tier,
            "tools": list(self.tools),
        }

    @property
    def stderr_tail(self) -> list[str]:
        return list(self._stderr_lines)

    def _next_seq(self) -> int:
        with self._state_lock:
            self._seq += 1
            return self._seq

    def _emit_event(self, ev: dict[str, Any]) -> None:
        cb = self._on_event
        if cb is not None:
            try:
                cb(ev)
            except Exception:
                pass

    def _emit_status(self, state: str, detail: str = "") -> None:
        self._emit_event(
            make_event(
                "status",
                session_id=self.provider_session_id,
                seq=self._next_seq(),
                provider=self.provider,
                state=state,
                detail=detail or None,
                model=self.model or None,
                effort=self.effort or None,
                service_tier=self.service_tier or None,
                runtime_mode=self.runtime_mode or None,
                interaction_mode=self.interaction_mode or None,
                permission_mode=self.permission_mode or None,
                context_pct=self.context_pct,
            )
        )

    def start(self) -> "ClaudeStreamSession":
        """Spawn the Claude Code stream-json child process and start reader threads."""
        with self._state_lock:
            if self._proc is not None:
                return self
            if self._closed:
                raise ClaudeStreamError("cannot start a closed ClaudeStreamSession")
            proc_env = os.environ.copy()
            for _k in ("TMUX", "TMUX_PANE", "KORE_SESSION", "CLAUDECODE"):
                proc_env.pop(_k, None)
            if not proc_env.get("http_proxy") and proc_env.get("KORE_ORIG_HTTP_PROXY"):
                proc_env["http_proxy"] = proc_env["KORE_ORIG_HTTP_PROXY"]
                proc_env["HTTP_PROXY"] = proc_env["KORE_ORIG_HTTP_PROXY"]
            if not proc_env.get("https_proxy") and proc_env.get("KORE_ORIG_HTTPS_PROXY"):
                proc_env["https_proxy"] = proc_env["KORE_ORIG_HTTPS_PROXY"]
                proc_env["HTTPS_PROXY"] = proc_env["KORE_ORIG_HTTPS_PROXY"]
            if self.env:
                proc_env.update(self.env)
            self._proc = subprocess.Popen(
                self.command,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                cwd=self.cwd,
                env=proc_env,
                text=True,
                encoding="utf-8",
                errors="replace",
                bufsize=1,
                start_new_session=True,
            )
            self._stdout_thread = threading.Thread(
                target=self._stdout_loop,
                name=f"claude-stdout-{self._proc.pid}",
                daemon=True,
            )
            self._stderr_thread = threading.Thread(
                target=self._stderr_loop,
                name=f"claude-stderr-{self._proc.pid}",
                daemon=True,
            )
            self._stdout_thread.start()
            self._stderr_thread.start()
        return self

    def _write_json(self, payload: dict[str, Any]) -> None:
        proc = self._proc
        if proc is None or proc.stdin is None or self._closed:
            raise ClaudeStreamError("Claude stream transport is not open")
        line = json.dumps(payload, separators=(",", ":"), ensure_ascii=False) + "\n"
        with self._write_lock:
            try:
                proc.stdin.write(line)
                proc.stdin.flush()
            except (BrokenPipeError, OSError, ValueError) as exc:
                raise ClaudeStreamError(f"failed writing to Claude stdin: {exc}") from exc

    def _send_control_request(self, subtype: str, payload: dict[str, Any] | None = None) -> str:
        """Send a bidirectional client->stdin ``control_request`` frame."""
        with self._state_lock:
            self._ctrl_seq += 1
            req_id = f"ctrl-{self._ctrl_seq}"
        req: dict[str, Any] = {"subtype": subtype}
        if isinstance(payload, dict):
            req.update(payload)
        self._write_json(
            {
                "type": "control_request",
                "request_id": req_id,
                "request": req,
            }
        )
        return req_id

    def set_permission_mode(self, mode: str) -> dict[str, Any]:
        """Switch Claude CLI permission mode live via ``control_request``."""
        raw = (mode or "").strip()
        rt_mode, inter_mode = claude_mode_to_canonical(raw)
        mapped = map_claude_permission_mode(raw) or "default"
        with self._state_lock:
            self.runtime_mode = rt_mode
            self.interaction_mode = inter_mode
            self.permission_mode = mapped
        sent = False
        if self.alive:
            try:
                self._send_control_request("set_permission_mode", {"mode": mapped})
                sent = True
            except ClaudeStreamError:
                sent = False
        self._emit_status("busy" if self._busy else "idle", f"mode: {mapped}")
        return {
            "ok": True,
            "runtime_mode": self.runtime_mode,
            "interaction_mode": self.interaction_mode,
            "permission_mode": mapped,
            "applied": sent,
        }

    def set_mode(self, runtime_mode: str = "", interaction_mode: str = "") -> dict[str, Any]:
        """Update canonical runtime_mode and/or interaction_mode live."""
        with self._state_lock:
            if runtime_mode:
                self.runtime_mode = runtime_mode.strip()
            if interaction_mode:
                inter = interaction_mode.strip().lower()
                if inter in ("default", "plan"):
                    self.interaction_mode = inter
            mapped = map_claude_permission_mode(self.runtime_mode, self.interaction_mode) or "default"
            self.permission_mode = mapped
        sent = False
        if self.alive:
            try:
                self._send_control_request("set_permission_mode", {"mode": mapped})
                sent = True
            except ClaudeStreamError:
                sent = False
        self._emit_status("busy" if self._busy else "idle", f"mode: {mapped}")
        return {
            "ok": True,
            "runtime_mode": self.runtime_mode,
            "interaction_mode": self.interaction_mode,
            "permission_mode": mapped,
            "applied": sent,
        }

    def set_model(
        self,
        model: str = "",
        *,
        effort: str = "",
        service_tier: str = "",
    ) -> dict[str, Any]:
        """Update model/effort/service_tier live (sending ``set_model`` control request when model changes)."""
        clean_model = (model or "").strip()
        clean_effort = (effort or "").strip()
        clean_tier = (service_tier or "").strip()
        with self._state_lock:
            if clean_model:
                self.model = clean_model
            if clean_effort:
                self.effort = clean_effort
            if clean_tier:
                self.service_tier = clean_tier
        sent = False
        if clean_model and self.alive:
            try:
                self._send_control_request("set_model", {"model": clean_model})
                sent = True
            except ClaudeStreamError:
                sent = False
        self._emit_status("busy" if self._busy else "idle", f"model: {self.model or 'default'}")
        return {
            "ok": True,
            "model": self.model,
            "effort": self.effort,
            "service_tier": self.service_tier,
            "applied": sent,
        }

    def list_models(self) -> list[dict[str, Any]]:
        """Return available Claude models."""
        seen: set[str] = set()
        models: list[dict[str, Any]] = []
        for mid in (*CLAUDE_DEFAULT_MODELS, self.model):
            if mid and mid not in seen:
                seen.add(mid)
                models.append({"id": mid, "label": mid, "provider": self.provider})
        return models

    def send_prompt(
        self,
        text: str,
        *,
        attachments: list[dict[str, Any]] | None = None,
        model: str | None = None,
        effort: str | None = None,
        runtime_mode: str | None = None,
        interaction_mode: str | None = None,
        service_tier: str | None = None,
        wait: bool = False,
        timeout: float = 600.0,
    ) -> dict[str, Any]:
        """Write a user turn frame to stdin (optionally waiting for the ``result`` frame)."""
        if self._proc is None:
            self.start()
        if not self.alive:
            raise ClaudeStreamError("Claude process is not running")

        if (runtime_mode and runtime_mode != self.runtime_mode) or (
            interaction_mode and interaction_mode != self.interaction_mode
        ):
            self.set_mode(runtime_mode=runtime_mode or "", interaction_mode=interaction_mode or "")
        if (model and model != self.model) or (effort and effort != self.effort) or (
            service_tier and service_tier != self.service_tier
        ):
            self.set_model(model=model or "", effort=effort or "", service_tier=service_tier or "")

        content = _build_claude_user_content(text, attachments)

        with self._state_lock:
            self._busy = True
            self._last_result = None
            self._turn_done.clear()

        self._write_json(
            {
                "type": "user",
                "message": {"role": "user", "content": content},
            }
        )

        if not wait:
            return {"ok": True, "busy": True}

        finished = self._turn_done.wait(timeout=timeout)
        if not finished:
            raise ClaudeStreamError(f"Claude turn timed out after {timeout}s")
        return dict(self._last_result or {"ok": True})

    send = send_prompt

    def compact(self, instructions: str = "", *, wait: bool = False, timeout: float = 600.0) -> dict[str, Any]:
        """Trigger context compaction via ``/compact`` turn."""
        extra = (instructions or "").strip()
        cmd = f"/compact {extra}" if extra else "/compact"
        res = self.send_prompt(cmd, wait=wait, timeout=timeout)
        return {"ok": True, "command": cmd, **res}

    def steer(
        self,
        text: str,
        *,
        interrupt: bool = False,
        attachments: list[dict[str, Any]] | None = None,
        wait: bool = False,
        timeout: float = 600.0,
    ) -> dict[str, Any]:
        """Interrupt active turn (if busy or requested) and send a steering turn."""
        interrupted = False
        if self._busy or interrupt:
            interrupted = self.cancel(force=False)
        res = self.send_prompt(text, attachments=attachments, wait=wait, timeout=timeout)
        return {"ok": True, "mode": "interrupt_and_send", "interrupted": interrupted, **res}

    def wait_turn(self, timeout: float = 60.0) -> bool:
        """Wait until the current turn finishes (or returns True immediately if idle)."""
        return self._turn_done.wait(timeout=timeout)

    def pending_permissions(self) -> list[dict[str, Any]]:
        with self._state_lock:
            return [dict(v) for v in self._pending_permissions.values()]

    def respond_permission(
        self,
        request_id: str,
        decision: str = "",
        *,
        option_id: str = "",
        message: str = "",
        feedback: str = "",
        answers: dict[str, Any] | None = None,
        interrupt: bool = False,
    ) -> bool:
        """Send a ``control_response`` answering a pending ``control_request``."""
        with self._state_lock:
            pending = self._pending_permissions.pop(request_id, None)
        if pending is None:
            return False

        eff_feedback = (feedback or message or "").strip()
        raw_choice = (option_id or decision or "").strip()
        choice = raw_choice.lower().replace("-", "_")
        tool_name = str(pending.get("tool_name") or pending.get("tool") or "")
        orig_input = pending.get("input") if isinstance(pending.get("input"), dict) else {}

        allow_tokens = {
            "accept",
            "acceptforsession",
            "accept_for_session",
            "acceptalways",
            "accept_always",
            "allow",
            "allow_once",
            "allow_always",
            "approve",
            "approved",
            "yes",
            "ok",
        }
        deny_tokens = {
            "decline",
            "cancel",
            "cancelled",
            "canceled",
            "deny",
            "denied",
            "reject",
            "reject_once",
            "reject_always",
            "no",
        }
        always_tokens = {
            "acceptforsession",
            "accept_for_session",
            "acceptalways",
            "accept_always",
            "allow_always",
        }

        if tool_name == "AskUserQuestion" and isinstance(answers, dict) and answers and choice not in deny_tokens:
            allow = True
        else:
            allow = choice in allow_tokens

        if allow:
            updated_input = dict(orig_input)
            if tool_name == "AskUserQuestion" and isinstance(answers, dict):
                updated_input["answers"] = dict(answers)
            elif tool_name == "ExitPlanMode" and eff_feedback:
                updated_input["feedback"] = eff_feedback
            inner_resp: dict[str, Any] = {
                "behavior": "allow",
                "updatedInput": updated_input,
            }
            if choice in always_tokens and pending.get("permission_suggestions"):
                inner_resp["updatedPermissions"] = pending["permission_suggestions"]
        else:
            inner_resp = {
                "behavior": "deny",
                "message": eff_feedback or "Denied by user",
            }
            if interrupt or choice in ("cancel", "cancelled", "canceled"):
                inner_resp["interrupt"] = True

        self._write_json(
            {
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": request_id,
                    "response": inner_resp,
                },
            }
        )
        return True

    def cancel(self, *, force: bool = False) -> bool:
        """Interrupt the current turn via ``control_request(interrupt)``, falling back to SIGINT/SIGKILL."""
        proc = self._proc
        sent = False
        if proc is not None and proc.poll() is None:
            if not force:
                try:
                    self._send_control_request("interrupt")
                    sent = True
                except ClaudeStreamError:
                    sent = False
            if force or not sent:
                sig = signal.SIGKILL if force else signal.SIGINT
                try:
                    proc.send_signal(sig)
                    sent = True
                except (ProcessLookupError, OSError):
                    pass
        with self._state_lock:
            self._busy = False
            self._pending_permissions.clear()
            self._turn_done.set()
        self._emit_status("idle", "cancelled")
        return sent

    def _stderr_loop(self) -> None:
        proc = self._proc
        if proc is None or proc.stderr is None:
            return
        try:
            for raw in proc.stderr:
                line = raw.rstrip("\r\n")
                self._stderr_lines.append(line)
                if self._on_stderr is not None:
                    try:
                        self._on_stderr(line)
                    except Exception:
                        pass
        except Exception:
            pass

    def _stdout_loop(self) -> None:
        proc = self._proc
        if proc is None or proc.stdout is None:
            return
        try:
            for raw in proc.stdout:
                line = raw.strip()
                if not line:
                    continue
                try:
                    msg = json.loads(line)
                except json.JSONDecodeError:
                    self._stderr_lines.append(f"[non-json stdout] {line[:200]}")
                    continue
                if not isinstance(msg, dict):
                    continue
                self._handle_frame(msg)
        except Exception:
            pass
        finally:
            with self._state_lock:
                self._busy = False
                self._pending_permissions.clear()
                self._turn_done.set()

    def _update_context_from_usage(self, msg: dict[str, Any], usage: dict[str, Any] | None) -> None:
        model_usage = msg.get("modelUsage") if isinstance(msg.get("modelUsage"), dict) else None
        if model_usage:
            for mu in model_usage.values():
                if isinstance(mu, dict):
                    cw = mu.get("contextWindow") or mu.get("context_window")
                    if isinstance(cw, int) and cw > 0:
                        self._context_window = cw
                        break
        if isinstance(usage, dict) and usage:
            pct = _compute_claude_context_pct(usage, self._context_window)
            if pct is not None:
                self.context_pct = pct

    def _handle_frame(self, msg: dict[str, Any]) -> None:
        msg_type = str(msg.get("type") or "")
        if isinstance(msg.get("session_id"), str) and msg["session_id"]:
            self.provider_session_id = msg["session_id"]

        if msg_type == "system" and msg.get("subtype") == "init":
            if isinstance(msg.get("model"), str) and msg["model"]:
                self.model = msg["model"]
            if isinstance(msg.get("tools"), list):
                self.tools = [str(t) for t in msg["tools"]]
            if isinstance(msg.get("permissionMode"), str) and msg["permissionMode"]:
                self.permission_mode = msg["permissionMode"]
                rt, inter = claude_mode_to_canonical(msg["permissionMode"])
                self.runtime_mode = rt
                self.interaction_mode = inter

        if msg_type == "assistant":
            message = msg.get("message") if isinstance(msg.get("message"), dict) else {}
            if isinstance(message.get("usage"), dict):
                self._update_context_from_usage(msg, message["usage"])

        if msg_type == "result":
            if isinstance(msg.get("usage"), dict):
                self._update_context_from_usage(msg, msg["usage"])

        if msg_type == "control_request":
            req_id = str(msg.get("request_id") or "")
            req = msg.get("request") if isinstance(msg.get("request"), dict) else {}
            tool_name = str(req.get("tool_name") or req.get("tool") or "")
            if req_id:
                with self._state_lock:
                    self._pending_permissions[req_id] = {
                        "request_id": req_id,
                        "tool": tool_name,
                        "tool_name": tool_name,
                        "input": req.get("input") if "input" in req else req.get("tool_input"),
                        "subtype": req.get("subtype"),
                        "permission_suggestions": req.get("permission_suggestions")
                        or req.get("permissionSuggestions"),
                    }

        events = translate_claude_message(
            msg,
            provider=self.provider,
            session_id=self.provider_session_id,
            seq_fn=self._next_seq,
            state=self._translator_state,
        )
        for ev in events:
            if ev.get("type") == "status":
                ev.setdefault("model", self.model or None)
                ev.setdefault("effort", self.effort or None)
                ev.setdefault("runtime_mode", self.runtime_mode or None)
                ev.setdefault("interaction_mode", self.interaction_mode or None)
                if self.context_pct is not None and ev.get("context_pct") is None:
                    ev["context_pct"] = self.context_pct
            elif ev.get("type") == "usage" and self.context_pct is not None and ev.get("context_pct") is None:
                ev["context_pct"] = self.context_pct
            self._emit_event(ev)

        if msg_type == "result":
            with self._state_lock:
                self._busy = False
                self._last_result = dict(msg)
                self._turn_done.set()

    def close(self) -> None:
        """Terminate the Claude child process cleanly."""
        with self._state_lock:
            if self._closed:
                return
            self._closed = True
            proc = self._proc
            self._busy = False
            self._pending_permissions.clear()
            self._turn_done.set()

        if proc is None:
            return

        try:
            if proc.stdin is not None:
                proc.stdin.close()
        except Exception:
            pass

        if proc.poll() is None:
            try:
                pgid = os.getpgid(proc.pid)
                os.killpg(pgid, signal.SIGTERM)
            except (ProcessLookupError, PermissionError, OSError):
                try:
                    proc.terminate()
                except Exception:
                    pass
            try:
                proc.wait(timeout=2.0)
            except subprocess.TimeoutExpired:
                try:
                    pgid = os.getpgid(proc.pid)
                    os.killpg(pgid, signal.SIGKILL)
                except (ProcessLookupError, PermissionError, OSError):
                    try:
                        proc.kill()
                    except Exception:
                        pass
                try:
                    proc.wait(timeout=2.0)
                except subprocess.TimeoutExpired:
                    pass

        for stream in (proc.stdout, proc.stderr):
            try:
                if stream is not None:
                    stream.close()
            except Exception:
                pass
