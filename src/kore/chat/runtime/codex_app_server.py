"""Pure-stdlib JSON-RPC 2.0 over stdio runtime for Codex native ``app-server``.

Drives ``codex app-server`` (newline-delimited JSON-RPC 2.0 on stdio) and handles:
- Handshake (``initialize`` + ``initialized``, ``thread/start``, ``thread/resume``,
  ``thread/fork``)
- Turn execution & interruption (``turn/start``, ``turn/interrupt``)
- Bidirectional server-initiated JSON-RPC requests:
  - ``item/commandExecution/requestApproval``
  - ``item/fileChange/requestApproval``
  - ``item/tool/requestUserInput``
- Translation of Codex app-server notifications into normalized Kore
  ``ChatEvent`` v1 dicts.
"""
from __future__ import annotations

import collections
import dataclasses
import difflib
import json
import os
import re
import shlex
import shutil
import signal
import subprocess
import threading
from typing import Any, Callable

from ..events import make_event

_WS_RE = re.compile(r"\s+")
_QUOTA_ERROR_RE = re.compile(
    r"(?:usage[_\s-]?limit|rate[_\s-]?limit|quota|too many requests|code\s*429|\b429\b|"
    r"insufficient[_\s-]?quota|credit balance|overloaded|usageLimitExceeded|RESOURCE_EXHAUSTED)",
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

_APPROVAL_OPTIONS: tuple[dict[str, Any], ...] = (
    {
        "id": "accept",
        "optionId": "accept",
        "label": "Allow once",
        "name": "Allow once",
        "kind": "allow_once",
    },
    {
        "id": "acceptForSession",
        "optionId": "acceptForSession",
        "label": "Allow for session",
        "name": "Allow for session",
        "kind": "allow_always",
    },
    {
        "id": "decline",
        "optionId": "decline",
        "label": "Decline",
        "name": "Decline",
        "kind": "reject_once",
    },
    {
        "id": "cancel",
        "optionId": "cancel",
        "label": "Cancel turn",
        "name": "Cancel turn",
        "kind": "reject_always",
    },
)


class CodexAppServerError(RuntimeError):
    """Base error raised by the Codex App-Server JSON-RPC client."""

    def __init__(self, message: str, *, code: int | None = None, data: Any = None) -> None:
        super().__init__(message)
        self.code = code
        self.data = data


class CodexAppServerTimeoutError(CodexAppServerError):
    """Raised when a Codex App-Server JSON-RPC call exceeds its timeout."""


class CodexAppServerClosedError(CodexAppServerError):
    """Raised when the Codex App-Server transport closes while a request is in flight."""


@dataclasses.dataclass
class _PendingRpc:
    event: threading.Event
    result: Any = None
    error: dict[str, Any] | None = None
    closed: bool = False


@dataclasses.dataclass
class _PendingServerRequest:
    request_id: str
    rpc_id: Any
    method: str
    thread_id: str
    turn_id: str
    item_id: str
    kind: str  # "approval" or "user_input"
    params: dict[str, Any]
    options: list[dict[str, Any]]
    questions: list[dict[str, Any]]
    event: threading.Event
    response: dict[str, Any] | None = None


def _one_line(text: str, max_len: int = 120) -> str:
    flat = _WS_RE.sub(" ", text or "").strip()
    return (flat[: max_len - 1] + "…") if len(flat) > max_len else flat


def _parse_int_opt(val: Any) -> int | None:
    if isinstance(val, bool) or val is None:
        return None
    if isinstance(val, int):
        return val
    if isinstance(val, float):
        return int(round(val))
    if isinstance(val, str):
        try:
            return int(val.strip())
        except ValueError:
            return None
    return None


def _duration_to_ms(val: Any) -> int | None:
    if isinstance(val, bool) or val is None:
        return None
    if isinstance(val, (int, float)):
        return max(0, int(round(val)))
    if isinstance(val, dict):
        secs = val.get("secs")
        nanos = val.get("nanos")
        if isinstance(secs, (int, float)) or isinstance(nanos, (int, float)):
            return max(0, int(round(float(secs or 0) * 1000.0 + float(nanos or 0) / 1_000_000.0)))
    return None


def _extract_text(value: Any) -> str:
    """Extract displayable text from Codex content blocks, lists, dicts, or strings."""
    if value is None:
        return ""
    if isinstance(value, str):
        return value
    if isinstance(value, list):
        parts: list[str] = []
        for item in value:
            txt = _extract_text(item)
            if txt:
                parts.append(txt)
        return "\n".join(parts)
    if isinstance(value, dict):
        for key in ("text", "delta", "output", "message", "content"):
            v = value.get(key)
            if isinstance(v, str) and v:
                return v
            if isinstance(v, list):
                joined = _extract_text(v)
                if joined:
                    return joined
        try:
            return json.dumps(value, ensure_ascii=False)
        except (TypeError, ValueError):
            return str(value)
    return str(value)


def _format_command(cmd: Any) -> str:
    if isinstance(cmd, str):
        return cmd
    if isinstance(cmd, list):
        return shlex.join(str(x) for x in cmd)
    return ""


def _make_unified_diff(path: str, old_text: str, new_text: str) -> str:
    label = path or "file"
    old_lines = (old_text or "").splitlines(keepends=True)
    new_lines = (new_text or "").splitlines(keepends=True)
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


def _normalize_change_kind(raw_kind: Any) -> tuple[str, str]:
    """Return ``(normalized_kind, move_path)`` from a Codex PatchChangeKind dict or string."""
    move_path = ""
    if isinstance(raw_kind, dict):
        move_path = str(raw_kind.get("move_path") or raw_kind.get("movePath") or "").strip()
        raw_kind = raw_kind.get("type") or raw_kind.get("kind") or ""
    k = str(raw_kind or "").strip().lower()
    if k in ("add", "added", "create", "created", "new"):
        return "create", move_path
    if k in ("delete", "deleted", "remove", "removed"):
        return "delete", move_path
    return "edit", move_path


def _format_change_diff(
    path: str,
    kind: str,
    *,
    diff_text: str = "",
    old_text: str | None = None,
    new_text: str | None = None,
    content: str = "",
    old_path: str = "",
) -> str:
    label = path or "file"
    src_label = old_path or label
    raw = (diff_text or "").strip("\n")
    if raw:
        if raw.startswith(("--- ", "diff ")):
            return raw
        from_hdr = "/dev/null" if kind == "create" else f"a/{src_label}"
        to_hdr = "/dev/null" if kind == "delete" else f"b/{label}"
        return f"--- {from_hdr}\n+++ {to_hdr}\n{raw}"

    if old_text is not None or new_text is not None:
        return _make_unified_diff(label, old_text or "", new_text or "")

    lines = content.splitlines() if content else []
    if kind == "create" and lines:
        return "\n".join(
            ["--- /dev/null", f"+++ b/{label}", f"@@ -0,0 +1,{len(lines)} @@", *(f"+{ln}" for ln in lines)]
        )
    if kind == "delete" and lines:
        return "\n".join(
            [f"--- a/{src_label}", "+++ /dev/null", f"@@ -1,{len(lines)} +0,0 @@", *(f"-{ln}" for ln in lines)]
        )
    return ""


def _extract_file_changes(changes: Any) -> list[dict[str, Any]]:
    """Normalize Codex ``fileChange.changes`` list or map into ``{path, kind, diff}`` dicts."""
    out: list[dict[str, Any]] = []
    if isinstance(changes, list):
        for entry in changes:
            if not isinstance(entry, dict):
                continue
            orig_path = str(entry.get("path") or entry.get("file_path") or "").strip()
            if not orig_path:
                continue
            fc_kind, move_path = _normalize_change_kind(entry.get("kind") or entry.get("type"))
            if not move_path:
                move_path = str(
                    entry.get("move_path") or entry.get("movePath") or entry.get("new_path") or ""
                ).strip()
            target_path = move_path or orig_path
            old_val = entry.get("oldText") if "oldText" in entry else entry.get("old_text")
            new_val = entry.get("newText") if "newText" in entry else entry.get("new_text")
            diff = _format_change_diff(
                target_path,
                fc_kind,
                diff_text=str(entry.get("diff") or entry.get("unified_diff") or entry.get("patch") or ""),
                old_text=str(old_val) if old_val is not None else None,
                new_text=str(new_val) if new_val is not None else None,
                content=str(entry.get("content") or ""),
                old_path=orig_path,
            )
            out.append({"path": target_path, "kind": fc_kind, "diff": diff})
    elif isinstance(changes, dict):
        for orig_path, detail in changes.items():
            if not isinstance(orig_path, str) or not orig_path.strip():
                continue
            if isinstance(detail, dict):
                fc_kind, move_path = _normalize_change_kind(detail.get("kind") or detail.get("type"))
                if not move_path:
                    move_path = str(
                        detail.get("move_path") or detail.get("movePath") or detail.get("new_path") or ""
                    ).strip()
                target_path = move_path or orig_path
                old_val = detail.get("oldText") if "oldText" in detail else detail.get("old_text")
                new_val = detail.get("newText") if "newText" in detail else detail.get("new_text")
                diff = _format_change_diff(
                    target_path,
                    fc_kind,
                    diff_text=str(detail.get("diff") or detail.get("unified_diff") or detail.get("patch") or ""),
                    old_text=str(old_val) if old_val is not None else None,
                    new_text=str(new_val) if new_val is not None else None,
                    content=str(detail.get("content") or ""),
                    old_path=orig_path,
                )
                out.append({"path": target_path, "kind": fc_kind, "diff": diff})
            elif isinstance(detail, str):
                fc_kind, _ = _normalize_change_kind(detail)
                out.append({"path": orig_path, "kind": fc_kind, "diff": ""})
    return out


def _normalize_plan_steps(raw_plan: Any) -> list[dict[str, Any]]:
    """Normalize Codex ``turn/plan/updated`` steps into ChatEvent v1 ``task_list`` items."""
    if not isinstance(raw_plan, list):
        return []
    tasks: list[dict[str, Any]] = []
    for entry in raw_plan:
        if not isinstance(entry, dict):
            continue
        content = str(
            entry.get("step") or entry.get("content") or entry.get("title") or entry.get("description") or ""
        ).strip()
        if not content:
            continue
        raw_st = str(entry.get("status") or "").strip().lower()
        if raw_st in ("completed", "done", "finished"):
            status = "completed"
        elif raw_st in ("inprogress", "in_progress", "running", "active", "working"):
            status = "in_progress"
        else:
            status = "pending"
        item: dict[str, Any] = {"content": content, "status": status}
        tid = entry.get("id")
        if tid is not None and str(tid).strip():
            item["id"] = str(tid).strip()
        tasks.append(item)
    return tasks


def _normalize_agent_state(raw_status: Any, *, default: str = "working") -> tuple[str, str]:
    """Normalize Codex subagent status (string or dict) into ``(state, message)``."""
    if isinstance(raw_status, str):
        s = raw_status.strip().lower()
        if s in ("completed", "done", "finished", "succeeded", "success"):
            return "completed", ""
        if s in ("failed", "error", "errored"):
            return "failed", ""
        if s in ("interrupted", "stopped", "cancelled", "canceled", "closed", "shutdown", "killed"):
            return "stopped", ""
        if s in ("idle", "waiting"):
            return "idle", ""
        if s in ("inprogress", "in_progress", "working", "running", "started", "pending", "pendinginit"):
            return "working", ""
        return default, ""
    if isinstance(raw_status, dict):
        st, _ = _normalize_agent_state(
            raw_status.get("status") if "status" in raw_status else raw_status.get("state"),
            default=default,
        )
        msg = str(
            raw_status.get("message")
            or raw_status.get("result")
            or raw_status.get("output")
            or raw_status.get("error")
            or ""
        ).strip()
        return st, msg
    return default, ""


def _agent_label_from_path(agent_path: str, fallback: str = "Subagent") -> str:
    cleaned = (agent_path or "").strip().strip("/")
    if not cleaned:
        return fallback
    tail = cleaned.split("/")[-1].strip()
    return _one_line(tail or cleaned, 100)


def _extract_web_results(data: Any) -> list[dict[str, Any]]:
    raw_list: list[Any] = []
    if isinstance(data, list):
        raw_list = data
    elif isinstance(data, dict):
        for key in ("results", "web_results", "sources", "items", "citations"):
            v = data.get(key)
            if isinstance(v, list) and v:
                raw_list = v
                break
        if not raw_list and isinstance(data.get("action"), dict):
            return _extract_web_results(data["action"])

    out: list[dict[str, Any]] = []
    seen: set[str] = set()
    for item in raw_list:
        if not isinstance(item, dict):
            continue
        url = str(item.get("url") or item.get("uri") or item.get("link") or "").strip()
        if not url or url in seen:
            continue
        seen.add(url)
        entry: dict[str, Any] = {
            "title": str(item.get("title") or item.get("name") or url).strip(),
            "url": url,
        }
        snippet = str(item.get("snippet") or item.get("description") or item.get("summary") or "").strip()
        if snippet:
            entry["snippet"] = snippet[:300]
        out.append(entry)
    return out


def classify_codex_error(
    err: Any,
    *,
    code: Any = None,
    codex_error_info: Any = None,
) -> dict[str, Any] | None:
    """Classify 429/rate-limit/quota errors into ``notice(kind='usage_limit')`` kwargs."""
    msg = str(err or "").strip()
    info_str = ""
    if isinstance(codex_error_info, str):
        info_str = codex_error_info
    elif isinstance(codex_error_info, dict):
        try:
            info_str = json.dumps(codex_error_info, ensure_ascii=False)
        except (TypeError, ValueError):
            info_str = str(codex_error_info)

    code_int = _parse_int_opt(code)
    is_limit = (
        code_int in (429, -32029)
        or bool(_QUOTA_ERROR_RE.search(msg))
        or bool(_QUOTA_ERROR_RE.search(info_str))
    )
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


def _normalize_user_input_questions(raw_questions: Any) -> list[dict[str, Any]]:
    """Normalize ``item/tool/requestUserInput`` questions into ChatEvent ``question`` specs."""
    if not isinstance(raw_questions, list):
        return []
    out: list[dict[str, Any]] = []
    for idx, q in enumerate(raw_questions):
        if not isinstance(q, dict):
            continue
        qid = str(q.get("id") or f"q-{idx + 1}").strip()
        text = str(q.get("question") or q.get("prompt") or q.get("header") or "").strip()
        if not text:
            continue
        header = str(q.get("header") or "").strip()
        raw_opts = q.get("options")
        opts: list[dict[str, Any]] = []
        if isinstance(raw_opts, list):
            for opt in raw_opts:
                if isinstance(opt, str) and opt.strip():
                    opts.append({"label": opt.strip()})
                elif isinstance(opt, dict):
                    lbl = str(opt.get("label") or opt.get("name") or opt.get("value") or "").strip()
                    if not lbl:
                        continue
                    item: dict[str, Any] = {"label": lbl}
                    desc = opt.get("description")
                    if isinstance(desc, str) and desc.strip():
                        item["description"] = desc.strip()
                    opts.append(item)
        spec: dict[str, Any] = {
            "id": qid,
            "question": text,
            "multi_select": bool(q.get("multi_select") or q.get("multiSelect") or q.get("is_multi_select")),
            "options": opts,
        }
        if header:
            spec["header"] = header
        if q.get("isOther") is True or q.get("is_other") is True:
            spec["is_other"] = True
        if q.get("isSecret") is True or q.get("is_secret") is True:
            spec["is_secret"] = True
        out.append(spec)
    return out


def _resolve_approval_decision(decision: str = "", option_id: str = "") -> str:
    """Map UI/caller permission decisions to Codex wire decisions."""
    raw = (option_id or decision or "").strip()
    norm = raw.lower().replace("-", "_")
    if norm in ("accept", "allow", "allow_once", "approve", "approved", "yes", "ok"):
        return "accept"
    if norm in (
        "acceptforsession",
        "accept_for_session",
        "acceptalways",
        "accept_always",
        "allow_always",
        "approve_always",
        "always",
    ):
        return "acceptForSession"
    if norm in ("cancel", "cancelled", "canceled", "abort", "reject_always"):
        return "cancel"
    if norm in ("decline", "deny", "denied", "reject", "reject_once", "no"):
        return "decline"
    if raw in ("accept", "acceptForSession", "decline", "cancel"):
        return raw
    return "decline"


def _build_user_input_response(
    questions: list[dict[str, Any]],
    *,
    decision: str = "",
    option_id: str = "",
    feedback: str = "",
    answers: dict[str, Any] | None = None,
) -> dict[str, Any]:
    """Build a Codex ``ToolRequestUserInputResponse`` (``{"answers": {id: {"answers": [...]}}}``)."""
    formatted: dict[str, dict[str, list[str]]] = {}
    if isinstance(answers, dict) and answers:
        for qid, val in answers.items():
            key = str(qid)
            if isinstance(val, dict) and isinstance(val.get("answers"), list):
                formatted[key] = {"answers": [str(x) for x in val["answers"]]}
            elif isinstance(val, list):
                formatted[key] = {"answers": [str(x) for x in val]}
            elif val is not None:
                formatted[key] = {"answers": [str(val)]}
        return {"answers": formatted}

    chosen = (feedback or option_id or decision or "").strip()
    if chosen and chosen.lower() not in ("cancel", "cancelled", "canceled", "decline", "deny"):
        if questions:
            qid = str(questions[0].get("id") or "q-1")
            formatted[qid] = {"answers": [chosen]}
        else:
            formatted["default"] = {"answers": [chosen]}
    return {"answers": formatted}


CODEX_DEFAULT_MODELS: tuple[str, ...] = (
    "gpt-5.3-codex",
    "gpt-5.2-codex",
    "o3",
)


def _build_turn_input(text: str, attachments: list[dict[str, Any]] | None = None) -> list[dict[str, Any]]:
    """Build Codex ``turn/start`` ``input`` array from text and optional attachments."""
    blocks: list[dict[str, Any]] = []
    if text:
        blocks.append({"type": "text", "text": text})
    for att in attachments or []:
        if not isinstance(att, dict):
            continue
        atype = str(att.get("type") or "")
        mime = str(att.get("mimeType") or att.get("mime_type") or "").strip().lower()
        if atype in ("text", "image", "localImage", "skill", "mention"):
            blocks.append(dict(att))
        elif "path" in att:
            fpath = str(att["path"])
            if atype == "file" or (mime and not mime.startswith("image/")):
                blocks.append({"type": "text", "text": f"[file: {fpath}]"})
            else:
                blocks.append({"type": "localImage", "path": fpath})
        elif "url" in att:
            blocks.append({"type": "image", "url": str(att["url"])})
        elif "text" in att:
            blocks.append({"type": "text", "text": str(att["text"])})
    if not blocks:
        blocks.append({"type": "text", "text": ""})
    return blocks


def map_codex_runtime_mode(mode: str) -> tuple[str, str]:
    """Map canonical T3 RuntimeMode (or legacy mode) to ``(approvalPolicy, sandbox)``."""
    raw = (mode or "").strip()
    if not raw:
        return "", ""
    low = raw.lower().replace("_", "-")
    if low in ("full-access", "full-auto", "bypasspermissions", "bypass", "yolo", "never", "auto-approve"):
        return "never", "danger-full-access"
    if low in ("auto", "on-failure"):
        return "on-failure", "workspace-write"
    if low in ("auto-accept-edits", "auto-edit", "acceptedits", "accept-edits"):
        return "on-request", "workspace-write"
    if low in ("approval-required", "suggest", "default", "ask", "interactive", "on-request"):
        return "on-request", "workspace-write"
    if low == "untrusted":
        return "untrusted", "read-only"
    return raw, ""


def _build_sandbox_policy(sandbox: str | dict[str, Any] | None) -> dict[str, Any] | None:
    if isinstance(sandbox, dict):
        return dict(sandbox)
    raw = str(sandbox or "").strip()
    if not raw:
        return None
    low = raw.lower().replace("_", "-")
    if low in ("danger-full-access", "dangerfullaccess", "full-access"):
        return {"type": "dangerFullAccess"}
    if low in ("workspace-write", "workspacewrite"):
        return {"type": "workspaceWrite"}
    if low in ("read-only", "readonly"):
        return {"type": "readOnly"}
    return {"type": raw}


def _map_approval_policy(permission_mode: str) -> str:
    """Map generic Kore permission mode strings to Codex ``approvalPolicy`` values."""
    policy, _ = map_codex_runtime_mode(permission_mode)
    return policy


def _translate_item_started(
    item: dict[str, Any],
    *,
    sid: str,
    provider: str,
    seq_fn: Callable[[], int],
) -> list[dict[str, Any]]:
    itype = str(item.get("type") or "")
    item_id = str(item.get("id") or "")
    events: list[dict[str, Any]] = []

    if itype == "commandExecution":
        cmd_str = _format_command(item.get("command"))
        cwd = str(item.get("cwd") or "").strip()
        tool_input: dict[str, Any] = {"command": cmd_str}
        if cwd:
            tool_input["cwd"] = cwd
        events.append(
            make_event(
                "tool_start",
                session_id=sid,
                seq=seq_fn(),
                provider=provider,
                tool_id=item_id,
                tool_call_id=item_id,
                name="commandExecution",
                tool="commandExecution",
                kind="execute",
                summary=_one_line(cmd_str) or None,
                status="running",
                input=tool_input,
            )
        )
    elif itype == "fileChange":
        changes = _extract_file_changes(item.get("changes"))
        paths = [c["path"] for c in changes if c.get("path")]
        summary = _one_line(", ".join(paths)) if paths else "fileChange"
        events.append(
            make_event(
                "tool_start",
                session_id=sid,
                seq=seq_fn(),
                provider=provider,
                tool_id=item_id,
                tool_call_id=item_id,
                name="fileChange",
                tool="fileChange",
                kind="edit",
                summary=summary or None,
                status="running",
                input={"paths": paths} if paths else None,
            )
        )
    elif itype == "mcpToolCall":
        server = str(item.get("server") or "").strip()
        tool_name = str(item.get("tool") or "mcpToolCall").strip()
        full_name = f"mcp__{server}__{tool_name}" if server else tool_name
        args = item.get("arguments")
        events.append(
            make_event(
                "tool_start",
                session_id=sid,
                seq=seq_fn(),
                provider=provider,
                tool_id=item_id,
                tool_call_id=item_id,
                name=full_name,
                tool=full_name,
                mcp_server=server or None,
                kind="mcp",
                summary=_one_line(tool_name) or None,
                status="running",
                input=args,
            )
        )
    elif itype == "dynamicToolCall":
        tool_name = str(item.get("tool") or "tool").strip()
        events.append(
            make_event(
                "tool_start",
                session_id=sid,
                seq=seq_fn(),
                provider=provider,
                tool_id=item_id,
                tool_call_id=item_id,
                name=tool_name,
                tool=tool_name,
                status="running",
                input=item.get("arguments"),
            )
        )
    elif itype == "webSearch":
        query = str(item.get("query") or "").strip()
        events.append(
            make_event(
                "tool_start",
                session_id=sid,
                seq=seq_fn(),
                provider=provider,
                tool_id=item_id,
                tool_call_id=item_id,
                name="webSearch",
                tool="webSearch",
                kind="search",
                summary=_one_line(query) or None,
                status="running",
                input={"query": query} if query else None,
            )
        )
    elif itype == "collabAgentToolCall":
        receivers = item.get("receiverThreadIds")
        agent_states = item.get("agentsStates") if isinstance(item.get("agentsStates"), dict) else {}
        agent_ids: list[str] = []
        if isinstance(receivers, list):
            for r in receivers:
                if isinstance(r, str) and r.strip() and r not in agent_ids:
                    agent_ids.append(r.strip())
        for aid in agent_states.keys():
            if isinstance(aid, str) and aid.strip() and aid not in agent_ids:
                agent_ids.append(aid.strip())
        if not agent_ids:
            agent_ids = [item_id or "subagent"]

        prompt = str(item.get("prompt") or "").strip() or None
        agent_type = str(item.get("tool") or "").strip() or None
        model = str(item.get("model") or "").strip() or None
        sender_id = str(item.get("senderThreadId") or sid or "").strip() or None

        for aid in agent_ids:
            raw_st = agent_states.get(aid)
            st, detail = _normalize_agent_state(raw_st, default="working")
            label = _one_line(prompt or aid[:12] or "Subagent", 100)
            events.append(
                make_event(
                    "subagent_update",
                    session_id=sid,
                    seq=seq_fn(),
                    provider=provider,
                    agent_id=aid,
                    parent_agent_id=sender_id,
                    tool_id=item_id or None,
                    label=label,
                    agent_type=agent_type,
                    model=model,
                    state=st,
                    description=prompt,
                    summary=detail or None,
                    has_transcript=True,
                )
            )
    elif itype == "subAgentActivity":
        agent_id = str(item.get("agentThreadId") or item_id or "").strip()
        if agent_id:
            label = _agent_label_from_path(str(item.get("agentPath") or ""), fallback=agent_id[:12] or "Subagent")
            events.append(
                make_event(
                    "subagent_update",
                    session_id=sid,
                    seq=seq_fn(),
                    provider=provider,
                    agent_id=agent_id,
                    parent_agent_id=sid or None,
                    tool_id=item_id or None,
                    label=label,
                    model=str(item.get("model") or "").strip() or None,
                    state="working",
                    current_tool=str(item.get("kind") or "").strip() or None,
                    has_transcript=True,
                )
            )

    return events


def _translate_item_completed(
    item: dict[str, Any],
    *,
    sid: str,
    provider: str,
    seq_fn: Callable[[], int],
) -> list[dict[str, Any]]:
    itype = str(item.get("type") or "")
    item_id = str(item.get("id") or "")
    events: list[dict[str, Any]] = []

    if itype == "agentMessage":
        text = str(item.get("text") or _extract_text(item.get("content")) or "")
        events.append(
            make_event(
                "assistant_message",
                session_id=sid,
                seq=seq_fn(),
                provider=provider,
                text=text,
                message_id=item_id or None,
            )
        )
    elif itype == "reasoning":
        parts: list[str] = []
        summary_val = _extract_text(item.get("summary"))
        content_val = _extract_text(item.get("content"))
        text_val = str(item.get("text") or "")
        if summary_val:
            parts.append(summary_val)
        if content_val and content_val != summary_val:
            parts.append(content_val)
        if not parts and text_val:
            parts.append(text_val)
        full_reasoning = "\n".join(p for p in parts if p)
        if full_reasoning:
            events.append(
                make_event(
                    "thinking",
                    session_id=sid,
                    seq=seq_fn(),
                    provider=provider,
                    text=full_reasoning,
                    delta=False,
                    item_id=item_id or None,
                )
            )
    elif itype == "commandExecution":
        exit_code = _parse_int_opt(item.get("exitCode") if "exitCode" in item else item.get("exit_code"))
        duration_ms = _duration_to_ms(item.get("durationMs") if "durationMs" in item else item.get("duration_ms"))
        status = str(item.get("status") or "completed")
        status_low = status.lower()
        is_error = status_low in ("failed", "declined", "error") or (
            exit_code is not None and exit_code != 0
        )
        if "aggregatedOutput" in item and item.get("aggregatedOutput") is not None:
            output = str(item.get("aggregatedOutput"))
        elif "output" in item and item.get("output") is not None:
            output = _extract_text(item.get("output"))
        else:
            out_parts = [
                str(item[k]) for k in ("stdout", "stderr") if isinstance(item.get(k), str) and item.get(k)
            ]
            output = "\n".join(out_parts)
        events.append(
            make_event(
                "tool_result",
                session_id=sid,
                seq=seq_fn(),
                provider=provider,
                tool_id=item_id,
                tool_call_id=item_id,
                name="commandExecution",
                tool="commandExecution",
                status=status,
                output=output,
                exit_code=exit_code,
                duration_ms=duration_ms,
                is_error=is_error,
            )
        )
    elif itype == "fileChange":
        status = str(item.get("status") or "completed")
        is_error = status.lower() in ("failed", "declined", "error")
        changes = _extract_file_changes(item.get("changes"))
        paths = [c["path"] for c in changes if c.get("path")]
        events.append(
            make_event(
                "tool_result",
                session_id=sid,
                seq=seq_fn(),
                provider=provider,
                tool_id=item_id,
                tool_call_id=item_id,
                name="fileChange",
                tool="fileChange",
                status=status,
                output=", ".join(paths) if paths else status,
                is_error=is_error,
            )
        )
        for ch in changes:
            events.append(
                make_event(
                    "file_change",
                    session_id=sid,
                    seq=seq_fn(),
                    provider=provider,
                    path=ch["path"],
                    tool_id=item_id,
                    tool_call_id=item_id,
                    kind=ch["kind"],
                    action=ch["kind"],
                    diff=ch["diff"],
                )
            )
    elif itype == "mcpToolCall":
        server = str(item.get("server") or "").strip()
        tool_name = str(item.get("tool") or "mcpToolCall").strip()
        full_name = f"mcp__{server}__{tool_name}" if server else tool_name
        status = str(item.get("status") or "completed")
        duration_ms = _duration_to_ms(item.get("durationMs") if "durationMs" in item else item.get("duration_ms"))
        err = item.get("error")
        is_error = status.lower() in ("failed", "error") or bool(err)
        output = _extract_text(err) if err else _extract_text(item.get("result"))
        events.append(
            make_event(
                "tool_result",
                session_id=sid,
                seq=seq_fn(),
                provider=provider,
                tool_id=item_id,
                tool_call_id=item_id,
                name=full_name,
                tool=full_name,
                mcp_server=server or None,
                status=status,
                output=output,
                duration_ms=duration_ms,
                is_error=is_error,
            )
        )
    elif itype == "dynamicToolCall":
        tool_name = str(item.get("tool") or "tool").strip()
        status = str(item.get("status") or "completed")
        duration_ms = _duration_to_ms(item.get("durationMs") if "durationMs" in item else item.get("duration_ms"))
        is_error = status.lower() in ("failed", "error") or item.get("success") is False
        output = _extract_text(item.get("contentItems") or item.get("result") or item.get("output"))
        events.append(
            make_event(
                "tool_result",
                session_id=sid,
                seq=seq_fn(),
                provider=provider,
                tool_id=item_id,
                tool_call_id=item_id,
                name=tool_name,
                tool=tool_name,
                status=status,
                output=output,
                duration_ms=duration_ms,
                is_error=is_error,
            )
        )
    elif itype == "webSearch":
        query = str(item.get("query") or "").strip()
        web_results = _extract_web_results(item.get("results") or item.get("action"))
        events.append(
            make_event(
                "tool_result",
                session_id=sid,
                seq=seq_fn(),
                provider=provider,
                tool_id=item_id,
                tool_call_id=item_id,
                name="webSearch",
                tool="webSearch",
                status="completed",
                output=query,
                web_results=web_results or None,
                is_error=False,
            )
        )
    elif itype == "plan":
        plan_text = str(item.get("text") or "").strip()
        title = str(item.get("title") or "").strip() or "执行计划"
        events.append(
            make_event(
                "plan_review",
                session_id=sid,
                seq=seq_fn(),
                provider=provider,
                tool_id=item_id or None,
                title=title,
                plan_text=plan_text or None,
                interaction_mode="plan",
                actionable=True,
                status="pending",
            )
        )
    elif itype == "collabAgentToolCall":
        receivers = item.get("receiverThreadIds")
        agent_states = item.get("agentsStates") if isinstance(item.get("agentsStates"), dict) else {}
        agent_ids: list[str] = []
        if isinstance(receivers, list):
            for r in receivers:
                if isinstance(r, str) and r.strip() and r not in agent_ids:
                    agent_ids.append(r.strip())
        for aid in agent_states.keys():
            if isinstance(aid, str) and aid.strip() and aid not in agent_ids:
                agent_ids.append(aid.strip())
        if not agent_ids:
            agent_ids = [item_id or "subagent"]

        prompt = str(item.get("prompt") or "").strip() or None
        agent_type = str(item.get("tool") or "").strip() or None
        model = str(item.get("model") or "").strip() or None
        sender_id = str(item.get("senderThreadId") or sid or "").strip() or None
        fallback_st, _ = _normalize_agent_state(item.get("status"), default="completed")

        for aid in agent_ids:
            raw_st = agent_states.get(aid)
            st, msg = _normalize_agent_state(raw_st, default=fallback_st) if raw_st is not None else (fallback_st, "")
            label = _one_line(prompt or aid[:12] or "Subagent", 100)
            events.append(
                make_event(
                    "subagent_update",
                    session_id=sid,
                    seq=seq_fn(),
                    provider=provider,
                    agent_id=aid,
                    parent_agent_id=sender_id,
                    tool_id=item_id or None,
                    label=label,
                    agent_type=agent_type,
                    model=model,
                    state=st,
                    description=prompt,
                    summary=_one_line(msg, 160) if msg else None,
                    result=msg[:4000] if msg else None,
                    has_transcript=True,
                )
            )
    elif itype == "subAgentActivity":
        agent_id = str(item.get("agentThreadId") or item_id or "").strip()
        if agent_id:
            label = _agent_label_from_path(str(item.get("agentPath") or ""), fallback=agent_id[:12] or "Subagent")
            st, msg = _normalize_agent_state(item.get("status") or item.get("state"), default="completed")
            events.append(
                make_event(
                    "subagent_update",
                    session_id=sid,
                    seq=seq_fn(),
                    provider=provider,
                    agent_id=agent_id,
                    parent_agent_id=sid or None,
                    tool_id=item_id or None,
                    label=label,
                    model=str(item.get("model") or "").strip() or None,
                    state=st,
                    current_tool=str(item.get("kind") or "").strip() or None,
                    summary=_one_line(msg, 160) if msg else None,
                    result=msg[:4000] if msg else None,
                    has_transcript=True,
                )
            )
    elif itype == "contextCompaction":
        events.append(
            make_event(
                "notice",
                session_id=sid,
                seq=seq_fn(),
                provider=provider,
                kind="compaction",
                label="上下文已压缩",
                tone="info",
            )
        )

    return events


def translate_codex_notification(
    method: str,
    params: dict[str, Any],
    *,
    provider: str = "codex",
    session_id: str = "",
    seq_fn: Callable[[], int] | None = None,
) -> list[dict[str, Any]]:
    """Translate a Codex App-Server JSON-RPC notification into ChatEvent v1 dicts."""
    if not isinstance(params, dict):
        params = {}
    sid = session_id or str(params.get("threadId") or params.get("thread_id") or "")

    def _seq() -> int:
        return seq_fn() if seq_fn is not None else 0

    events: list[dict[str, Any]] = []

    if method in ("item/agentMessage/delta", "agentMessage/delta"):
        text = str(params.get("delta") if "delta" in params else params.get("text") or "")
        item_id = str(params.get("itemId") or params.get("item_id") or "")
        events.append(
            make_event(
                "assistant_delta",
                session_id=sid,
                seq=_seq(),
                provider=provider,
                text=text,
                delta=True,
                item_id=item_id or None,
            )
        )
        return events

    if method in ("item/reasoning/delta", "item/reasoning/textDelta", "item/reasoning/summaryTextDelta"):
        text = str(params.get("delta") if "delta" in params else params.get("text") or "")
        item_id = str(params.get("itemId") or params.get("item_id") or "")
        events.append(
            make_event(
                "thinking",
                session_id=sid,
                seq=_seq(),
                provider=provider,
                text=text,
                delta=True,
                item_id=item_id or None,
            )
        )
        return events

    if method == "item/started":
        item = params.get("item")
        if isinstance(item, dict):
            return _translate_item_started(item, sid=sid, provider=provider, seq_fn=_seq)
        return events

    if method == "item/completed":
        item = params.get("item")
        if isinstance(item, dict):
            return _translate_item_completed(item, sid=sid, provider=provider, seq_fn=_seq)
        return events

    if method == "turn/plan/updated":
        tasks = _normalize_plan_steps(params.get("plan"))
        explanation = str(params.get("explanation") or "").strip() or None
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
        return events

    if method == "thread/compacted":
        events.append(
            make_event(
                "notice",
                session_id=sid,
                seq=_seq(),
                provider=provider,
                kind="compaction",
                label="上下文已压缩",
                tone="info",
            )
        )
        return events

    if method == "thread/tokenUsage/updated":
        tu = params.get("tokenUsage") if isinstance(params.get("tokenUsage"), dict) else params
        total = tu.get("total") if isinstance(tu.get("total"), dict) else {}
        last = tu.get("last") if isinstance(tu.get("last"), dict) else {}
        src = total if total else (last if last else tu)

        in_tok = _parse_int_opt(src.get("inputTokens") if "inputTokens" in src else src.get("input_tokens"))
        out_tok = _parse_int_opt(src.get("outputTokens") if "outputTokens" in src else src.get("output_tokens"))
        cache_read = _parse_int_opt(
            src.get("cachedInputTokens")
            if "cachedInputTokens" in src
            else src.get("cached_input_tokens", src.get("cache_read_tokens"))
        )
        cache_write = _parse_int_opt(
            src.get("cacheWriteInputTokens")
            if "cacheWriteInputTokens" in src
            else src.get("cache_write_input_tokens", src.get("cache_creation_tokens"))
        )
        reasoning_tok = _parse_int_opt(
            src.get("reasoningOutputTokens")
            if "reasoningOutputTokens" in src
            else src.get("reasoning_output_tokens")
        )
        total_tok = _parse_int_opt(src.get("totalTokens") if "totalTokens" in src else src.get("total_tokens"))
        if total_tok is None and in_tok is not None and out_tok is not None:
            total_tok = in_tok + out_tok

        ctx_window = _parse_int_opt(
            tu.get("modelContextWindow")
            if "modelContextWindow" in tu
            else tu.get("model_context_window", params.get("modelContextWindow"))
        )
        used = _parse_int_opt(
            (last.get("totalTokens") if "totalTokens" in last else last.get("total_tokens"))
            if last
            else None
        )
        if used is None:
            used = total_tok
        context_pct: int | None = None
        if used is not None and ctx_window is not None and used > 0 and ctx_window > 0:
            context_pct = round(used * 100 / ctx_window)

        events.append(
            make_event(
                "usage",
                session_id=sid,
                seq=_seq(),
                provider=provider,
                input_tokens=in_tok if in_tok is not None else 0,
                output_tokens=out_tok if out_tok is not None else 0,
                cache_read_tokens=cache_read,
                cache_creation_tokens=cache_write,
                reasoning_tokens=reasoning_tok,
                total_tokens=total_tok,
                used=used,
                size=ctx_window,
                context_pct=context_pct,
                usage=tu or None,
            )
        )
        return events

    if method == "turn/completed":
        turn = params.get("turn") if isinstance(params.get("turn"), dict) else params
        turn_id = str(turn.get("id") or params.get("turnId") or "")
        raw_status = str(turn.get("status") or params.get("status") or "completed").strip()
        status_low = raw_status.lower()

        if status_low in ("interrupted", "cancelled", "canceled"):
            events.append(
                make_event(
                    "notice",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    kind="interrupted",
                    label="已中断",
                    detail="Turn interrupted",
                    tone="warn",
                )
            )
            events.append(
                make_event(
                    "turn_end",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    stop_reason="interrupted",
                    turn_id=turn_id or None,
                )
            )
            events.append(
                make_event(
                    "status",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    state="idle",
                    detail="interrupted",
                )
            )
            return events

        if status_low == "failed":
            err_obj = turn.get("error") if isinstance(turn.get("error"), dict) else {}
            err_msg = str(
                err_obj.get("message")
                or (turn.get("error") if isinstance(turn.get("error"), str) else "")
                or params.get("message")
                or "Turn failed"
            )
            err_info = err_obj.get("codexErrorInfo")
            err_code = err_obj.get("code")
            notice_fields = classify_codex_error(err_msg, code=err_code, codex_error_info=err_info)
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
                        recoverable=True,
                    )
                )
            events.append(
                make_event(
                    "turn_end",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    stop_reason="failed",
                    is_error=True,
                    turn_id=turn_id or None,
                )
            )
            events.append(
                make_event(
                    "status",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    state="idle",
                    detail="failed",
                )
            )
            return events

        events.append(
            make_event(
                "turn_end",
                session_id=sid,
                seq=_seq(),
                provider=provider,
                stop_reason=status_low or "completed",
                turn_id=turn_id or None,
            )
        )
        events.append(
            make_event(
                "status",
                session_id=sid,
                seq=_seq(),
                provider=provider,
                state="idle",
                detail="completed",
            )
        )
        return events

    if method in ("error", "turn/failed"):
        err_obj = params.get("error") if isinstance(params.get("error"), dict) else params
        err_msg = str(
            err_obj.get("message")
            or (params.get("error") if isinstance(params.get("error"), str) else "")
            or params.get("message")
            or "Codex app-server error"
        )
        err_code = err_obj.get("code", params.get("code"))
        err_info = err_obj.get("codexErrorInfo", params.get("codexErrorInfo"))
        will_retry = bool(params.get("willRetry", False))

        notice_fields = classify_codex_error(err_msg, code=err_code, codex_error_info=err_info)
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
                    recoverable=will_retry,
                )
            )
        if method == "turn/failed" and not will_retry:
            events.append(
                make_event(
                    "turn_end",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    stop_reason="failed",
                    is_error=True,
                )
            )
            events.append(
                make_event(
                    "status",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    state="idle",
                    detail="failed",
                )
            )
        return events

    return events


