"""Codex CLI JSONL transcript adapter -> ChatEvent v1. Pure stdlib."""
from __future__ import annotations

import json
from typing import Any

from ..events import make_event, stable_event_id
from . import TranscriptAdapter


def _extract_codex_text(content: Any) -> str:
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        parts: list[str] = []
        for item in content:
            if isinstance(item, str):
                parts.append(item)
            elif isinstance(item, dict):
                txt = item.get("text")
                if isinstance(txt, str) and txt:
                    parts.append(txt)
                elif isinstance(item.get("content"), str) and item["content"]:
                    parts.append(item["content"])
        return "\n".join(p for p in parts if p)
    if isinstance(content, dict):
        txt = content.get("text") or content.get("output") or content.get("message")
        if isinstance(txt, str):
            return txt
        try:
            return json.dumps(content, ensure_ascii=False)
        except (TypeError, ValueError):
            return str(content)
    return "" if content is None else str(content)


def _parse_codex_args(raw: Any) -> dict[str, Any]:
    if isinstance(raw, dict):
        return raw
    if isinstance(raw, str):
        s = raw.strip()
        if not s:
            return {}
        try:
            decoded = json.loads(s)
            if isinstance(decoded, dict):
                return decoded
            return {"value": decoded}
        except (json.JSONDecodeError, ValueError):
            return {"raw": raw}
    return {}


def _detect_codex_output_error(payload: dict[str, Any], output_str: str) -> bool:
    if payload.get("is_error") is True:
        return True
    raw_out = payload.get("output")
    if isinstance(raw_out, str) and raw_out.strip().startswith("{"):
        try:
            parsed = json.loads(raw_out)
            if isinstance(parsed, dict):
                meta = parsed.get("metadata")
                if isinstance(meta, dict):
                    exit_code = meta.get("exit_code")
                    if isinstance(exit_code, int) and exit_code != 0:
                        return True
        except (json.JSONDecodeError, ValueError):
            pass
    return False


def _codex_record_key(record: dict[str, Any], payload: dict[str, Any]) -> str:
    for candidate in (
        record.get("id"),
        payload.get("id"),
        payload.get("call_id"),
        payload.get("turn_id"),
    ):
        if isinstance(candidate, str) and candidate:
            return candidate
    ts = str(record.get("timestamp") or "")
    rtype = str(record.get("type") or "")
    ptype = str(payload.get("type") or "")
    snippet = json.dumps(payload, sort_keys=True, ensure_ascii=False)[:192]
    return f"{rtype}:{ptype}:{ts}:{snippet}"


