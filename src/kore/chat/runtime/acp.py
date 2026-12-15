"""Pure-stdlib JSON-RPC 2.0 over stdio client for ACP v1 (e.g. ``agy acp --stdio``).

Handles:
- Capability negotiation (``initialize``)
- Session lifecycle (``session/new``, ``session/load``, ``session/resume``,
  ``session/fork``, ``session/list``, ``session/prompt``, ``session/cancel``,
  ``session/close``)
- Bidirectional permission prompts (server->client ``session/request_permission``
  bridged via a ``threading.Event`` to ``respond_permission``)
- Translation of ``session/update`` notifications into normalized Kore
  ``ChatEvent`` v1 dicts.
"""
from __future__ import annotations

import collections
import dataclasses
import difflib
import json
import os
import re
import shutil
import signal
import subprocess
import threading
import time
from typing import Any, Callable

from ..events import make_event
from ..providers.agy import _normalize_agy_tool_input
from ..providers.claude import _MAX_EVENT_TEXT_CHARS, _cap_text, _normalize_questions

_QUOTA_ERROR_RE = re.compile(
    r"(?:RESOURCE_EXHAUSTED|quota|rate[_\s-]?limit|too many requests|code\s*429|\b429\b|usage[_\s-]?limit|credit balance|overloaded)",
    flags=re.IGNORECASE,
)
_RETRY_AFTER_RE = re.compile(
    r"(?:retry[_\s-]*after|try again in|wait)\s*:?\s*(\d+(?:\.\d+)?)\s*(s|sec|secs|seconds|m|min|mins|minutes)?\b",
    flags=re.IGNORECASE,
)
_RESET_AT_RE = re.compile(
    r"(?:resets?\s+at|reset_at)\s*:?\s*([0-9T:.\-+Z ]{8,32})",
    flags=re.IGNORECASE,
)


class AcpError(RuntimeError):
    """Base error raised by the ACP JSON-RPC client."""

    def __init__(self, message: str, *, code: int | None = None, data: Any = None) -> None:
        super().__init__(message)
        self.code = code
        self.data = data


class AcpTimeoutError(AcpError):
    """Raised when an ACP JSON-RPC call exceeds its timeout."""


class AcpClosedError(AcpError):
    """Raised when the ACP transport closes while a request is in flight."""


@dataclasses.dataclass
class _PendingRpc:
    event: threading.Event
    result: Any = None
    error: dict[str, Any] | None = None
    closed: bool = False


@dataclasses.dataclass
class _PendingPermission:
    request_id: str
    rpc_id: Any
    session_id: str
    tool_call: dict[str, Any]
    options: list[dict[str, Any]]
    event: threading.Event
    outcome: dict[str, Any] | None = None


def _extract_text(content: Any) -> str:
    """Extract displayable text from ACP content blocks or strings."""
    if content is None:
        return ""
    if isinstance(content, str):
        return content
    if isinstance(content, dict):
        if isinstance(content.get("text"), str):
            return content["text"]
        if content.get("type") == "content" and "content" in content:
            return _extract_text(content["content"])
        if content.get("type") == "diff":
            path = content.get("path", "")
            return f"diff: {path}" if path else "diff"
        if "resource" in content and isinstance(content["resource"], dict):
            res = content["resource"]
            return str(res.get("text") or res.get("uri") or "")
        return ""
    if isinstance(content, list):
        parts = [_extract_text(item) for item in content]
        return "".join(p for p in parts if p)
    return str(content)


def _one_line(s: str, max_len: int = 100) -> str:
    flat = re.sub(r"\s+", " ", s or "").strip()
    return (flat[: max_len - 1] + "…") if len(flat) > max_len else flat


def _summarize_acp_tool(title: str, raw_input: Any) -> str:
    """Build a crisp one-line summary for an ACP tool call from rawInput or title."""
    if isinstance(raw_input, dict):
        for key in (
            "command",
            "cmd",
            "CommandLine",
            "file_path",
            "path",
            "Path",
            "TargetFile",
            "AbsolutePath",
            "pattern",
            "query",
            "Query",
            "url",
            "Url",
            "description",
            "prompt",
        ):
            val = raw_input.get(key)
            if isinstance(val, str) and val.strip():
                return _one_line(val)
    elif isinstance(raw_input, str) and raw_input.strip():
        return _one_line(raw_input)
    if title and title.strip():
        return _one_line(title)
    return ""


def _make_unified_diff(path: str, old_text: str, new_text: str) -> str:
    old_lines = (old_text or "").splitlines(keepends=True)
    new_lines = (new_text or "").splitlines(keepends=True)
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


def _compute_context_pct(used: Any, size: Any) -> int | None:
    if (
        isinstance(used, int)
        and not isinstance(used, bool)
        and isinstance(size, int)
        and not isinstance(size, bool)
        and used > 0
        and size > 0
    ):
        return round(used * 100 / size)
    return None


def _normalize_int_token(val: Any) -> int | None:
    if isinstance(val, bool) or val is None:
        return None
    if isinstance(val, (int, float)):
        return int(val)
    return None


def _normalize_permission_options(raw_options: Any) -> list[dict[str, Any]]:
    if not isinstance(raw_options, list):
        return []
    out: list[dict[str, Any]] = []
    for raw in raw_options:
        if not isinstance(raw, dict):
            continue
        opt = dict(raw)
        oid = str(opt.get("optionId") or opt.get("id") or "")
        label = str(opt.get("name") or opt.get("label") or oid)
        kind = str(opt.get("kind") or "")
        opt["optionId"] = oid
        opt["name"] = label
        opt["id"] = oid
        opt["label"] = label
        if kind:
            opt["kind"] = kind
        out.append(opt)
    return out


def _format_permission_description(tool_call: dict[str, Any]) -> str:
    raw_input = tool_call.get("rawInput")
    summary = _summarize_acp_tool("", raw_input)
    if summary:
        return summary
    if isinstance(raw_input, dict) and raw_input:
        try:
            return _one_line(json.dumps(raw_input, ensure_ascii=False), 240)
        except (TypeError, ValueError):
            pass
    locs = tool_call.get("locations")
    if isinstance(locs, list) and locs:
        paths = [
            str(loc.get("path") or loc.get("uri") or "")
            for loc in locs
            if isinstance(loc, dict)
        ]
        paths = [p for p in paths if p]
        if paths:
            return _one_line(", ".join(paths), 240)
    return _one_line(str(tool_call.get("title") or tool_call.get("kind") or ""), 240)


def _format_tool_output(content: Any, raw_output: Any) -> Any:
    """Produce a readable tool result output from ACP content / rawOutput."""
    text = _extract_text(content)
    if text:
        return text
    if raw_output is not None:
        return raw_output
    if content is not None:
        return content
    return ""


