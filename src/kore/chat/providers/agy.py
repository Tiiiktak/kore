"""Antigravity (AGY) JSONL transcript adapter -> ChatEvent v1. Pure stdlib."""
from __future__ import annotations

import collections
import json
import re
from typing import Any

from ..events import make_event, stable_event_id
from . import TranscriptAdapter

_USER_REQUEST_RE = re.compile(
    r"<USER_REQUEST>\s*(.*?)\s*</USER_REQUEST>",
    flags=re.DOTALL,
)

_AGY_NOISE_TAGS_RE = re.compile(
    r"<(?:ADDITIONAL_METADATA|USER_SETTINGS_CHANGE)>.*?</(?:ADDITIONAL_METADATA|USER_SETTINGS_CHANGE)>",
    flags=re.DOTALL,
)

_GENERIC_META_HEADER_RE = re.compile(
    r"^(?:(?:Created At|Completed At|Started At|Duration|Status)\s*:[^\n]*\n)+\s*",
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

    def reset(self) -> None:
        super().reset()
        self._pending_tools.clear()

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
            name = str(tc.get("name") or "")
            tool_id = str(tc.get("id") or stable_event_id("agy", skey, idx, "tool_call"))
            parsed_args = _parse_agy_args(tc.get("args"))
            self._pending_tools.append((tool_id, name))
            events.append(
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
            )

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