class CodexTranscriptAdapter(TranscriptAdapter):
    """Parses Codex CLI JSONL rollout transcripts into ChatEvent v1 dicts."""

    provider = "codex"

    def __init__(self) -> None:
        super().__init__()
        self._model: str = ""
        self._session_id: str = ""
        self._tool_names: dict[str, str] = {}

    def reset(self) -> None:
        super().reset()
        self._model = ""
        self._session_id = ""
        self._tool_names.clear()

    def _parse_record(
        self,
        record: dict[str, Any],
        *,
        session_id: str = "",
    ) -> list[dict[str, Any]]:
        rtype = str(record.get("type") or "")
        payload = record.get("payload")
        if not isinstance(payload, dict):
            payload = {}

        if rtype == "session_meta":
            meta_sid = str(payload.get("id") or "")
            if meta_sid:
                self._session_id = meta_sid
            return []

        if rtype == "turn_context":
            model = str(payload.get("model") or "")
            if model:
                self._model = model
            return []

        sid = session_id or self._session_id or str(record.get("session_id") or "")
        ts = record.get("timestamp") or record.get("ts")
        rkey = _codex_record_key(record, payload)

        if rtype == "response_item":
            return self._parse_response_item(payload, sid=sid, ts=ts, rkey=rkey)
        if rtype == "event_msg":
            return self._parse_event_msg(payload, sid=sid, ts=ts, rkey=rkey)
        return []

    def _parse_response_item(
        self,
        payload: dict[str, Any],
        *,
        sid: str,
        ts: Any,
        rkey: str,
    ) -> list[dict[str, Any]]:
        ptype = str(payload.get("type") or "")
        if ptype == "message":
            role = str(payload.get("role") or "").lower()
            text = _extract_codex_text(payload.get("content")).strip()
            if not text:
                return []
            if role == "user":
                return [
                    make_event(
                        "user_message",
                        session_id=sid,
                        seq=self._next_seq(),
                        event_id=stable_event_id("codex", rkey, 0, "user_message"),
                        ts=ts,
                        provider=self.provider,
                        text=text,
                    )
                ]
            if role == "assistant":
                return [
                    make_event(
                        "assistant_message",
                        session_id=sid,
                        seq=self._next_seq(),
                        event_id=stable_event_id("codex", rkey, 0, "assistant_message"),
                        ts=ts,
                        provider=self.provider,
                        text=text,
                        model=self._model or None,
                    )
                ]
            return []

        if ptype == "reasoning":
            text = _extract_codex_text(
                payload.get("summary") or payload.get("content") or payload.get("text")
            ).strip()
            if not text:
                return []
            return [
                make_event(
                    "thinking",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("codex", rkey, 0, "thinking"),
                    ts=ts,
                    provider=self.provider,
                    text=text,
                )
            ]

        if ptype in ("function_call", "custom_tool_call"):
            tool_id = str(payload.get("call_id") or payload.get("id") or "")
            name = str(payload.get("name") or "")
            raw_args = payload.get("arguments")
            if raw_args is None:
                raw_args = payload.get("input")
            parsed_args = _parse_codex_args(raw_args)
            if tool_id and name:
                self._tool_names[tool_id] = name
            return [
                make_event(
                    "tool_start",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("codex", rkey, 0, "tool_start"),
                    ts=ts,
                    provider=self.provider,
                    tool_id=tool_id,
                    name=name,
                    input=parsed_args,
                )
            ]

        if ptype in ("function_call_output", "custom_tool_call_output"):
            tool_id = str(payload.get("call_id") or payload.get("id") or "")
            name = self._tool_names.get(tool_id, "")
            output = _extract_codex_text(payload.get("output"))
            is_error = _detect_codex_output_error(payload, output)
            return [
                make_event(
                    "tool_result",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("codex", rkey, 0, "tool_result"),
                    ts=ts,
                    provider=self.provider,
                    tool_id=tool_id,
                    name=name,
                    output=output,
                    is_error=is_error,
                )
            ]

        return []

    def _parse_event_msg(
        self,
        payload: dict[str, Any],
        *,
        sid: str,
        ts: Any,
        rkey: str,
    ) -> list[dict[str, Any]]:
        etype = str(payload.get("type") or "")

        if etype == "user_message":
            text = str(payload.get("message") or payload.get("text") or "").strip()
            if not text:
                return []
            return [
                make_event(
                    "user_message",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("codex", rkey, 0, "user_message"),
                    ts=ts,
                    provider=self.provider,
                    text=text,
                )
            ]

        if etype == "agent_message":
            text = str(payload.get("message") or payload.get("text") or "").strip()
            if not text:
                return []
            return [
                make_event(
                    "assistant_message",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("codex", rkey, 0, "assistant_message"),
                    ts=ts,
                    provider=self.provider,
                    text=text,
                    model=self._model or None,
                )
            ]

        if etype == "agent_reasoning":
            text = str(payload.get("text") or payload.get("message") or "").strip()
            if not text:
                return []
            return [
                make_event(
                    "thinking",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("codex", rkey, 0, "thinking"),
                    ts=ts,
                    provider=self.provider,
                    text=text,
                )
            ]

        if etype == "token_count":
            info = payload.get("info") if isinstance(payload.get("info"), dict) else {}
            usage = (
                info.get("last_token_usage")
                or info.get("total_token_usage")
                or payload.get("usage")
                or payload
            )
            if not isinstance(usage, dict):
                return []
            in_tok = int(usage.get("input_tokens") or 0)
            out_tok = int(usage.get("output_tokens") or 0)
            cache_tok = int(
                usage.get("cached_input_tokens")
                or usage.get("cache_read_tokens")
                or 0
            )
            if (in_tok + out_tok + cache_tok) <= 0:
                return []
            return [
                make_event(
                    "usage",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("codex", rkey, 0, "usage"),
                    ts=ts,
                    provider=self.provider,
                    input_tokens=in_tok,
                    output_tokens=out_tok,
                    cache_read_tokens=cache_tok,
                    model=self._model or None,
                )
            ]

        if etype in ("task_complete", "turn_complete"):
            return [
                make_event(
                    "turn_end",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("codex", rkey, 0, "turn_end"),
                    ts=ts,
                    provider=self.provider,
                )
            ]

        if etype in ("error", "turn_aborted", "stream_error"):
            msg = str(
                payload.get("message")
                or payload.get("reason")
                or payload.get("error")
                or etype
            )
            return [
                make_event(
                    "error",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("codex", rkey, 0, "error"),
                    ts=ts,
                    provider=self.provider,
                    message=msg,
                    recoverable=True,
                )
            ]

        return []