def _resolve_permission_outcome(
    options: list[dict[str, Any]],
    *,
    decision: str = "",
    option_id: str = "",
    outcome: dict[str, Any] | None = None,
    feedback: str = "",
    answers: dict[str, Any] | None = None,
    interrupt: bool = False,
) -> dict[str, Any]:
    """Build an ACP ``RequestPermissionOutcome`` dict."""
    fb = (feedback or "").strip()
    if not fb and isinstance(answers, dict) and answers:
        vals: list[str] = []
        for v in answers.values():
            if isinstance(v, list):
                vals.extend(str(x) for x in v if str(x).strip())
            elif isinstance(v, dict) and isinstance(v.get("answers"), list):
                vals.extend(str(x) for x in v["answers"] if str(x).strip())
            elif v is not None and str(v).strip():
                vals.append(str(v).strip())
        if vals:
            fb = ", ".join(vals)
            if not option_id and len(vals) == 1:
                # Match single answer against optionId or option label if possible.
                ans_low = vals[0].lower()
                for opt in options:
                    oid = str(opt.get("optionId", ""))
                    lbl = str(opt.get("label") or opt.get("name") or "").strip().lower()
                    if oid and (oid.lower() == ans_low or lbl == ans_low):
                        option_id = oid
                        break

    def _with_feedback(res: dict[str, Any]) -> dict[str, Any]:
        if fb and "feedback" not in res:
            res = dict(res)
            res["feedback"] = fb
        if isinstance(answers, dict) and answers and "answers" not in res:
            res = dict(res)
            res["answers"] = dict(answers)
        return res

    if isinstance(outcome, dict) and outcome.get("outcome"):
        return _with_feedback(dict(outcome))
    if option_id:
        return _with_feedback({"outcome": "selected", "optionId": option_id})

    raw_dec = (decision or "").strip()
    norm = raw_dec.lower().replace("-", "_")
    if not norm:
        if fb:
            for opt in options:
                oid = str(opt.get("optionId", ""))
                kind = str(opt.get("kind", "")).lower()
                label = str(opt.get("label") or opt.get("name") or "").lower()
                if oid and (kind in ("custom", "other", "free_text", "interaction_other") or "other" in label):
                    return _with_feedback({"outcome": "selected", "optionId": oid})
            return _with_feedback({"outcome": "selected", "optionId": "custom"})
        return {"outcome": "cancelled"}

    if norm in ("cancel", "cancelled", "canceled", "abort"):
        return _with_feedback({"outcome": "cancelled"})

    # Exact optionId match first.
    for opt in options:
        oid = str(opt.get("optionId", ""))
        if oid and oid.lower() == raw_dec.lower():
            return _with_feedback({"outcome": "selected", "optionId": oid})

    # Exact option label/name match (supports answering interaction questions by label).
    for opt in options:
        oid = str(opt.get("optionId", ""))
        label = str(opt.get("label") or opt.get("name") or "").strip().lower()
        if oid and label and label == raw_dec.lower():
            return _with_feedback({"outcome": "selected", "optionId": oid})

    approve_words = {
        "approve",
        "approved",
        "allow",
        "allow_once",
        "allow_always",
        "yes",
        "ok",
        "accept",
        "acceptforsession",
        "accept_for_session",
        "acceptalways",
        "accept_always",
    }
    deny_words = {
        "deny",
        "denied",
        "reject",
        "reject_once",
        "reject_always",
        "no",
        "decline",
    }

    if norm in approve_words:
        want_always = ("always" in norm) or ("session" in norm)
        preferred_kinds = ("allow_always", "allow_once") if want_always else ("allow_once", "allow_always")
        for kind in preferred_kinds:
            for opt in options:
                if str(opt.get("kind", "")).lower() == kind and opt.get("optionId"):
                    return _with_feedback({"outcome": "selected", "optionId": str(opt["optionId"])})
        for opt in options:
            if str(opt.get("kind", "")).lower().startswith("allow") and opt.get("optionId"):
                return _with_feedback({"outcome": "selected", "optionId": str(opt["optionId"])})
        if options and options[0].get("optionId"):
            return _with_feedback({"outcome": "selected", "optionId": str(options[0]["optionId"])})
        return _with_feedback({"outcome": "cancelled"})

    if norm in deny_words:
        if interrupt:
            return _with_feedback({"outcome": "cancelled"})
        want_always = "always" in norm
        preferred_kinds = ("reject_always", "reject_once") if want_always else ("reject_once", "reject_always")
        for kind in preferred_kinds:
            for opt in options:
                if str(opt.get("kind", "")).lower() == kind and opt.get("optionId"):
                    return _with_feedback({"outcome": "selected", "optionId": str(opt["optionId"])})
        for opt in options:
            if str(opt.get("kind", "")).lower().startswith("reject") and opt.get("optionId"):
                return _with_feedback({"outcome": "selected", "optionId": str(opt["optionId"])})
        return _with_feedback({"outcome": "cancelled"})

    # Fallback: treat unknown non-empty decision string as an explicit optionId.
    return _with_feedback({"outcome": "selected", "optionId": decision})


def _normalize_plan_entries(entries: Any) -> list[dict[str, Any]]:
    """Normalize ACP `plan` entries into ChatEvent v1 `task_list` tasks."""
    if not isinstance(entries, list):
        return []
    tasks: list[dict[str, Any]] = []
    for entry in entries:
        if not isinstance(entry, dict):
            continue
        content = str(
            entry.get("content")
            or entry.get("title")
            or entry.get("step")
            or entry.get("description")
            or ""
        ).strip()
        if not content:
            continue
        raw_st = str(entry.get("status") or "").strip().lower()
        if raw_st in ("done", "completed", "finished"):
            status = "completed"
        elif raw_st in ("in_progress", "running", "active", "working"):
            status = "in_progress"
        else:
            status = "pending"
        item: dict[str, Any] = {"content": content, "status": status}
        entry_id = entry.get("id")
        if entry_id is not None and str(entry_id).strip():
            item["id"] = str(entry_id).strip()
        active_form = entry.get("active_form") or entry.get("activeForm")
        if isinstance(active_form, str) and active_form.strip():
            item["active_form"] = active_form.strip()
        tasks.append(item)
    return tasks


def _normalize_acp_tool_input(tool_name: str, raw_input: Any) -> Any:
    if isinstance(raw_input, dict):
        return _normalize_agy_tool_input(tool_name, raw_input)
    return raw_input


def _normalize_child_state(raw_state: Any) -> str:
    st = str(raw_state or "").strip().lower()
    if st in ("completed", "done", "finished", "succeeded", "success"):
        return "completed"
    if st in ("failed", "error", "errored"):
        return "failed"
    if st in ("stopped", "cancelled", "canceled", "killed", "aborted"):
        return "stopped"
    if st in ("idle", "waiting"):
        return "idle"
    return "working"


def classify_acp_error(err: Any, *, code: int | None = None) -> dict[str, Any] | None:
    """Classify quota/rate-limit ACP errors into canonical `notice(kind='usage_limit')` fields."""
    msg = str(err or "").strip()
    is_limit = code in (429, -32029) or bool(_QUOTA_ERROR_RE.search(msg))
    if not is_limit:
        return None
    retry_after_s: int | None = None
    rm = _RETRY_AFTER_RE.search(msg)
    if rm:
        try:
            val = float(rm.group(1))
            unit = (rm.group(2) or "s").lower()
            if unit.startswith("m"):
                val *= 60.0
            retry_after_s = int(round(val))
        except ValueError:
            retry_after_s = None
    reset_at: str | None = None
    rsm = _RESET_AT_RE.search(msg)
    if rsm:
        reset_at = rsm.group(1).strip()
    return {
        "kind": "usage_limit",
        "label": "配额或频率受限",
        "detail": _one_line(msg, 240) if msg else None,
        "retry_after_s": retry_after_s,
        "reset_at": reset_at,
        "can_continue": True,
        "tone": "warn",
    }


def _is_interaction_question_request(
    tool_call: dict[str, Any],
    options: list[dict[str, Any]],
) -> bool:
    """Return True if a `session/request_permission` represents an interactive question prompt."""
    tc_id = str(tool_call.get("toolCallId") or "").strip().lower()
    kind = str(tool_call.get("kind") or "").strip().lower()
    title = str(tool_call.get("title") or tool_call.get("name") or "").strip().lower()
    raw_input = tool_call.get("rawInput") if isinstance(tool_call.get("rawInput"), dict) else {}

    if title in ("ask_question", "askuserquestion"):
        return True
    if isinstance(raw_input.get("questions"), list) and raw_input["questions"]:
        return True
    if any(str(opt.get("kind") or "").strip().lower().startswith("interaction_") for opt in options):
        return True
    if tc_id.startswith("interaction_") or kind.startswith("interaction_"):
        # Standard allow/reject tool permissions should remain permission_request unless options are question choices.
        perm_kinds = {"allow_once", "allow_always", "reject_once", "reject_always"}
        has_only_perm_kinds = bool(options) and all(
            str(opt.get("kind") or "").strip().lower() in perm_kinds for opt in options
        )
        if not has_only_perm_kinds or "question" in kind or "question" in tc_id:
            return True
    return False


def _build_questions_from_permission(
    tool_call: dict[str, Any],
    options: list[dict[str, Any]],
) -> list[dict[str, Any]]:
    """Build normalized QuestionSpec list from an interaction_* ACP permission request."""
    raw_input = tool_call.get("rawInput") if isinstance(tool_call.get("rawInput"), dict) else {}
    if isinstance(raw_input.get("questions"), list) and raw_input["questions"]:
        normalized = _normalize_questions(raw_input["questions"])
        if normalized:
            return normalized

    q_text = str(
        raw_input.get("question")
        or raw_input.get("prompt")
        or tool_call.get("title")
        or _format_permission_description(tool_call)
        or "请选择一个选项"
    ).strip()
    header = str(raw_input.get("header") or "").strip()
    multi = bool(
        raw_input.get("is_multi_select")
        or raw_input.get("multi_select")
        or raw_input.get("multiSelect")
    )
    q_opts: list[dict[str, Any]] = []
    for opt in options:
        lbl = str(opt.get("label") or opt.get("name") or opt.get("optionId") or "").strip()
        if not lbl:
            continue
        item: dict[str, Any] = {"label": lbl}
        desc = opt.get("description")
        if isinstance(desc, str) and desc.strip():
            item["description"] = desc.strip()
        q_opts.append(item)

    spec: dict[str, Any] = {
        "question": q_text,
        "multi_select": multi,
        "options": q_opts,
    }
    if header:
        spec["header"] = header
    return [spec]


