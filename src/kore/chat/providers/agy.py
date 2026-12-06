"""Antigravity (AGY) JSONL transcript adapter -> ChatEvent v1. Pure stdlib."""
from __future__ import annotations

import collections
import json
import re
from typing import Any

from ..events import make_event, stable_event_id
from . import TranscriptAdapter
from .claude import _normalize_questions, _one_line

_USER_REQUEST_RE = re.compile(
    r"<USER_REQUEST>\s*(.*?)\s*</USER_REQUEST>",
    flags=re.DOTALL,
)

_CONTEXT_SUMMARY_RE = re.compile(
    r"<CONTEXT_SUMMARY\b",
    flags=re.IGNORECASE,
)

_AGY_NOISE_TAGS_RE = re.compile(
    r"<(?:ADDITIONAL_METADATA|USER_SETTINGS_CHANGE)>.*?</(?:ADDITIONAL_METADATA|USER_SETTINGS_CHANGE)>",
    flags=re.DOTALL,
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


def _extract_agy_user_text(raw: str) -> str:
    if not raw:
        return ""
    m = _USER_REQUEST_RE.search(raw)
    if m:
        return m.group(1).strip()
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
    m = _AGY_TASK_ID_RE.search(output or "")
    return m.group(1).strip().rstrip(".,;:)") if m else ""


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
        self._bg_tasks: dict[str, dict[str, Any]] = {}
        self._questions: dict[str, list[dict[str, Any]]] = {}
        self._suppressed_tool_results: set[str] = set()

    def reset(self) -> None:
        super().reset()
        self._pending_tools.clear()
        self._subagents.clear()
        self._bg_tasks.clear()
        self._questions.clear()
        self._suppressed_tool_results.clear()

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
        return []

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
                events.append(
                    make_event(
                        "user_message",
                        session_id=sid,
                        seq=self._next_seq(),
                        event_id=stable_event_id("agy", skey, 1, "user_message"),
                        ts=ts,
                        provider=self.provider,
                        text=m.group(1).strip(),
                    )
                )
            return events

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

        # 4. run_command(IsDaemon=True) -> background_task
        if name == "run_command" and parsed_args.get("IsDaemon") is True:
            command = str(parsed_args.get("CommandLine") or "").strip()
            summary = str(parsed_args.get("toolSummary") or "").strip()
            label = _one_line(summary or command[:100] or "Daemon", 100)
            self._bg_tasks[tool_id] = {
                "task_id": tool_id,
                "tool_id": tool_id,
                "kind": "shell",
                "label": label,
                "command": command or None,
            }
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

        # 5. Standard tool_start
        return [
            make_event(
                "tool_start",
                session_id=sid,
                seq=self._next_seq(),
                event_id=stable_event_id("agy", skey, idx, "tool_start"),
                ts=ts,
                provider=self.provider,
                tool_id=tool_id,
                name=name,
                input=parsed_args,
            )
        ]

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
                    state="failed" if is_error else "working",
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

        # 3. Daemon run_command result -> background_task
        if tool_id in self._bg_tasks:
            meta = self._bg_tasks[tool_id]
            parsed_tid = _extract_agy_bg_task_id(output)
            if parsed_tid:
                meta["task_id"] = parsed_tid
            return [
                make_event(
                    "background_task",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("agy", skey, 0, "background_task"),
                    ts=ts,
                    provider=self.provider,
                    task_id=parsed_tid or tool_id,
                    tool_id=tool_id,
                    kind=meta["kind"],
                    label=meta["label"],
                    state="failed" if is_error else "working",
                    command=meta.get("command"),
                    output=(output[:4000] if output else None),
                )
            ]

        # 4. update_steps trivial ack -> suppress unless error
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
        if record.get("is_error") or str(record.get("level") or "").lower() == "error":
            msg = str(record.get("content") or record.get("message") or "system error")
            return [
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
            ]
        return []