class CodexAppServerClient:
    """JSON-RPC 2.0 over newline-delimited stdio client for ``codex app-server``."""

    def __init__(
        self,
        command: list[str] | None = None,
        *,
        codex_bin: str = "codex",
        cwd: str | None = None,
        env: dict[str, str] | None = None,
        provider: str = "codex",
        on_event: Callable[[dict[str, Any]], None] | None = None,
        on_notification: Callable[[str, dict[str, Any]], None] | None = None,
        on_stderr: Callable[[str], None] | None = None,
        on_close: Callable[[], None] | None = None,
        default_permission_timeout: float = 300.0,
    ) -> None:
        self.command = list(command) if command else [codex_bin, "app-server"]
        self.cwd = cwd
        self.env = dict(env) if env is not None else None
        self.provider = provider
        self._on_event = on_event
        self._on_notification = on_notification
        self._on_stderr = on_stderr
        self._on_close = on_close
        self.default_permission_timeout = float(default_permission_timeout)
        self.default_session_id: str = ""

        self._proc: subprocess.Popen[str] | None = None
        self._write_lock = threading.Lock()
        self._state_lock = threading.Lock()
        self._next_id = 1
        self._seq = 0
        self._closed = False

        self._pending_rpcs: dict[Any, _PendingRpc] = {}
        self._pending_requests: dict[str, _PendingServerRequest] = {}
        self._stderr_lines: collections.deque[str] = collections.deque(maxlen=200)

        self._stdout_thread: threading.Thread | None = None
        self._stderr_thread: threading.Thread | None = None

        self.init_result: dict[str, Any] = {}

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

    def start(self) -> "CodexAppServerClient":
        """Spawn the Codex app-server child process and start reader threads."""
        with self._state_lock:
            if self._proc is not None:
                return self
            if self._closed:
                raise CodexAppServerClosedError("cannot start a closed CodexAppServerClient")

            proc_env = os.environ.copy()
            for key in ("TMUX", "TMUX_PANE", "KORE_SESSION"):
                proc_env.pop(key, None)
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
                name=f"codex-stdout-{self._proc.pid}",
                daemon=True,
            )
            self._stderr_thread = threading.Thread(
                target=self._stderr_loop,
                name=f"codex-stderr-{self._proc.pid}",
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
            raise CodexAppServerClosedError("Codex app-server transport is not open")
        line = json.dumps(payload, separators=(",", ":"), ensure_ascii=False) + "\n"
        with self._write_lock:
            try:
                proc.stdin.write(line)
                proc.stdin.flush()
            except (BrokenPipeError, OSError, ValueError) as exc:
                raise CodexAppServerClosedError(f"failed writing to Codex app-server stdin: {exc}") from exc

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
        timeout: float = 45.0,
    ) -> Any:
        """Send a JSON-RPC 2.0 request and block until its response arrives."""
        if self._proc is None:
            self.start()
        with self._state_lock:
            if self._closed:
                raise CodexAppServerClosedError("Codex app-server client is closed")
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
            tail = " | ".join(line for line in list(self._stderr_lines)[-5:] if line)
            detail = f" (stderr: {tail})" if tail else ""
            raise CodexAppServerTimeoutError(
                f"Codex RPC {method!r} timed out after {timeout}s{detail}"
            )

        if pending.closed:
            tail = " | ".join(list(self._stderr_lines)[-5:])
            detail = f" ({tail})" if tail else ""
            raise CodexAppServerClosedError(f"Codex transport closed during {method!r}{detail}")

        if pending.error is not None:
            err = pending.error
            raise CodexAppServerError(
                str(err.get("message") or f"Codex RPC error in {method}"),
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
            reqs = list(self._pending_requests.values())
            self._pending_requests.clear()
        for pending in rpcs:
            pending.closed = True
            pending.event.set()
        for req in reqs:
            if req.response is None:
                req.response = {"decision": "cancel"} if req.kind == "approval" else {"answers": {}}
            req.event.set()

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
            if self._on_close is not None:
                try:
                    self._on_close()
                except Exception:
                    pass

    def _dispatch_message(self, msg: dict[str, Any]) -> None:
        has_id = "id" in msg and msg.get("id") is not None
        has_method = isinstance(msg.get("method"), str)

        if has_id and not has_method:
            req_id = msg["id"]
            with self._state_lock:
                pending = self._pending_rpcs.pop(req_id, None)
            if pending is not None:
                if "error" in msg and msg["error"] is not None:
                    pending.error = (
                        msg["error"] if isinstance(msg["error"], dict) else {"message": str(msg["error"])}
                    )
                else:
                    pending.result = msg.get("result")
                pending.event.set()
            return

        if has_id and has_method:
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
            events = translate_codex_notification(
                method,
                params,
                provider=self.provider,
                session_id=self.default_session_id,
                seq_fn=self._next_seq,
            )
            for ev in events:
                self._emit_event(ev)
            if self._on_notification is not None:
                try:
                    self._on_notification(method, params)
                except Exception:
                    pass

    def _handle_server_request(self, rpc_id: Any, method: str, params: dict[str, Any]) -> None:
        if not isinstance(params, dict):
            params = {}
        thread_id = str(params.get("threadId") or params.get("thread_id") or self.default_session_id or "")
        turn_id = str(params.get("turnId") or params.get("turn_id") or "")
        item_id = str(params.get("itemId") or params.get("item_id") or "")

        if method in (
            "item/commandExecution/requestApproval",
            "execCommandApproval",
            "item/fileChange/requestApproval",
            "applyPatchApproval",
        ):
            is_cmd = method in ("item/commandExecution/requestApproval", "execCommandApproval")
            request_id = str(params.get("approvalId") or f"perm-{rpc_id}")
            options = [dict(o) for o in _APPROVAL_OPTIONS]
            pending = _PendingServerRequest(
                request_id=request_id,
                rpc_id=rpc_id,
                method=method,
                thread_id=thread_id,
                turn_id=turn_id,
                item_id=item_id,
                kind="approval",
                params=dict(params),
                options=options,
                questions=[],
                event=threading.Event(),
            )
            with self._state_lock:
                self._pending_requests[request_id] = pending

            if is_cmd:
                cmd_str = _format_command(params.get("command"))
                cwd = str(params.get("cwd") or "").strip()
                reason = str(params.get("reason") or "").strip()
                desc = _one_line(cmd_str or reason or "Approve command execution", 240)
                tool_input: dict[str, Any] = {}
                if cmd_str:
                    tool_input["command"] = cmd_str
                if cwd:
                    tool_input["cwd"] = cwd
                if reason:
                    tool_input["reason"] = reason
                tool_name = "commandExecution"
                kind = "execute"
            else:
                reason = str(params.get("reason") or "").strip()
                grant_root = str(params.get("grantRoot") or "").strip()
                desc = _one_line(reason or grant_root or "Approve file changes", 240)
                tool_input = {}
                if reason:
                    tool_input["reason"] = reason
                if grant_root:
                    tool_input["grantRoot"] = grant_root
                if "changes" in params or "fileChanges" in params:
                    tool_input["changes"] = params.get("changes") or params.get("fileChanges")
                tool_name = "fileChange"
                kind = "edit"

            ev = make_event(
                "permission_request",
                session_id=thread_id,
                seq=self._next_seq(),
                provider=self.provider,
                request_id=request_id,
                tool_id=item_id or request_id,
                tool_call_id=item_id or request_id,
                tool_name=tool_name,
                tool=tool_name,
                kind=kind,
                description=desc,
                input=tool_input or None,
                options=options,
            )
            self._emit_event(ev)

            pending.event.wait(timeout=self.default_permission_timeout)
            with self._state_lock:
                self._pending_requests.pop(request_id, None)

            response = pending.response or {"decision": "decline"}
            if not self._closed:
                try:
                    self._send_response(rpc_id, result=response)
                except CodexAppServerClosedError:
                    pass
            return

        if method == "item/tool/requestUserInput":
            request_id = f"input-{rpc_id}"
            questions = _normalize_user_input_questions(params.get("questions"))
            pending = _PendingServerRequest(
                request_id=request_id,
                rpc_id=rpc_id,
                method=method,
                thread_id=thread_id,
                turn_id=turn_id,
                item_id=item_id,
                kind="user_input",
                params=dict(params),
                options=[],
                questions=questions,
                event=threading.Event(),
            )
            with self._state_lock:
                self._pending_requests[request_id] = pending

            ev = make_event(
                "question",
                session_id=thread_id,
                seq=self._next_seq(),
                provider=self.provider,
                tool_id=item_id or request_id,
                request_id=request_id,
                questions=questions,
                answered=False,
            )
            self._emit_event(ev)

            pending.event.wait(timeout=self.default_permission_timeout)
            with self._state_lock:
                self._pending_requests.pop(request_id, None)

            response = pending.response or {"answers": {}}
            if not self._closed:
                try:
                    self._send_response(rpc_id, result=response)
                except CodexAppServerClosedError:
                    pass
            return

        if not self._closed:
            try:
                self._send_response(
                    rpc_id,
                    error={"code": -32601, "message": f"unsupported client method: {method}"},
                )
            except CodexAppServerClosedError:
                pass

    def _find_pending_request(self, request_id: str) -> _PendingServerRequest | None:
        with self._state_lock:
            pending = self._pending_requests.get(request_id)
            if pending is not None:
                return pending
            for prefix in ("perm-", "input-"):
                alt = self._pending_requests.get(f"{prefix}{request_id}")
                if alt is not None:
                    return alt
            for req in self._pending_requests.values():
                if str(req.rpc_id) == str(request_id) or (req.item_id and req.item_id == request_id):
                    return req
        return None

    def pending_permissions(self) -> list[dict[str, Any]]:
        """Return currently awaiting approval and user-input requests."""
        with self._state_lock:
            return [
                {
                    "request_id": r.request_id,
                    "method": r.method,
                    "kind": r.kind,
                    "thread_id": r.thread_id,
                    "turn_id": r.turn_id,
                    "item_id": r.item_id,
                    "options": [dict(o) for o in r.options],
                    "questions": [dict(q) for q in r.questions],
                }
                for r in self._pending_requests.values()
            ]

    def respond_permission(
        self,
        request_id: str,
        decision: str = "",
        *,
        option_id: str = "",
        feedback: str = "",
        answers: dict[str, Any] | None = None,
        interrupt: bool = False,
    ) -> bool:
        """Resolve an awaiting approval or user-input request and send its JSON-RPC response."""
        pending = self._find_pending_request(request_id)
        if pending is None:
            return False

        if pending.kind == "user_input":
            pending.response = _build_user_input_response(
                pending.questions,
                decision=decision,
                option_id=option_id,
                feedback=feedback,
                answers=answers,
            )
        else:
            resolved = _resolve_approval_decision(decision, option_id)
            if interrupt and resolved == "decline":
                resolved = "cancel"
            resp: dict[str, Any] = {"decision": resolved}
            fb = (feedback or "").strip()
            if fb:
                resp["feedback"] = fb
            pending.response = resp

        pending.event.set()
        return True

    def respond_user_input(self, request_id: str, answers: dict[str, Any]) -> bool:
        """Resolve an awaiting ``item/tool/requestUserInput`` request with explicit answers."""
        return self.respond_permission(request_id, answers=answers)

    # -- Codex App-Server JSON-RPC methods -------------------------------------

    def initialize(
        self,
        *,
        client_name: str = "kore",
        client_version: str = "1.0",
        capabilities: dict[str, Any] | None = None,
        timeout: float = 45.0,
    ) -> dict[str, Any]:
        """Perform the ``initialize`` -> ``initialized`` handshake."""
        if self._proc is None:
            self.start()
        params: dict[str, Any] = {
            "clientInfo": {"name": client_name, "version": client_version},
            "capabilities": dict(capabilities) if capabilities is not None else {"experimentalApi": True},
        }
        result = self.call("initialize", params, timeout=timeout)
        if not isinstance(result, dict):
            result = {}
        self.init_result = dict(result)
        try:
            self.notify("initialized")
        except CodexAppServerClosedError:
            pass
        return result

    def thread_start(
        self,
        cwd: str,
        *,
        model: str = "",
        approval_policy: str = "",
        sandbox: str = "",
        timeout: float = 45.0,
    ) -> dict[str, Any]:
        params: dict[str, Any] = {"cwd": cwd}
        if model:
            params["model"] = model
        if approval_policy:
            params["approvalPolicy"] = approval_policy
        if sandbox:
            params["sandbox"] = sandbox
        res = self.call("thread/start", params, timeout=timeout)
        return res if isinstance(res, dict) else {}

    def thread_resume(
        self,
        thread_id: str,
        *,
        cwd: str = "",
        model: str = "",
        approval_policy: str = "",
        sandbox: str = "",
        timeout: float = 45.0,
    ) -> dict[str, Any]:
        params: dict[str, Any] = {"threadId": thread_id}
        if cwd:
            params["cwd"] = cwd
        if model:
            params["model"] = model
        if approval_policy:
            params["approvalPolicy"] = approval_policy
        if sandbox:
            params["sandbox"] = sandbox
        res = self.call("thread/resume", params, timeout=timeout)
        return res if isinstance(res, dict) else {}

    def thread_fork(
        self,
        thread_id: str,
        *,
        cwd: str = "",
        model: str = "",
        approval_policy: str = "",
        timeout: float = 45.0,
    ) -> dict[str, Any]:
        params: dict[str, Any] = {"threadId": thread_id}
        if cwd:
            params["cwd"] = cwd
        if model:
            params["model"] = model
        if approval_policy:
            params["approvalPolicy"] = approval_policy
        res = self.call("thread/fork", params, timeout=timeout)
        return res if isinstance(res, dict) else {}

    def turn_start(
        self,
        thread_id: str,
        text: str,
        *,
        attachments: list[dict[str, Any]] | None = None,
        cwd: str = "",
        model: str = "",
        effort: str = "",
        service_tier: str = "",
        approval_policy: str = "",
        sandbox_policy: dict[str, Any] | str | None = None,
        collaboration_mode: dict[str, Any] | None = None,
        timeout: float = 30.0,
    ) -> dict[str, Any]:
        params: dict[str, Any] = {
            "threadId": thread_id,
            "input": _build_turn_input(text, attachments),
        }
        if cwd:
            params["cwd"] = cwd
        if model:
            params["model"] = model
        if effort:
            params["effort"] = effort
        if service_tier:
            params["serviceTier"] = service_tier
        if approval_policy:
            params["approvalPolicy"] = approval_policy
        sp = _build_sandbox_policy(sandbox_policy)
        if sp is not None:
            params["sandboxPolicy"] = sp
        if isinstance(collaboration_mode, dict) and collaboration_mode:
            params["collaborationMode"] = dict(collaboration_mode)
        res = self.call("turn/start", params, timeout=timeout)
        return res if isinstance(res, dict) else {}

    def turn_steer(
        self,
        thread_id: str,
        text: str,
        *,
        expected_turn_id: str = "",
        attachments: list[dict[str, Any]] | None = None,
        timeout: float = 15.0,
    ) -> dict[str, Any]:
        params: dict[str, Any] = {
            "threadId": thread_id,
            "input": _build_turn_input(text, attachments),
        }
        if expected_turn_id:
            params["expectedTurnId"] = expected_turn_id
        res = self.call("turn/steer", params, timeout=timeout)
        return res if isinstance(res, dict) else {}

    def thread_compact_start(
        self,
        thread_id: str,
        *,
        instructions: str = "",
        timeout: float = 30.0,
    ) -> dict[str, Any]:
        params: dict[str, Any] = {"threadId": thread_id}
        if instructions:
            params["instructions"] = instructions
        res = self.call("thread/compact/start", params, timeout=timeout)
        return res if isinstance(res, dict) else {}

    def model_list(self, *, timeout: float = 15.0) -> dict[str, Any]:
        res = self.call("model/list", {}, timeout=timeout)
        return res if isinstance(res, dict) else {}

    def turn_interrupt(
        self,
        thread_id: str,
        turn_id: str = "",
        *,
        timeout: float = 10.0,
    ) -> dict[str, Any]:
        with self._state_lock:
            to_cancel = [r for r in self._pending_requests.values() if r.thread_id == thread_id]
        for req in to_cancel:
            if req.response is None:
                req.response = {"decision": "cancel"} if req.kind == "approval" else {"answers": {}}
            req.event.set()
        res = self.call("turn/interrupt", {"threadId": thread_id, "turnId": turn_id}, timeout=timeout)
        return res if isinstance(res, dict) else {}

    def stop(self) -> None:
        """Cleanly terminate the Codex app-server child process group."""
        self.close()

    def close(self) -> None:
        """Cleanly terminate the Codex app-server child process group and fail pending futures."""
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


class CodexAppServerSession:
    """High-level single-thread session wrapper over :class:`CodexAppServerClient`."""

    def __init__(
        self,
        cwd: str,
        *,
        command: list[str] | None = None,
        codex_bin: str = "codex",
        extra_args: list[str] | None = None,
        model: str = "",
        effort: str = "",
        service_tier: str = "",
        approval_policy: str = "",
        runtime_mode: str = "",
        interaction_mode: str = "default",
        sandbox: str = "",
        resume_session_id: str = "",
        fork_from: str = "",
        provider: str = "codex",
        on_event: Callable[[dict[str, Any]], None] | None = None,
        env: dict[str, str] | None = None,
        init_timeout: float = 45.0,
        default_permission_timeout: float = 300.0,
    ) -> None:
        self.cwd = cwd
        self.provider = provider
        self.model = (model or "").strip()
        self.effort = (effort or "").strip()
        self.service_tier = (service_tier or "").strip()
        self.runtime_mode = (runtime_mode or "").strip()
        inter = (interaction_mode or "default").strip().lower()
        self.interaction_mode = inter if inter in ("default", "plan") else "default"

        mapped_policy, mapped_sandbox = map_codex_runtime_mode(self.runtime_mode or approval_policy)
        self.approval_policy = _map_approval_policy(approval_policy) if approval_policy else mapped_policy
        self.sandbox = (sandbox or mapped_sandbox or "").strip()
        self.resume_session_id = resume_session_id
        self.fork_from = fork_from
        self.init_timeout = float(init_timeout)
        self._user_on_event = on_event

        self.thread_id: str = ""
        self.session_id: str = ""
        self.provider_session_id: str = ""
        self.init_result: dict[str, Any] = {}
        self.thread_info: dict[str, Any] = {}
        self._cached_models: list[dict[str, Any]] | None = None

        self._lock = threading.Lock()
        self._busy = False
        self._active_turn_id: str = ""
        self._turn_done = threading.Event()
        self._turn_done.set()
        self._last_turn_result: dict[str, Any] | None = None

        eff_cmd = list(command) if command is not None else (
            [codex_bin, "app-server", *(str(a) for a in extra_args if str(a))]
            if extra_args
            else None
        )
        self.client = CodexAppServerClient(
            command=eff_cmd,
            codex_bin=codex_bin,
            cwd=cwd,
            env=env,
            provider=provider,
            on_event=self._handle_client_event,
            on_notification=self._handle_notification,
            on_close=self._handle_client_close,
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
        return {
            "streaming": True,
            "resume": True,
            "fork": True,
            "permissions": True,
            "user_input": True,
            "active_steering": True,
            "plan_mode": True,
            "compact": True,
            "protocol": "app-server",
            "model": self.model,
            "effort": self.effort,
            "service_tier": self.service_tier,
            "runtime_mode": self.runtime_mode,
            "interaction_mode": self.interaction_mode,
            "approval_policy": self.approval_policy,
            "sandbox": self.sandbox,
        }

    def _emit_status(self, state: str, detail: str = "") -> None:
        ev = make_event(
            "status",
            session_id=self.thread_id,
            seq=self.client._next_seq(),
            provider=self.provider,
            state=state,
            detail=detail or None,
            model=self.model or None,
            effort=self.effort or None,
            service_tier=self.service_tier or None,
            runtime_mode=self.runtime_mode or None,
            interaction_mode=self.interaction_mode or None,
            approval_policy=self.approval_policy or None,
            sandbox=self.sandbox or None,
        )
        self._handle_client_event(ev)

    def _handle_client_event(self, ev: dict[str, Any]) -> None:
        if ev.get("type") == "plan_review" and not ev.get("interaction_mode"):
            ev = {**ev, "interaction_mode": self.interaction_mode}
        if self._user_on_event is not None:
            self._user_on_event(ev)

    def _handle_notification(self, method: str, params: dict[str, Any]) -> None:
        if method == "turn/started":
            turn = params.get("turn") if isinstance(params.get("turn"), dict) else {}
            tid = str(turn.get("id") or params.get("turnId") or "")
            with self._lock:
                if tid:
                    self._active_turn_id = tid
                self._busy = True
        elif method == "turn/completed":
            turn = params.get("turn") if isinstance(params.get("turn"), dict) else dict(params)
            with self._lock:
                self._busy = False
                self._active_turn_id = ""
                self._last_turn_result = dict(turn)
                self._turn_done.set()
        elif method == "turn/failed" and not bool(params.get("willRetry", False)):
            with self._lock:
                self._busy = False
                self._active_turn_id = ""
                self._last_turn_result = dict(params)
                self._turn_done.set()

    def _handle_client_close(self) -> None:
        with self._lock:
            self._busy = False
            self._active_turn_id = ""
            self._turn_done.set()

    @staticmethod
    def _extract_thread_id(res: dict[str, Any], fallback: str = "") -> str:
        thread = res.get("thread")
        if isinstance(thread, dict) and isinstance(thread.get("id"), str) and thread["id"]:
            return thread["id"]
        for key in ("threadId", "thread_id", "id", "sessionId"):
            val = res.get(key)
            if isinstance(val, str) and val:
                return val
        return fallback

    def start(
        self,
        *,
        resume_id: str = "",
        fork_from: str = "",
        model: str = "",
        approval_policy: str = "",
    ) -> dict[str, Any]:
        """Spawn ``codex app-server``, handshake ``initialize``, and start/resume/fork thread."""
        eff_resume = resume_id or self.resume_session_id
        eff_fork = fork_from or self.fork_from
        eff_model = model or self.model
        eff_policy = _map_approval_policy(approval_policy) or self.approval_policy

        self.client.start()
        self.init_result = self.client.initialize(timeout=self.init_timeout)

        if eff_fork:
            res = self.client.thread_fork(
                eff_fork,
                cwd=self.cwd,
                model=eff_model,
                approval_policy=eff_policy,
                timeout=self.init_timeout,
            )
            tid = self._extract_thread_id(res)
        elif eff_resume:
            res = self.client.thread_resume(
                eff_resume,
                cwd=self.cwd,
                model=eff_model,
                approval_policy=eff_policy,
                sandbox=self.sandbox,
                timeout=self.init_timeout,
            )
            tid = self._extract_thread_id(res, fallback=eff_resume)
        else:
            res = self.client.thread_start(
                self.cwd,
                model=eff_model,
                approval_policy=eff_policy,
                sandbox=self.sandbox,
                timeout=self.init_timeout,
            )
            tid = self._extract_thread_id(res)

        self.thread_id = tid
        self.session_id = tid
        self.provider_session_id = tid
        self.client.default_session_id = tid
        self.thread_info = dict(res)
        if isinstance(res.get("model"), str) and res["model"]:
            self.model = res["model"]
        if isinstance(res.get("approvalPolicy"), str) and res["approvalPolicy"]:
            self.approval_policy = res["approvalPolicy"]

        return {
            "session_id": tid,
            "thread_id": tid,
            "capabilities": self.capabilities,
            "model": self.model,
            "init_result": dict(self.init_result),
            "thread_info": dict(res),
        }

    def set_mode(self, runtime_mode: str = "", interaction_mode: str = "") -> dict[str, Any]:
        """Update active runtime_mode / interaction_mode for subsequent turns and emit status."""
        with self._lock:
            if runtime_mode:
                clean_rt = runtime_mode.strip()
                self.runtime_mode = clean_rt
                pol, sb = map_codex_runtime_mode(clean_rt)
                if pol:
                    self.approval_policy = pol
                if sb:
                    self.sandbox = sb
            if interaction_mode:
                inter = interaction_mode.strip().lower()
                if inter in ("default", "plan"):
                    self.interaction_mode = inter
        self._emit_status("busy" if self._busy else "idle", f"mode: {self.runtime_mode or self.approval_policy or 'default'}")
        return {
            "ok": True,
            "runtime_mode": self.runtime_mode,
            "interaction_mode": self.interaction_mode,
            "approval_policy": self.approval_policy,
            "sandbox": self.sandbox,
        }

    def set_model(
        self,
        model: str = "",
        *,
        effort: str = "",
        service_tier: str = "",
    ) -> dict[str, Any]:
        """Update active model / effort / service_tier for subsequent turns and emit status."""
        with self._lock:
            if model:
                self.model = model.strip()
            if effort:
                self.effort = effort.strip()
            if service_tier:
                self.service_tier = service_tier.strip()
        self._emit_status("busy" if self._busy else "idle", f"model: {self.model or 'default'}")
        return {
            "ok": True,
            "model": self.model,
            "effort": self.effort,
            "service_tier": self.service_tier,
        }

    def list_models(self, *, refresh: bool = False, timeout: float = 15.0) -> list[dict[str, Any]]:
        """Query ``model/list`` RPC (cached) with graceful fallback to default Codex models."""
        if not refresh and self._cached_models is not None:
            return [dict(m) for m in self._cached_models]
        models: list[dict[str, Any]] = []
        if self.alive:
            try:
                res = self.client.model_list(timeout=timeout)
                raw = res.get("data") if isinstance(res.get("data"), list) else (
                    res.get("models") if isinstance(res.get("models"), list) else []
                )
                for item in raw:
                    if isinstance(item, str) and item.strip():
                        models.append({"id": item.strip(), "label": item.strip(), "provider": self.provider})
                    elif isinstance(item, dict):
                        mid = str(item.get("id") or item.get("model") or item.get("name") or "").strip()
                        if mid:
                            models.append({
                                "id": mid,
                                "label": str(item.get("displayName") or item.get("label") or mid),
                                "provider": self.provider,
                                **{k: v for k, v in item.items() if k not in ("id", "label", "provider")},
                            })
            except CodexAppServerError:
                pass
        if not models:
            seen: set[str] = set()
            for mid in (*CODEX_DEFAULT_MODELS, self.model):
                if mid and mid not in seen:
                    seen.add(mid)
                    models.append({"id": mid, "label": mid, "provider": self.provider})
        self._cached_models = [dict(m) for m in models]
        return models

    def fork_thread(
        self,
        *,
        cwd: str = "",
        model: str = "",
        approval_policy: str = "",
        timeout: float = 30.0,
    ) -> dict[str, Any]:
        """Fork the active Codex thread via ``thread/fork``."""
        if not self.thread_id:
            raise CodexAppServerError("CodexAppServerSession has not been started")
        res = self.client.thread_fork(
            self.thread_id,
            cwd=cwd or self.cwd,
            model=model or self.model,
            approval_policy=_map_approval_policy(approval_policy) or self.approval_policy,
            timeout=timeout,
        )
        tid = self._extract_thread_id(res)
        return {"ok": bool(tid), "thread_id": tid, "thread_info": dict(res)}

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
        wait: bool = False,
        timeout: float = 600.0,
    ) -> dict[str, Any]:
        """Start a user turn via ``turn/start`` (optionally waiting for ``turn/completed``)."""
        if not self.thread_id:
            raise CodexAppServerError("CodexAppServerSession has not been started")
        if not self.alive:
            raise CodexAppServerClosedError("Codex app-server process is not running")

        if (runtime_mode and runtime_mode != self.runtime_mode) or (
            interaction_mode and interaction_mode != self.interaction_mode
        ):
            self.set_mode(runtime_mode=runtime_mode or "", interaction_mode=interaction_mode or "")
        if (model and model != self.model) or (effort and effort != self.effort) or (
            service_tier and service_tier != self.service_tier
        ):
            self.set_model(model=model or "", effort=effort or "", service_tier=service_tier or "")

        collab_mode: dict[str, Any] | None = None
        if self.interaction_mode == "plan":
            settings: dict[str, Any] = {}
            if self.model:
                settings["model"] = self.model
            if self.effort:
                settings["reasoning_effort"] = self.effort
            collab_mode = {"mode": "plan", **({"settings": settings} if settings else {})}
        elif interaction_mode is not None:
            collab_mode = {"mode": "default"}

        with self._lock:
            self._busy = True
            self._last_turn_result = None
            self._turn_done.clear()

        try:
            res = self.client.turn_start(
                self.thread_id,
                text,
                attachments=attachments,
                model=self.model,
                effort=self.effort,
                service_tier=self.service_tier,
                approval_policy=self.approval_policy,
                sandbox_policy=self.sandbox or None,
                collaboration_mode=collab_mode,
                timeout=min(float(timeout), 60.0),
            )
        except Exception:
            with self._lock:
                self._busy = False
                self._active_turn_id = ""
                self._turn_done.set()
            raise

        turn_obj = res.get("turn") if isinstance(res.get("turn"), dict) else {}
        turn_id = str(turn_obj.get("id") or res.get("turnId") or res.get("id") or "")
        with self._lock:
            if self._busy and turn_id:
                self._active_turn_id = turn_id

        if not wait:
            return {"ok": True, "busy": True, "turn_id": turn_id, "thread_id": self.thread_id}

        if not self._turn_done.wait(timeout=timeout):
            tail = " | ".join(line for line in self.client.stderr_tail[-5:] if line)
            detail = f" (stderr: {tail})" if tail else ""
            raise CodexAppServerTimeoutError(f"Codex turn timed out after {timeout}s{detail}")
        return dict(self._last_turn_result or {"ok": True, "turn_id": turn_id})

    send_prompt = send

    def steer(
        self,
        text: str,
        *,
        interrupt: bool = False,
        attachments: list[dict[str, Any]] | None = None,
        timeout: float = 30.0,
    ) -> dict[str, Any]:
        """Steer active Codex turn via ``turn/steer``; falls back to ``turn/interrupt`` + ``turn/start``."""
        if not self.thread_id:
            raise CodexAppServerError("CodexAppServerSession has not been started")
        if not self.alive:
            raise CodexAppServerClosedError("Codex app-server process is not running")

        with self._lock:
            busy = self._busy
            active_turn_id = self._active_turn_id

        if not interrupt and busy and active_turn_id:
            try:
                res = self.client.turn_steer(
                    self.thread_id,
                    text,
                    expected_turn_id=active_turn_id,
                    attachments=attachments,
                    timeout=timeout,
                )
                return {
                    "ok": True,
                    "mode": "turn_steer",
                    "thread_id": self.thread_id,
                    "turn_id": active_turn_id,
                    "result": res,
                }
            except CodexAppServerError:
                pass

        interrupted = False
        if busy or interrupt:
            interrupted = self.cancel(timeout=min(timeout, 10.0))
        res = self.send(text, attachments=attachments, wait=False, timeout=timeout)
        return {
            "ok": True,
            "mode": "interrupt_and_send",
            "interrupted": interrupted,
            **res,
        }

    def compact(self, instructions: str = "", *, timeout: float = 30.0) -> dict[str, Any]:
        """Trigger ``thread/compact/start`` RPC, falling back to ``/compact`` turn if unsupported."""
        if not self.thread_id:
            raise CodexAppServerError("CodexAppServerSession has not been started")
        if not self.alive:
            raise CodexAppServerClosedError("Codex app-server process is not running")
        extra = (instructions or "").strip()
        try:
            res = self.client.thread_compact_start(self.thread_id, instructions=extra, timeout=timeout)
            return {"ok": True, "mode": "rpc", "thread_id": self.thread_id, "result": res}
        except CodexAppServerError:
            cmd = f"/compact {extra}" if extra else "/compact"
            res = self.send(cmd, wait=False, timeout=timeout)
            return {"ok": True, "mode": "slash_fallback", "command": cmd, **res}

    def wait_turn(self, timeout: float = 60.0) -> bool:
        """Wait until the current turn finishes (or returns True immediately if idle)."""
        return self._turn_done.wait(timeout=timeout)

    def cancel(self, *, force: bool = False, timeout: float = 10.0) -> bool:
        """Interrupt the in-flight turn via ``turn/interrupt`` (falling back to process signal if force=True)."""
        if not self.thread_id or not self.client.alive:
            return False
        with self._lock:
            turn_id = self._active_turn_id
        try:
            self.client.turn_interrupt(self.thread_id, turn_id, timeout=timeout)
            if not force:
                return True
        except CodexAppServerError:
            if not force:
                return False
        if force and self.client._proc is not None and self.client._proc.poll() is None:
            try:
                self.client._proc.send_signal(signal.SIGINT)
                return True
            except (ProcessLookupError, OSError):
                return False
        return True

    def pending_permissions(self) -> list[dict[str, Any]]:
        return self.client.pending_permissions()

    def respond_permission(
        self,
        request_id: str,
        decision: str = "",
        *,
        option_id: str = "",
        feedback: str = "",
        answers: dict[str, Any] | None = None,
        interrupt: bool = False,
    ) -> bool:
        return self.client.respond_permission(
            request_id,
            decision,
            option_id=option_id,
            feedback=feedback,
            answers=answers,
            interrupt=interrupt,
        )

    def respond_user_input(self, request_id: str, answers: dict[str, Any]) -> bool:
        return self.client.respond_user_input(request_id, answers)

    def stop(self) -> None:
        """Cleanly terminate the Codex app-server child process group."""
        self.close()

    def close(self) -> None:
        """Cleanly terminate the Codex app-server child process group."""
        with self._lock:
            self._busy = False
            self._active_turn_id = ""
            self._turn_done.set()
        self.client.close()


def probe_codex_app_server(binary: str = "codex", timeout: float = 5.0) -> dict[str, Any]:
    """Quick availability/version check for ``codex`` CLI (without starting an API session)."""
    resolved = (
        shutil.which(binary)
        if not os.path.isabs(binary)
        else (binary if os.path.isfile(binary) else None)
    )
    if not resolved:
        return {
            "available": False,
            "binary": "",
            "version": "",
            "protocol": "app-server",
            "error": f"binary not found: {binary}",
        }
    version = ""
    try:
        cp = subprocess.run(
            [resolved, "--version"],
            capture_output=True,
            text=True,
            timeout=timeout,
        )
        if cp.returncode == 0:
            version = (cp.stdout or cp.stderr or "").strip()
    except Exception:
        pass
    return {
        "available": True,
        "binary": resolved,
        "version": version,
        "protocol": "app-server",
        "error": "",
    }