def translate_acp_child_update(
    params: dict[str, Any],
    *,
    provider: str = "antigravity",
    session_id: str = "",
    seq_fn: Callable[[], int] | None = None,
) -> list[dict[str, Any]]:
    """Translate an `antigravity/session/child_update` notification into ChatEvent v1 `subagent_update`."""
    if not isinstance(params, dict):
        return []
    nested = (
        params.get("child")
        if isinstance(params.get("child"), dict)
        else (params.get("update") if isinstance(params.get("update"), dict) else {})
    )
    src = {**params, **nested}

    parent_sid = (
        session_id
        or str(src.get("sessionId") or src.get("parentSessionId") or src.get("parent_session_id") or "")
    )
    parent_agent_id = str(
        src.get("parentAgentId")
        or src.get("parent_agent_id")
        or src.get("parentSessionId")
        or src.get("parent_session_id")
        or parent_sid
        or ""
    )
    child_id = str(
        src.get("childSessionId")
        or src.get("child_session_id")
        or src.get("agentId")
        or src.get("agent_id")
        or src.get("conversationId")
        or src.get("conversation_id")
        or src.get("id")
        or ""
    ).strip()
    if not child_id:
        return []

    label = _one_line(
        str(
            src.get("label")
            or src.get("role")
            or src.get("Role")
            or src.get("name")
            or src.get("title")
            or child_id[:8]
        ),
        100,
    )
    agent_type = str(
        src.get("agentType")
        or src.get("agent_type")
        or src.get("typeName")
        or src.get("TypeName")
        or src.get("type")
        or ""
    ).strip() or None
    model = str(src.get("model") or src.get("Model") or "").strip() or None
    state = _normalize_child_state(src.get("state") or src.get("status"))
    current_tool = str(
        src.get("currentTool")
        or src.get("current_tool")
        or src.get("toolName")
        or src.get("tool")
        or ""
    ).strip() or None
    description = str(src.get("description") or "").strip() or None
    summary = str(src.get("summary") or "").strip() or None
    result = str(src.get("result") or "").strip() or None
    tool_id = str(src.get("toolId") or src.get("tool_id") or src.get("toolCallId") or "").strip() or None
    has_transcript = src.get("has_transcript", src.get("hasTranscript", True))

    seq = seq_fn() if seq_fn is not None else 0
    return [
        make_event(
            "subagent_update",
            session_id=parent_sid,
            seq=seq,
            provider=provider,
            agent_id=child_id,
            parent_agent_id=parent_agent_id or None,
            tool_id=tool_id,
            label=label,
            agent_type=agent_type,
            model=model,
            state=state,
            current_tool=current_tool,
            description=description,
            summary=summary,
            result=_cap_text(result, _MAX_EVENT_TEXT_CHARS),
            has_transcript=bool(has_transcript),
        )
    ]


def translate_acp_update(
    params: dict[str, Any],
    *,
    provider: str = "antigravity",
    session_id: str = "",
    seq_fn: Callable[[], int] | None = None,
) -> list[dict[str, Any]]:
    """Translate an ACP ``session/update`` notification payload into ChatEvent v1 dicts."""
    if not isinstance(params, dict):
        return []

    sid = session_id or str(params.get("sessionId") or "")
    update = params.get("update") if isinstance(params.get("update"), dict) else params
    kind = str(update.get("sessionUpdate") or update.get("type") or "")
    if not kind:
        return []

    def _seq() -> int:
        return seq_fn() if seq_fn is not None else 0

    events: list[dict[str, Any]] = []

    if kind == "agent_message_chunk":
        text = _extract_text(update.get("content"))
        if text or "content" in update:
            events.append(
                make_event(
                    "assistant_delta",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    text=text,
                    delta=True,
                )
            )
    elif kind == "agent_thought_chunk":
        text = _extract_text(update.get("content"))
        if text or "content" in update:
            events.append(
                make_event(
                    "thinking",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    text=text,
                    delta=True,
                )
            )
    elif kind == "user_message_chunk":
        text = _extract_text(update.get("content"))
        events.append(
            make_event(
                "user_message",
                session_id=sid,
                seq=_seq(),
                provider=provider,
                text=text,
            )
        )
    elif kind == "tool_call":
        tool_call_id = str(update.get("toolCallId") or "")
        title = str(update.get("title") or "")
        tool_name = str(title or update.get("name") or update.get("kind") or "tool")
        norm_input = _normalize_acp_tool_input(tool_name, update.get("rawInput"))
        summary = _summarize_acp_tool(title, norm_input)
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
                kind=update.get("kind"),
                status=update.get("status") or "pending",
                input=norm_input,
                locations=update.get("locations"),
            )
        )
    elif kind == "tool_call_update":
        tool_call_id = str(update.get("toolCallId") or "")
        title = str(update.get("title") or "")
        tool_name = str(title or update.get("name") or update.get("kind") or "")
        status = str(update.get("status") or "")
        has_output = ("content" in update and update.get("content") is not None) or (
            "rawOutput" in update and update.get("rawOutput") is not None
        )
        terminal_statuses = {"completed", "failed", "error", "cancelled", "canceled"}
        if status.lower() in terminal_statuses or has_output:
            output = _format_tool_output(update.get("content"), update.get("rawOutput"))
            events.append(
                make_event(
                    "tool_result",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    tool_id=tool_call_id,
                    tool_call_id=tool_call_id,
                    name=tool_name or None,
                    tool=tool_name or None,
                    status=status or "completed",
                    output=output,
                    is_error=status.lower() in ("failed", "error"),
                    locations=update.get("locations"),
                )
            )
            # Emit file_change if any diff content item is attached.
            content_items = update.get("content")
            if isinstance(content_items, list):
                for item in content_items:
                    if isinstance(item, dict) and item.get("type") == "diff" and item.get("path"):
                        fpath = str(item["path"])
                        has_old = "oldText" in item and item.get("oldText") is not None
                        has_new = "newText" in item and item.get("newText") is not None
                        old_text = str(item.get("oldText") or "") if has_old else ""
                        new_text = str(item.get("newText") or "") if has_new else ""
                        if has_old or has_new:
                            diff_str = _make_unified_diff(fpath, old_text, new_text)
                            if not old_text and new_text:
                                fc_kind = "create"
                            elif old_text and has_new and not new_text:
                                fc_kind = "delete"
                            else:
                                fc_kind = "edit"
                        else:
                            diff_str = ""
                            fc_kind = "edit"
                        events.append(
                            make_event(
                                "file_change",
                                session_id=sid,
                                seq=_seq(),
                                provider=provider,
                                path=fpath,
                                tool_id=tool_call_id,
                                tool_call_id=tool_call_id,
                                kind=fc_kind,
                                diff=diff_str,
                                action="edit" if fc_kind == "edit" else fc_kind,
                            )
                        )
        else:
            norm_input = _normalize_acp_tool_input(tool_name or "tool", update.get("rawInput"))
            summary = _summarize_acp_tool(title, norm_input)
            events.append(
                make_event(
                    "tool_start",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    tool_id=tool_call_id,
                    tool_call_id=tool_call_id,
                    name=tool_name or "tool",
                    tool=tool_name or "tool",
                    summary=summary or None,
                    kind=update.get("kind"),
                    status=status or "in_progress",
                    input=norm_input,
                    locations=update.get("locations"),
                    update=True,
                )
            )
    elif kind == "plan":
        tasks = _normalize_plan_entries(update.get("entries"))
        explanation = str(update.get("explanation") or update.get("title") or "").strip() or None
        events.append(
            make_event(
                "task_list",
                session_id=sid,
                seq=_seq(),
                provider=provider,
                tasks=tasks,
                explanation=explanation,
            )
        )
    elif kind == "error":
        err_msg = str(update.get("message") or _extract_text(update.get("content")) or "ACP error")
        err_code = update.get("code")
        notice_fields = classify_acp_error(err_msg, code=err_code if isinstance(err_code, int) else None)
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
        else:
            events.append(
                make_event(
                    "error",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    message=err_msg,
                    code=str(err_code) if err_code is not None else None,
                    recoverable=bool(update.get("recoverable", True)),
                )
            )
    elif kind == "current_mode_update":
        mode_id = str(update.get("currentModeId") or update.get("modeId") or "")
        events.append(
            make_event(
                "status",
                session_id=sid,
                seq=_seq(),
                provider=provider,
                state="mode",
                mode=mode_id,
                detail=f"mode: {mode_id}" if mode_id else "mode updated",
            )
        )
    elif kind == "config_option_update":
        cfg_opts = update.get("configOptions") if isinstance(update.get("configOptions"), list) else []
        events.append(
            make_event(
                "status",
                session_id=sid,
                seq=_seq(),
                provider=provider,
                state="config",
                config_options=cfg_opts,
                detail="config updated",
            )
        )
    elif kind == "available_commands_update":
        cmds = update.get("availableCommands") if isinstance(update.get("availableCommands"), list) else []
        events.append(
            make_event(
                "status",
                session_id=sid,
                seq=_seq(),
                provider=provider,
                state="commands",
                available_commands=cmds,
                detail="commands updated",
            )
        )
    elif kind == "session_info_update":
        events.append(
            make_event(
                "status",
                session_id=sid,
                seq=_seq(),
                provider=provider,
                state="session_info",
                title=update.get("title"),
                detail=str(update.get("title") or "session info updated"),
            )
        )
    elif kind == "usage_update":
        usage_obj = update.get("usage") if isinstance(update.get("usage"), dict) else {}
        cost_obj = update.get("cost") if isinstance(update.get("cost"), dict) else {}
        cost_usd = cost_obj.get("amount") if "amount" in cost_obj else update.get("cost_usd")
        in_tok = _normalize_int_token(
            usage_obj.get("inputTokens", update.get("inputTokens", update.get("input_tokens")))
        )
        out_tok = _normalize_int_token(
            usage_obj.get("outputTokens", update.get("outputTokens", update.get("output_tokens")))
        )
        cache_read = _normalize_int_token(
            usage_obj.get(
                "cachedReadTokens",
                usage_obj.get(
                    "cacheReadTokens",
                    update.get("cachedReadTokens", update.get("cache_read_tokens")),
                ),
            )
        )
        total_tokens = _normalize_int_token(
            usage_obj.get("totalTokens", update.get("totalTokens", update.get("total_tokens")))
        )
        used = update.get("used")
        size = update.get("size")
        context_pct = _compute_context_pct(used, size)
        events.append(
            make_event(
                "usage",
                session_id=sid,
                seq=_seq(),
                provider=provider,
                input_tokens=in_tok if in_tok is not None else 0,
                output_tokens=out_tok if out_tok is not None else 0,
                cache_read_tokens=cache_read,
                total_tokens=total_tokens,
                used=used,
                size=size,
                context_pct=context_pct,
                cost_usd=cost_usd,
                usage=usage_obj or None,
            )
        )

    return events


def _build_prompt_blocks(text: str, attachments: list[dict[str, Any]] | None = None) -> list[dict[str, Any]]:
    """Build ACP ``prompt`` content array from text and optional attachments."""
    blocks: list[dict[str, Any]] = []
    if text:
        blocks.append({"type": "text", "text": text})
    for att in attachments or []:
        if not isinstance(att, dict):
            continue
        atype = att.get("type")
        if atype in ("text", "image", "audio", "resource", "resource_link"):
            blocks.append(dict(att))
        elif att.get("data") or att.get("base64"):
            mime = str(att.get("mimeType") or att.get("mime_type") or "image/png")
            blocks.append(
                {
                    "type": "image" if mime.startswith("image/") else "resource",
                    "data": str(att.get("data") or att.get("base64")),
                    "mimeType": mime,
                }
            )
        elif "path" in att:
            blocks.append(
                {
                    "type": "resource_link",
                    "uri": f"file://{att['path']}",
                    "name": os.path.basename(str(att["path"])),
                    **({"mimeType": att["mimeType"]} if att.get("mimeType") else {}),
                }
            )
        elif "text" in att:
            blocks.append({"type": "text", "text": str(att["text"])})
    if not blocks:
        blocks.append({"type": "text", "text": ""})
    return blocks


def _resolve_acp_command(
    command: list[str] | None,
    *,
    provider: str = "antigravity",
    binary: str = "",
    args: list[str] | None = None,
) -> list[str]:
    """Build ACP launch argv without unconditionally forcing ``acp --stdio`` on custom CLIs."""
    if command is not None and len(command) > 0:
        return list(command)
    clean_args = [str(a) for a in (args or []) if str(a)]
    clean_bin = (binary or "").strip()
    prov = (provider or "antigravity").strip().lower()
    if prov == "acp":
        if clean_bin:
            return [clean_bin, *clean_args] if clean_args else [clean_bin, "acp"]
        if clean_args:
            return list(clean_args)
        return ["acp"]
    exe = clean_bin or "agy"
    if clean_args:
        return [exe, *clean_args]
    return [exe, "acp", "--stdio"]


class AcpClient:
    """JSON-RPC 2.0 over stdio client for ACP v1/v2 servers."""

    def __init__(
        self,
        command: list[str] | None = None,
        *,
        binary: str = "",
        args: list[str] | None = None,
        cwd: str | None = None,
        env: dict[str, str] | None = None,
        provider: str = "antigravity",
        on_event: Callable[[dict[str, Any]], None] | None = None,
        on_notification: Callable[[str, dict[str, Any]], None] | None = None,
        on_stderr: Callable[[str], None] | None = None,
        default_permission_timeout: float = 300.0,
    ) -> None:
        self.command = _resolve_acp_command(command, provider=provider, binary=binary, args=args)
        self.cwd = cwd
        self.env = dict(env) if env is not None else None
        self.provider = provider
        self._on_event = on_event
        self._on_notification = on_notification
        self._on_stderr = on_stderr
        self.default_permission_timeout = float(default_permission_timeout)

        self._proc: subprocess.Popen[str] | None = None
        self._write_lock = threading.Lock()
        self._state_lock = threading.Lock()
        self._next_id = 1
        self._seq = 0
        self._closed = False

        self._pending_rpcs: dict[Any, _PendingRpc] = {}
        self._pending_permissions: dict[str, _PendingPermission] = {}
        self._stderr_lines: collections.deque[str] = collections.deque(maxlen=200)

        self._stdout_thread: threading.Thread | None = None
        self._stderr_thread: threading.Thread | None = None

        self.protocol_version: int | None = None
        self.capabilities: dict[str, Any] = {}
        self.agent_info: dict[str, Any] = {}
        self.auth_methods: list[Any] = []

    @property
    def alive(self) -> bool:
        proc = self._proc
        return proc is not None and proc.poll() is None and not self._closed

    @property
    def pid(self) -> int | None:
        return self._proc.pid if self._proc is not None else None

    @property
    def stderr_tail(self) -> list[str]:
        return list(self._stderr_lines)

    def _next_seq(self) -> int:
        with self._state_lock:
            self._seq += 1
            return self._seq

    def start(self) -> "AcpClient":
        """Spawn the ACP child process and start background reader threads."""
        with self._state_lock:
            if self._proc is not None:
                return self
            if self._closed:
                raise AcpClosedError("cannot start a closed AcpClient")
            proc_env = os.environ.copy()
            for _k in ("TMUX", "TMUX_PANE", "KORE_SESSION"):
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
                name=f"acp-stdout-{self._proc.pid}",
                daemon=True,
            )
            self._stderr_thread = threading.Thread(
                target=self._stderr_loop,
                name=f"acp-stderr-{self._proc.pid}",
                daemon=True,
            )
            self._stdout_thread.start()
            self._stderr_thread.start()
        return self

    def _emit_event(self, ev: dict[str, Any]) -> None:
        cb = self._on_event
        if cb is not None:
            try:
                cb(ev)
            except Exception:
                pass

    def _send_json(self, payload: dict[str, Any]) -> None:
        proc = self._proc
        if proc is None or proc.stdin is None or self._closed:
            raise AcpClosedError("ACP transport is not open")
        line = json.dumps(payload, separators=(",", ":"), ensure_ascii=False) + "\n"
        with self._write_lock:
            try:
                proc.stdin.write(line)
                proc.stdin.flush()
            except (BrokenPipeError, OSError, ValueError) as exc:
                raise AcpClosedError(f"failed writing to ACP stdin: {exc}") from exc

    def _send_response(
        self,
        req_id: Any,
        *,
        result: Any = None,
        error: dict[str, Any] | None = None,
    ) -> None:
        msg: dict[str, Any] = {"jsonrpc": "2.0", "id": req_id}
        if error is not None:
            msg["error"] = error
        else:
            msg["result"] = result
        self._send_json(msg)

    def call(
        self,
        method: str,
        params: dict[str, Any] | None = None,
        *,
        timeout: float = 30.0,
    ) -> Any:
        """Send a JSON-RPC 2.0 request and block until the response arrives."""
        if self._proc is None:
            self.start()
        with self._state_lock:
            if self._closed:
                raise AcpClosedError("ACP client is closed")
            req_id = self._next_id
            self._next_id += 1
            pending = _PendingRpc(event=threading.Event())
            self._pending_rpcs[req_id] = pending

        payload: dict[str, Any] = {"jsonrpc": "2.0", "id": req_id, "method": method}
        if params is not None:
            payload["params"] = params

        try:
            self._send_json(payload)
        except Exception:
            with self._state_lock:
                self._pending_rpcs.pop(req_id, None)
            raise

        if not pending.event.wait(timeout=timeout):
            with self._state_lock:
                self._pending_rpcs.pop(req_id, None)
            raise AcpTimeoutError(f"ACP RPC {method!r} timed out after {timeout}s")

        if pending.closed:
            tail = " | ".join(list(self._stderr_lines)[-5:])
            detail = f" ({tail})" if tail else ""
            raise AcpClosedError(f"ACP transport closed during {method!r}{detail}")

        if pending.error is not None:
            err = pending.error
            raise AcpError(
                str(err.get("message") or f"ACP RPC error in {method}"),
                code=err.get("code"),
                data=err.get("data"),
            )
        return pending.result

    def notify(self, method: str, params: dict[str, Any] | None = None) -> None:
        """Send a JSON-RPC 2.0 notification (no response expected)."""
        if self._proc is None:
            self.start()
        payload: dict[str, Any] = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            payload["params"] = params
        self._send_json(payload)

    def _fail_all_pending(self) -> None:
        with self._state_lock:
            rpcs = list(self._pending_rpcs.values())
            self._pending_rpcs.clear()
            perms = list(self._pending_permissions.values())
            self._pending_permissions.clear()
        for pending in rpcs:
            pending.closed = True
            pending.event.set()
        for perm in perms:
            if perm.outcome is None:
                perm.outcome = {"outcome": "cancelled"}
            perm.event.set()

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
                self._dispatch_message(msg)
        except Exception:
            pass
        finally:
            self._fail_all_pending()

    def _dispatch_message(self, msg: dict[str, Any]) -> None:
        has_id = "id" in msg and msg.get("id") is not None
        has_method = isinstance(msg.get("method"), str)

        if has_id and not has_method:
            req_id = msg["id"]
            with self._state_lock:
                pending = self._pending_rpcs.pop(req_id, None)
            if pending is not None:
                if "error" in msg and msg["error"] is not None:
                    pending.error = msg["error"] if isinstance(msg["error"], dict) else {"message": str(msg["error"])}
                else:
                    pending.result = msg.get("result")
                pending.event.set()
            return

        if has_id and has_method:
            # Server -> client request: handle in a dedicated thread so blocking
            # (e.g. waiting for permission approval) never stalls stdout reading.
            t = threading.Thread(
                target=self._handle_server_request,
                args=(msg["id"], msg["method"], msg.get("params") or {}),
                daemon=True,
            )
            t.start()
            return

        if has_method and not has_id:
            method = msg["method"]
            params = msg.get("params") if isinstance(msg.get("params"), dict) else {}
            if self._on_notification is not None:
                try:
                    self._on_notification(method, params)
                except Exception:
                    pass
            if method == "session/update":
                for ev in translate_acp_update(params, provider=self.provider, seq_fn=self._next_seq):
                    self._emit_event(ev)
            elif method == "antigravity/session/child_update":
                for ev in translate_acp_child_update(params, provider=self.provider, seq_fn=self._next_seq):
                    self._emit_event(ev)

    def _handle_server_request(self, rpc_id: Any, method: str, params: dict[str, Any]) -> None:
        if method == "session/request_permission":
            session_id = str(params.get("sessionId") or "")
            tool_call = params.get("toolCall") if isinstance(params.get("toolCall"), dict) else {}
            raw_options = params.get("options")
            options = _normalize_permission_options(raw_options)
            request_id = f"perm-{rpc_id}"
            tool_call_id = str(tool_call.get("toolCallId") or "")
            tool_name = str(tool_call.get("title") or tool_call.get("kind") or "tool")
            description = _format_permission_description(tool_call)

            pending = _PendingPermission(
                request_id=request_id,
                rpc_id=rpc_id,
                session_id=session_id,
                tool_call=tool_call,
                options=options,
                event=threading.Event(),
            )
            with self._state_lock:
                self._pending_permissions[request_id] = pending

            if _is_interaction_question_request(tool_call, options):
                questions = _build_questions_from_permission(tool_call, options)
                ev = make_event(
                    "question",
                    session_id=session_id,
                    seq=self._next_seq(),
                    provider=self.provider,
                    tool_id=tool_call_id or request_id,
                    request_id=request_id,
                    questions=questions,
                    options=options,
                    answered=False,
                )
            else:
                norm_input = _normalize_acp_tool_input(tool_name, tool_call.get("rawInput"))
                ev = make_event(
                    "permission_request",
                    session_id=session_id,
                    seq=self._next_seq(),
                    provider=self.provider,
                    request_id=request_id,
                    tool_id=tool_call_id,
                    tool_call_id=tool_call_id,
                    tool_name=tool_name,
                    tool=tool_name,
                    description=description,
                    kind=tool_call.get("kind"),
                    input=norm_input,
                    options=options,
                    tool_call=tool_call,
                )
            self._emit_event(ev)

            pending.event.wait(timeout=self.default_permission_timeout)
            with self._state_lock:
                self._pending_permissions.pop(request_id, None)

            outcome = pending.outcome or {"outcome": "cancelled"}
            if not self._closed:
                try:
                    self._send_response(rpc_id, result={"outcome": outcome})
                except AcpClosedError:
                    pass
            return

        # Unknown server->client RPC: return JSON-RPC Method Not Found cleanly.
        if not self._closed:
            try:
                self._send_response(
                    rpc_id,
                    error={"code": -32601, "message": f"unsupported client method: {method}"},
                )
            except AcpClosedError:
                pass

    def pending_permissions(self) -> list[dict[str, Any]]:
        """Return currently awaiting permission requests."""
        with self._state_lock:
            return [
                {
                    "request_id": p.request_id,
                    "session_id": p.session_id,
                    "tool_call": dict(p.tool_call),
                    "options": [dict(o) for o in p.options],
                }
                for p in self._pending_permissions.values()
            ]

    def respond_permission(
        self,
        request_id: str,
        decision: str = "",
        *,
        option_id: str = "",
        outcome: dict[str, Any] | None = None,
        feedback: str = "",
        answers: dict[str, Any] | None = None,
        interrupt: bool = False,
    ) -> bool:
        """Resolve an awaiting ``session/request_permission`` and send JSON-RPC response."""
        with self._state_lock:
            pending = self._pending_permissions.get(request_id)
            if pending is None:
                # Also accept raw rpc_id string (without "perm-" prefix).
                alt = self._pending_permissions.get(f"perm-{request_id}")
                pending = alt
        if pending is None:
            return False
        pending.outcome = _resolve_permission_outcome(
            pending.options,
            decision=decision,
            option_id=option_id,
            outcome=outcome,
            feedback=feedback,
            answers=answers,
            interrupt=interrupt,
        )
        pending.event.set()
        return True

    # -- ACP v1 standard methods ------------------------------------------------

    def initialize(self, *, timeout: float = 15.0) -> dict[str, Any]:
        """Negotiate ACP v1 protocol version and capabilities."""
        if self._proc is None:
            self.start()
        result = self.call(
            "initialize",
            {
                "protocolVersion": 1,
                "clientCapabilities": {},
                "clientInfo": {"name": "kore", "version": "1.0"},
            },
            timeout=timeout,
        )
        if not isinstance(result, dict):
            result = {}
        self.protocol_version = result.get("protocolVersion")
        self.capabilities = dict(result.get("agentCapabilities") or {})
        self.agent_info = dict(result.get("agentInfo") or {})
        auth = result.get("authMethods")
        self.auth_methods = list(auth) if isinstance(auth, list) else []
        return result

    def session_new(
        self,
        cwd: str,
        *,
        additional_dirs: list[str] | None = None,
        mcp_servers: list[dict[str, Any]] | None = None,
        timeout: float = 30.0,
    ) -> dict[str, Any]:
        params: dict[str, Any] = {
            "cwd": cwd,
            "mcpServers": list(mcp_servers) if mcp_servers else [],
        }
        if additional_dirs:
            params["additionalDirectories"] = list(additional_dirs)
        res = self.call("session/new", params, timeout=timeout)
        return res if isinstance(res, dict) else {}

    def session_load(
        self,
        session_id: str,
        cwd: str,
        *,
        mcp_servers: list[dict[str, Any]] | None = None,
        timeout: float = 30.0,
    ) -> dict[str, Any]:
        params: dict[str, Any] = {
            "sessionId": session_id,
            "cwd": cwd,
            "mcpServers": list(mcp_servers) if mcp_servers else [],
        }
        res = self.call("session/load", params, timeout=timeout)
        return res if isinstance(res, dict) else {}

    def session_resume(
        self,
        session_id: str,
        cwd: str,
        *,
        mcp_servers: list[dict[str, Any]] | None = None,
        timeout: float = 30.0,
    ) -> dict[str, Any]:
        params: dict[str, Any] = {
            "sessionId": session_id,
            "cwd": cwd,
            "mcpServers": list(mcp_servers) if mcp_servers else [],
        }
        res = self.call("session/resume", params, timeout=timeout)
        return res if isinstance(res, dict) else {}

    def session_fork(
        self,
        session_id: str,
        cwd: str,
        *,
        mcp_servers: list[dict[str, Any]] | None = None,
        timeout: float = 30.0,
    ) -> dict[str, Any]:
        params: dict[str, Any] = {
            "sessionId": session_id,
            "cwd": cwd,
            "mcpServers": list(mcp_servers) if mcp_servers else [],
        }
        res = self.call("session/fork", params, timeout=timeout)
        return res if isinstance(res, dict) else {}

    def session_list(self, cwd: str | None = None, *, timeout: float = 30.0) -> dict[str, Any]:
        params: dict[str, Any] = {"cwd": cwd} if cwd else {}
        res = self.call("session/list", params, timeout=timeout)
        return res if isinstance(res, dict) else {}

    def session_prompt(
        self,
        session_id: str,
        text: str,
        *,
        attachments: list[dict[str, Any]] | None = None,
        timeout: float = 600.0,
    ) -> dict[str, Any]:
        params = {
            "sessionId": session_id,
            "prompt": _build_prompt_blocks(text, attachments),
        }
        res = self.call("session/prompt", params, timeout=timeout)
        return res if isinstance(res, dict) else {}

    def session_set_mode(
        self,
        session_id: str,
        mode_id: str,
        *,
        timeout: float = 15.0,
    ) -> dict[str, Any]:
        res = self.call("session/set_mode", {"sessionId": session_id, "modeId": mode_id}, timeout=timeout)
        return res if isinstance(res, dict) else {}

    def session_set_model(
        self,
        session_id: str,
        model_id: str,
        *,
        timeout: float = 15.0,
    ) -> dict[str, Any]:
        res = self.call("session/set_model", {"sessionId": session_id, "modelId": model_id}, timeout=timeout)
        return res if isinstance(res, dict) else {}

    def session_set_config_option(
        self,
        session_id: str,
        config_id: str,
        value: Any,
        *,
        timeout: float = 15.0,
    ) -> dict[str, Any]:
        res = self.call(
            "session/set_config_option",
            {"sessionId": session_id, "configId": config_id, "value": value},
            timeout=timeout,
        )
        return res if isinstance(res, dict) else {}

    def session_cancel(self, session_id: str) -> None:
        """Send ``session/cancel`` notification and release pending permission waits."""
        with self._state_lock:
            to_cancel = [p for p in self._pending_permissions.values() if p.session_id == session_id]
        for perm in to_cancel:
            if perm.outcome is None:
                perm.outcome = {"outcome": "cancelled"}
            perm.event.set()
        try:
            self.notify("session/cancel", {"sessionId": session_id})
        except AcpClosedError:
            pass

    def session_close(self, session_id: str, *, timeout: float = 5.0) -> None:
        """Best-effort ``session/close`` RPC."""
        try:
            self.call("session/close", {"sessionId": session_id}, timeout=timeout)
        except AcpError:
            pass

    def close(self) -> None:
        """Cleanly terminate the ACP child process group and fail pending futures."""
        with self._state_lock:
            if self._closed:
                return
            self._closed = True
            proc = self._proc

        self._fail_all_pending()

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


class AcpSession:
    """High-level single-conversation session wrapper over :class:`AcpClient`."""

    def __init__(
        self,
        cwd: str,
        *,
        command: list[str] | None = None,
        binary: str = "",
        args: list[str] | None = None,
        provider: str = "antigravity",
        runtime_mode: str = "",
        interaction_mode: str = "default",
        model: str = "",
        on_event: Callable[[dict[str, Any]], None] | None = None,
        env: dict[str, str] | None = None,
        init_timeout: float = 15.0,
        default_permission_timeout: float = 300.0,
    ) -> None:
        self.cwd = cwd
        self.provider = provider
        self.init_timeout = init_timeout
        self._user_on_event = on_event
        self.session_id: str = ""
        self.init_result: dict[str, Any] = {}
        self.session_info: dict[str, Any] = {}
        self.available_modes: list[dict[str, Any]] = []
        self.current_mode_id: str = ""
        self.available_models: list[dict[str, Any]] = []
        self.current_model_id: str = (model or "").strip()
        self.config_options: list[dict[str, Any]] = []
        self.available_commands: list[dict[str, Any]] = []
        self.runtime_mode: str = (runtime_mode or "").strip()
        inter = (interaction_mode or "default").strip().lower()
        self.interaction_mode: str = inter if inter in ("default", "plan") else "default"
        self.effort: str = ""
        self.service_tier: str = ""
        self._busy = False
        self._lock = threading.Lock()
        self.client = AcpClient(
            command=command,
            binary=binary,
            args=args,
            cwd=cwd,
            env=env,
            provider=provider,
            on_event=self._handle_client_event,
            on_notification=self._handle_notification,
            default_permission_timeout=default_permission_timeout,
        )

    @property
    def alive(self) -> bool:
        return self.client.alive

    @property
    def pid(self) -> int | None:
        return self.client.pid

    @property
    def busy(self) -> bool:
        return self._busy

    @property
    def capabilities(self) -> dict[str, Any]:
        return dict(self.client.capabilities)

    @property
    def model(self) -> str:
        return self.current_model_id

    def _handle_client_event(self, ev: dict[str, Any]) -> None:
        if self._user_on_event is not None:
            self._user_on_event(ev)

    def _emit_status(self, state: str, detail: str = "") -> None:
        self._handle_client_event(
            make_event(
                "status",
                session_id=self.session_id,
                seq=self.client._next_seq(),
                provider=self.provider,
                state=state,
                detail=detail or None,
                mode=self.current_mode_id or None,
                runtime_mode=self.runtime_mode or None,
                interaction_mode=self.interaction_mode or None,
                model=self.current_model_id or None,
                effort=self.effort or None,
                service_tier=self.service_tier or None,
            )
        )

    def _ingest_session_metadata(self, data: dict[str, Any]) -> None:
        if not isinstance(data, dict):
            return
        modes_field = data.get("modes")
        if isinstance(modes_field, dict):
            avail = modes_field.get("availableModes") or modes_field.get("available_modes")
            if isinstance(avail, list):
                self.available_modes = [dict(m) for m in avail if isinstance(m, dict)]
            cur_mode = modes_field.get("currentModeId") or modes_field.get("current_mode_id")
            if isinstance(cur_mode, str) and cur_mode:
                self.current_mode_id = cur_mode
        elif isinstance(modes_field, list):
            self.available_modes = [dict(m) for m in modes_field if isinstance(m, dict)]

        models_field = data.get("models")
        if isinstance(models_field, dict):
            avail = models_field.get("availableModels") or models_field.get("available_models")
            if isinstance(avail, list):
                self.available_models = [dict(m) for m in avail if isinstance(m, dict)]
            cur_model = models_field.get("currentModelId") or models_field.get("current_model_id")
            if isinstance(cur_model, str) and cur_model:
                self.current_model_id = cur_model
        elif isinstance(models_field, list):
            self.available_models = [dict(m) for m in models_field if isinstance(m, dict)]

        cfg_opts = data.get("configOptions")
        if isinstance(cfg_opts, list):
            self.config_options = [dict(c) for c in cfg_opts if isinstance(c, dict)]

        avail_cmds = data.get("availableCommands")
        if isinstance(avail_cmds, list):
            self.available_commands = [dict(c) for c in avail_cmds if isinstance(c, dict)]

    def _merge_config_options(self, incoming: list[Any]) -> None:
        if not incoming:
            return
        by_id: dict[str, dict[str, Any]] = {}
        order: list[str] = []
        for opt in self.config_options:
            if isinstance(opt, dict):
                cid = str(opt.get("id") or opt.get("configId") or "")
                if cid:
                    by_id[cid] = dict(opt)
                    order.append(cid)
        for opt in incoming:
            if not isinstance(opt, dict):
                continue
            cid = str(opt.get("id") or opt.get("configId") or "")
            if cid:
                if cid not in by_id:
                    order.append(cid)
                merged = dict(by_id.get(cid) or {})
                merged.update(opt)
                by_id[cid] = merged
        self.config_options = [by_id[cid] for cid in order if cid in by_id]

    def _handle_notification(self, method: str, params: dict[str, Any]) -> None:
        if method != "session/update" or not isinstance(params, dict):
            return
        update = params.get("update") if isinstance(params.get("update"), dict) else params
        kind = str(update.get("sessionUpdate") or update.get("type") or "")
        if kind == "current_mode_update":
            mode_id = str(update.get("currentModeId") or update.get("modeId") or "").strip()
            if mode_id:
                self.current_mode_id = mode_id
                if "plan" in mode_id.lower():
                    self.interaction_mode = "plan"
        elif kind == "config_option_update":
            cfg_opts = update.get("configOptions")
            if isinstance(cfg_opts, list):
                self._merge_config_options(cfg_opts)
        elif kind == "available_commands_update":
            cmds = update.get("availableCommands")
            if isinstance(cmds, list):
                self.available_commands = [dict(c) for c in cmds if isinstance(c, dict)]
        elif kind == "session_info_update":
            for k, v in update.items():
                if k not in ("sessionUpdate", "type"):
                    self.session_info[k] = v

    def _match_advertised_mode(self, runtime_mode: str, interaction_mode: str) -> str:
        """Pick the best matching advertised modeId, or map canonical T3 mode."""
        if interaction_mode == "plan":
            candidates = ("plan", "architect", "planning")
        else:
            low = (runtime_mode or "").strip().lower().replace("_", "-")
            if low in ("full-access", "full-auto", "bypasspermissions", "bypass", "yolo"):
                candidates = ("yolo", "full-access", "full_access", "bypassPermissions", "bypass", "auto-approve")
            elif low == "auto":
                candidates = ("auto", "auto-edit", "acceptEdits", "code")
            elif low in ("auto-accept-edits", "auto-edit", "acceptedits", "accept-edits"):
                candidates = ("acceptEdits", "auto-edit", "auto_edit", "auto-accept-edits", "edit")
            elif low in ("approval-required", "default", "suggest", "ask"):
                candidates = ("default", "ask", "approval-required", "supervised", "manual")
            else:
                candidates = (runtime_mode,) if runtime_mode else ("default",)

        avail_ids: list[str] = []
        for m in self.available_modes:
            mid = str(m.get("id") or m.get("modeId") or "").strip()
            if mid:
                avail_ids.append(mid)

        if avail_ids:
            avail_lower = {mid.lower(): mid for mid in avail_ids}
            for cand in candidates:
                if cand.lower() in avail_lower:
                    return avail_lower[cand.lower()]
            for cand in candidates:
                cl = cand.lower()
                for mid in avail_ids:
                    if cl in mid.lower():
                        return mid
        return candidates[0] if candidates else "default"

    def _find_config_option_id(self, category_or_names: tuple[str, ...]) -> str:
        targets = {n.lower() for n in category_or_names}
        for opt in self.config_options:
            cid = str(opt.get("id") or opt.get("configId") or "").strip()
            cat = str(opt.get("category") or "").strip().lower()
            name = str(opt.get("name") or "").strip().lower()
            if cid and (cid.lower() in targets or cat in targets or name in targets):
                return cid
        return ""

    def start(
        self,
        *,
        resume_id: str = "",
        fork_from: str = "",
        load_id: str = "",
        additional_dirs: list[str] | None = None,
        mcp_servers: list[dict[str, Any]] | None = None,
    ) -> dict[str, Any]:
        """Initialize ACP transport and open/resume/fork/load the session."""
        self.client.start()
        self.init_result = self.client.initialize(timeout=self.init_timeout)

        if fork_from:
            res = self.client.session_fork(fork_from, self.cwd, mcp_servers=mcp_servers)
            self.session_id = str(res.get("sessionId") or "")
        elif resume_id:
            res = self.client.session_resume(resume_id, self.cwd, mcp_servers=mcp_servers)
            self.session_id = str(res.get("sessionId") or resume_id)
        elif load_id:
            res = self.client.session_load(load_id, self.cwd, mcp_servers=mcp_servers)
            self.session_id = str(res.get("sessionId") or load_id)
        else:
            res = self.client.session_new(
                self.cwd,
                additional_dirs=additional_dirs,
                mcp_servers=mcp_servers,
            )
            self.session_id = str(res.get("sessionId") or "")

        self.session_info = dict(res)
        self._ingest_session_metadata(res)
        if self.runtime_mode or self.interaction_mode == "plan":
            try:
                self.set_mode(runtime_mode=self.runtime_mode, interaction_mode=self.interaction_mode)
            except Exception:
                pass
        if self.current_model_id and self.current_model_id != str(
            (res.get("models") or {}).get("currentModelId") if isinstance(res.get("models"), dict) else ""
        ):
            try:
                self.set_model(self.current_model_id)
            except Exception:
                pass
        return {
            "session_id": self.session_id,
            "capabilities": self.capabilities,
            "agent_info": dict(self.client.agent_info),
            "session_info": dict(res),
            "available_modes": list(self.available_modes),
            "available_models": list(self.available_models),
            "config_options": list(self.config_options),
            "available_commands": list(self.available_commands),
            "current_mode_id": self.current_mode_id,
            "current_model_id": self.current_model_id,
        }

    def set_mode(
        self,
        runtime_mode: str = "",
        interaction_mode: str = "",
        *,
        timeout: float = 15.0,
    ) -> dict[str, Any]:
        """Switch ACP session mode via ``session/set_mode`` or ``session/set_config_option``."""
        with self._lock:
            if runtime_mode:
                self.runtime_mode = runtime_mode.strip()
            if interaction_mode:
                inter = interaction_mode.strip().lower()
                if inter in ("default", "plan"):
                    self.interaction_mode = inter
            target_mode = self._match_advertised_mode(self.runtime_mode, self.interaction_mode)

        applied = False
        if self.session_id and self.alive:
            try:
                self.client.session_set_mode(self.session_id, target_mode, timeout=timeout)
                self.current_mode_id = target_mode
                applied = True
            except AcpError:
                cfg_id = self._find_config_option_id(("mode", "approval_mode", "permission_mode"))
                if cfg_id:
                    try:
                        res = self.client.session_set_config_option(
                            self.session_id, cfg_id, target_mode, timeout=timeout
                        )
                        if isinstance(res.get("configOptions"), list):
                            self._merge_config_options(res["configOptions"])
                        self.current_mode_id = target_mode
                        applied = True
                    except AcpError:
                        applied = False
        self._emit_status("busy" if self._busy else "idle", f"mode: {target_mode}")
        return {
            "ok": True,
            "mode_id": target_mode,
            "runtime_mode": self.runtime_mode,
            "interaction_mode": self.interaction_mode,
            "applied": applied,
        }

    def set_model(
        self,
        model: str = "",
        *,
        effort: str = "",
        service_tier: str = "",
        timeout: float = 15.0,
    ) -> dict[str, Any]:
        """Switch ACP session model via ``session/set_model`` or ``session/set_config_option``."""
        clean_model = (model or "").strip()
        with self._lock:
            if clean_model:
                self.current_model_id = clean_model
            if effort:
                self.effort = effort.strip()
            if service_tier:
                self.service_tier = service_tier.strip()

        applied = False
        if clean_model and self.session_id and self.alive:
            try:
                self.client.session_set_model(self.session_id, clean_model, timeout=timeout)
                applied = True
            except AcpError:
                cfg_id = self._find_config_option_id(("model",))
                if cfg_id:
                    try:
                        res = self.client.session_set_config_option(
                            self.session_id, cfg_id, clean_model, timeout=timeout
                        )
                        if isinstance(res.get("configOptions"), list):
                            self._merge_config_options(res["configOptions"])
                        applied = True
                    except AcpError:
                        applied = False
        self._emit_status("busy" if self._busy else "idle", f"model: {self.current_model_id or 'default'}")
        return {
            "ok": True,
            "model": self.current_model_id,
            "effort": self.effort,
            "service_tier": self.service_tier,
            "applied": applied,
        }

    def list_models(self) -> list[dict[str, Any]]:
        """Return models advertised by the ACP agent (from session metadata or configOptions)."""
        models: list[dict[str, Any]] = []
        seen: set[str] = set()
        for item in self.available_models:
            mid = str(item.get("modelId") or item.get("id") or item.get("name") or "").strip()
            if mid and mid not in seen:
                seen.add(mid)
                models.append({
                    "id": mid,
                    "label": str(item.get("name") or item.get("label") or mid),
                    "provider": self.provider,
                    **{k: v for k, v in item.items() if k not in ("id", "label", "provider")},
                })
        if not models:
            for opt in self.config_options:
                if str(opt.get("category") or opt.get("id") or "").strip().lower() == "model":
                    for choice in opt.get("options") or []:
                        if isinstance(choice, dict):
                            mid = str(choice.get("value") or choice.get("id") or "").strip()
                            if mid and mid not in seen:
                                seen.add(mid)
                                models.append({
                                    "id": mid,
                                    "label": str(choice.get("name") or choice.get("label") or mid),
                                    "provider": self.provider,
                                })
        if self.current_model_id and self.current_model_id not in seen:
            models.append({"id": self.current_model_id, "label": self.current_model_id, "provider": self.provider})
        return models

    def send(
        self,
        text: str,
        *,
        attachments: list[dict[str, Any]] | None = None,
        model: str | None = None,
        effort: str | None = None,
        runtime_mode: str | None = None,
        interaction_mode: str | None = None,
        service_tier: str | None = None,
        timeout: float = 600.0,
    ) -> dict[str, Any]:
        """Apply optional per-turn mode/model changes and run ``session/prompt``."""
        if (runtime_mode and runtime_mode != self.runtime_mode) or (
            interaction_mode and interaction_mode != self.interaction_mode
        ):
            self.set_mode(runtime_mode=runtime_mode or "", interaction_mode=interaction_mode or "")
        if (model and model != self.current_model_id) or (effort and effort != self.effort) or (
            service_tier and service_tier != self.service_tier
        ):
            self.set_model(model=model or "", effort=effort or "", service_tier=service_tier or "")
        return self.prompt(text, attachments=attachments, timeout=timeout)

    def compact(self, instructions: str = "", *, timeout: float = 600.0) -> dict[str, Any]:
        """Send ``/compact`` prompt to the ACP agent."""
        extra = (instructions or "").strip()
        cmd = f"/compact {extra}" if extra else "/compact"
        res = self.prompt(cmd, timeout=timeout)
        return {"ok": True, "command": cmd, "result": res}

    def steer(
        self,
        text: str,
        *,
        interrupt: bool = False,
        attachments: list[dict[str, Any]] | None = None,
        timeout: float = 600.0,
    ) -> dict[str, Any]:
        """Cancel active ACP prompt (if busy or requested) and send a steering prompt."""
        cancelled = False
        if self._busy or interrupt:
            self.cancel()
            cancelled = True
        res = self.prompt(text, attachments=attachments, timeout=timeout)
        return {"ok": True, "mode": "cancel_and_send", "cancelled": cancelled, "result": res}

    def prompt(
        self,
        text: str,
        *,
        attachments: list[dict[str, Any]] | None = None,
        timeout: float = 600.0,
    ) -> dict[str, Any]:
        """Run a prompt turn and emit a normalized ``turn_end`` event when finished."""
        if not self.session_id:
            raise AcpError("AcpSession has not been started")
        with self._lock:
            self._busy = True
        try:
            try:
                res = self.client.session_prompt(
                    self.session_id,
                    text,
                    attachments=attachments,
                    timeout=timeout,
                )
            except AcpError as exc:
                notice_fields = classify_acp_error(exc, code=exc.code)
                if notice_fields is not None:
                    self._handle_client_event(
                        make_event(
                            "notice",
                            session_id=self.session_id,
                            seq=self.client._next_seq(),
                            provider=self.provider,
                            **notice_fields,
                        )
                    )
                raise
            stop_reason = str(res.get("stopReason") or "end_turn")
            if stop_reason.lower() in ("quota_exceeded", "rate_limited", "usage_limit", "resource_exhausted"):
                notice_fields = classify_acp_error(
                    str(res.get("error") or res.get("message") or stop_reason),
                    code=429,
                )
                if notice_fields is not None:
                    self._handle_client_event(
                        make_event(
                            "notice",
                            session_id=self.session_id,
                            seq=self.client._next_seq(),
                            provider=self.provider,
                            **notice_fields,
                        )
                    )
            if isinstance(res.get("usage"), dict):
                usage = res["usage"]
                in_tok = _normalize_int_token(usage.get("inputTokens", usage.get("input_tokens")))
                out_tok = _normalize_int_token(usage.get("outputTokens", usage.get("output_tokens")))
                cache_read = _normalize_int_token(
                    usage.get(
                        "cachedReadTokens",
                        usage.get("cacheReadTokens", usage.get("cache_read_tokens")),
                    )
                )
                total_tok = _normalize_int_token(usage.get("totalTokens", usage.get("total_tokens")))
                used = res.get("used", usage.get("used"))
                size = res.get("size", usage.get("size"))
                self._handle_client_event(
                    make_event(
                        "usage",
                        session_id=self.session_id,
                        seq=self.client._next_seq(),
                        provider=self.provider,
                        input_tokens=in_tok if in_tok is not None else 0,
                        output_tokens=out_tok if out_tok is not None else 0,
                        cache_read_tokens=cache_read,
                        total_tokens=total_tok,
                        used=used,
                        size=size,
                        context_pct=_compute_context_pct(used, size),
                        usage=usage,
                    )
                )
            self._handle_client_event(
                make_event(
                    "turn_end",
                    session_id=self.session_id,
                    seq=self.client._next_seq(),
                    provider=self.provider,
                    stop_reason=stop_reason,
                )
            )
            return res
        finally:
            with self._lock:
                self._busy = False

    def cancel(self, *, force: bool = False) -> None:
        if self.session_id:
            self.client.session_cancel(self.session_id)
        if force and self.client._proc is not None and self.client._proc.poll() is None:
            try:
                self.client._proc.send_signal(signal.SIGINT)
            except (ProcessLookupError, OSError):
                pass

    def respond_permission(
        self,
        request_id: str,
        decision: str = "",
        *,
        option_id: str = "",
        outcome: dict[str, Any] | None = None,
        feedback: str = "",
        answers: dict[str, Any] | None = None,
        interrupt: bool = False,
    ) -> bool:
        return self.client.respond_permission(
            request_id,
            decision,
            option_id=option_id,
            outcome=outcome,
            feedback=feedback,
            answers=answers,
            interrupt=interrupt,
        )

    def close(self) -> None:
        if self.session_id and self.client.alive:
            self.client.session_close(self.session_id, timeout=2.0)
        self.client.close()


def probe_agy_acp(binary: str = "agy", timeout: float = 10.0) -> dict[str, Any]:
    """Quick capability probe for ``agy acp --stdio`` (or another ACP binary)."""
    resolved = shutil.which(binary) if not os.path.isabs(binary) else (binary if os.path.isfile(binary) else None)
    if not resolved:
        return {
            "available": False,
            "version": "",
            "agent": {},
            "protocol_version": None,
            "capabilities": {},
            "error": f"binary not found: {binary}",
        }

    client = AcpClient([resolved, "acp", "--stdio"])
    try:
        client.start()
        res = client.initialize(timeout=timeout)
        info = res.get("agentInfo") if isinstance(res.get("agentInfo"), dict) else {}
        return {
            "available": True,
            "version": str(info.get("version") or ""),
            "agent": dict(info),
            "protocol_version": res.get("protocolVersion"),
            "capabilities": dict(res.get("agentCapabilities") or {}),
            "auth_methods": list(res.get("authMethods") or []),
            "error": "",
        }
    except Exception as exc:
        return {
            "available": False,
            "version": "",
            "agent": {},
            "protocol_version": None,
            "capabilities": {},
            "error": str(exc),
        }
    finally:
        client.close()
