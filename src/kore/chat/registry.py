"""Provider registry, detection, and high-level history/delta read helpers.

Pure Python standard library.
"""
from __future__ import annotations

import os
import re
import shlex
from typing import Any

from .binding import (
    PaneProcessSnapshot,
    SessionBinding,
    _CLAUDE_DISCOVER_MAX_AGE_S,
    _list_unclaimed_claude_candidates,
    _match_candidate_by_screen,
    collect_claimed_transcripts,
    resolve_pane_binding,
)
from .events import make_event, stable_event_id
from .providers import (
    AgyTranscriptAdapter,
    ClaudeTranscriptAdapter,
    CodexTranscriptAdapter,
    TranscriptAdapter,
)
from .transcript import (
    DEFAULT_MAX_READ_BYTES,
    DEFAULT_PAGE_MAX_BYTES,
    IncrementalJsonlReader,
    validate_transcript_path,
)
from kore.providers.drivers import (
    get_default_registry,
    normalize_provider_extra_roots,
)


def _extract_acp_text(value: Any) -> str:
    if isinstance(value, str):
        return value.strip()
    if isinstance(value, list):
        parts: list[str] = []
        for blk in value:
            if isinstance(blk, str) and blk.strip():
                parts.append(blk.strip())
            elif isinstance(blk, dict):
                btype = str(blk.get("type") or "").strip().lower()
                if btype in ("", "text", "input_text", "output_text", "markdown"):
                    t = blk.get("text") or blk.get("content") or ""
                    if isinstance(t, str) and t.strip():
                        parts.append(t.strip())
        return "\n".join(parts).strip()
    if isinstance(value, dict):
        t = value.get("text") or value.get("content") or value.get("message") or ""
        return _extract_acp_text(t)
    return ""


class AcpTranscriptAdapter(TranscriptAdapter):
    """Generic JSONL transcript adapter for ACP-compatible CLIs (opencode/kiro/pi/muse/aider)."""

    provider = "acp"

    def _parse_record(
        self,
        record: dict[str, Any],
        *,
        session_id: str = "",
    ) -> list[dict[str, Any]]:
        events: list[dict[str, Any]] = []
        ts = record.get("ts") or record.get("timestamp") or record.get("created_at")
        raw_id = str(record.get("id") or record.get("uuid") or "").strip()

        msg_obj = record.get("message") if isinstance(record.get("message"), dict) else None
        role = str(record.get("role") or (msg_obj.get("role") if msg_obj else "") or "").strip().lower()
        rtype = str(record.get("type") or "").strip().lower()
        content = (
            msg_obj.get("content")
            if (msg_obj is not None and "content" in msg_obj)
            else (record.get("content") if "content" in record else None)
        )
        if content is None:
            content = record.get("text") or record.get("prompt") or record.get("message")

        if rtype in ("user_message", "user", "user_input", "prompt") or (
            role == "user" and rtype not in ("tool_result", "error", "thinking", "status", "notice")
        ):
            text = _extract_acp_text(content)
            if text:
                seq = self._next_seq()
                eid = raw_id or stable_event_id("acp", session_id, seq, "user", text[:64])
                events.append(
                    make_event(
                        "user_message",
                        session_id=session_id,
                        seq=seq,
                        event_id=eid,
                        ts=ts,
                        provider="acp",
                        text=text,
                    )
                )
            return events

        if rtype in ("thinking", "reasoning"):
            text = _extract_acp_text(record.get("thinking") or content)
            if text:
                seq = self._next_seq()
                eid = raw_id or stable_event_id("acp", session_id, seq, "thinking", text[:64])
                events.append(
                    make_event(
                        "thinking",
                        session_id=session_id,
                        seq=seq,
                        event_id=eid,
                        ts=ts,
                        provider="acp",
                        text=text,
                    )
                )
            return events

        if rtype in ("tool_start", "tool_call", "tool_use"):
            seq = self._next_seq()
            tool_id = str(record.get("tool_id") or record.get("call_id") or raw_id or f"acp-tool-{seq}")
            tool_name = str(record.get("tool_name") or record.get("name") or "tool")
            eid = raw_id or stable_event_id("acp", session_id, seq, "tool_start", tool_id, tool_name)
            events.append(
                make_event(
                    "tool_start",
                    session_id=session_id,
                    seq=seq,
                    event_id=eid,
                    ts=ts,
                    provider="acp",
                    tool_id=tool_id,
                    tool_name=tool_name,
                    input=record.get("input") if isinstance(record.get("input"), dict) else record.get("arguments"),
                )
            )
            return events

        if rtype == "tool_result":
            seq = self._next_seq()
            tool_id = str(record.get("tool_id") or record.get("call_id") or raw_id or f"acp-tool-{seq}")
            out_text = _extract_acp_text(record.get("output") if "output" in record else content)
            eid = raw_id or stable_event_id("acp", session_id, seq, "tool_result", tool_id)
            events.append(
                make_event(
                    "tool_result",
                    session_id=session_id,
                    seq=seq,
                    event_id=eid,
                    ts=ts,
                    provider="acp",
                    tool_id=tool_id,
                    output=out_text,
                    is_error=bool(record.get("is_error", False)),
                )
            )
            return events

        if rtype == "error":
            err_msg = _extract_acp_text(record.get("error") or record.get("message") or content)
            if err_msg:
                seq = self._next_seq()
                eid = raw_id or stable_event_id("acp", session_id, seq, "error", err_msg[:64])
                events.append(
                    make_event(
                        "error",
                        session_id=session_id,
                        seq=seq,
                        event_id=eid,
                        ts=ts,
                        provider="acp",
                        message=err_msg,
                    )
                )
            return events

        if rtype in ("notice", "status"):
            txt = _extract_acp_text(content)
            if txt:
                seq = self._next_seq()
                eid = raw_id or stable_event_id("acp", session_id, seq, rtype, txt[:64])
                events.append(
                    make_event(
                        rtype,
                        session_id=session_id,
                        seq=seq,
                        event_id=eid,
                        ts=ts,
                        provider="acp",
                        text=txt,
                    )
                )
            return events

        if rtype in ("assistant_message", "assistant", "assistant_delta", "message", "response") or role == "assistant":
            if isinstance(content, list):
                text_parts: list[str] = []
                for idx, blk in enumerate(content):
                    if isinstance(blk, str) and blk.strip():
                        text_parts.append(blk.strip())
                        continue
                    if not isinstance(blk, dict):
                        continue
                    btype = str(blk.get("type") or "").strip().lower()
                    if btype in ("thinking", "reasoning"):
                        th = _extract_acp_text(blk.get("thinking") or blk.get("text") or blk.get("content"))
                        if th:
                            seq = self._next_seq()
                            eid = stable_event_id("acp", session_id, seq, raw_id, "thinking", idx)
                            events.append(
                                make_event(
                                    "thinking",
                                    session_id=session_id,
                                    seq=seq,
                                    event_id=eid,
                                    ts=ts,
                                    provider="acp",
                                    text=th,
                                )
                            )
                    elif btype in ("tool_use", "tool_call"):
                        seq = self._next_seq()
                        tid = str(blk.get("id") or blk.get("tool_id") or f"acp-tool-{seq}")
                        tname = str(blk.get("name") or blk.get("tool_name") or "tool")
                        eid = stable_event_id("acp", session_id, seq, raw_id, "tool_start", tid)
                        events.append(
                            make_event(
                                "tool_start",
                                session_id=session_id,
                                seq=seq,
                                event_id=eid,
                                ts=ts,
                                provider="acp",
                                tool_id=tid,
                                tool_name=tname,
                                input=blk.get("input") if isinstance(blk.get("input"), dict) else blk.get("arguments"),
                            )
                        )
                    elif btype in ("", "text", "output_text", "markdown"):
                        t = blk.get("text") or blk.get("content") or ""
                        if isinstance(t, str) and t.strip():
                            text_parts.append(t.strip())
                joined = "\n".join(text_parts).strip()
                if joined:
                    seq = self._next_seq()
                    eid = raw_id or stable_event_id("acp", session_id, seq, "assistant", joined[:64])
                    events.append(
                        make_event(
                            "assistant_message",
                            session_id=session_id,
                            seq=seq,
                            event_id=eid,
                            ts=ts,
                            provider="acp",
                            text=joined,
                        )
                    )
                return events

            text = _extract_acp_text(content)
            if text:
                seq = self._next_seq()
                eid = raw_id or stable_event_id("acp", session_id, seq, "assistant", text[:64])
                events.append(
                    make_event(
                        "assistant_message",
                        session_id=session_id,
                        seq=seq,
                        event_id=eid,
                        ts=ts,
                        provider="acp",
                        text=text,
                    )
                )
            return events

        return events


_PROVIDER_MAP: dict[str, type[TranscriptAdapter]] = {
    "claude": ClaudeTranscriptAdapter,
    "claude-code": ClaudeTranscriptAdapter,
    "claude_code": ClaudeTranscriptAdapter,
    "@anthropic-ai/claude-code": ClaudeTranscriptAdapter,
    "agy": AgyTranscriptAdapter,
    "antigravity": AgyTranscriptAdapter,
    "antigravity-cli": AgyTranscriptAdapter,
    "codex": CodexTranscriptAdapter,
    "openai-codex": CodexTranscriptAdapter,
    "@openai/codex": CodexTranscriptAdapter,
    "ducx": CodexTranscriptAdapter,
    "ducxmax": CodexTranscriptAdapter,
    "ducx-max": CodexTranscriptAdapter,
    "acp": AcpTranscriptAdapter,
    "opencode": AcpTranscriptAdapter,
    "kiro": AcpTranscriptAdapter,
    "kiro-cli": AcpTranscriptAdapter,
    "pi": AcpTranscriptAdapter,
    "muse": AcpTranscriptAdapter,
    "aider": AcpTranscriptAdapter,
}

_CLAUDE_RE = re.compile(r"(?:^|[\s/\\])claude(?:-code)?(?:$|[\s])", re.IGNORECASE)
_AGY_RE = re.compile(r"(?:^|[\s/\\])(?:agy|antigravity(?:-cli)?)(?:$|[\s])", re.IGNORECASE)
_CODEX_RE = re.compile(r"(?:^|[\s/\\])(?:codex|ducx|ducxmax)(?:$|[\s])", re.IGNORECASE)
_ACP_RE = re.compile(r"(?:^|[\s/\\])(?:opencode|kiro(?:-cli)?|pi|muse|aider|acp)(?:$|[\s])", re.IGNORECASE)


def get_adapter(provider: str, *, allow_sidechain: bool = False) -> TranscriptAdapter:
    """Return a fresh TranscriptAdapter instance for *provider*."""
    key = (provider or "").strip().lower()
    cls = _PROVIDER_MAP.get(key)
    if cls is None and key.startswith("ducxmax"):
        cls = CodexTranscriptAdapter
    if cls is None:
        raise ValueError(f"unsupported chat provider: {provider!r}")
    if cls is ClaudeTranscriptAdapter:
        return cls(allow_sidechain=allow_sidechain)
    return cls()


def _detect_from_text(text: str) -> str:
    if not text:
        return ""
    if _CLAUDE_RE.search(text):
        return "claude"
    if _AGY_RE.search(text):
        return "agy"
    if _CODEX_RE.search(text):
        return "codex"
    if _ACP_RE.search(text):
        return "acp"
    return ""


def _detect_from_command(command: str) -> str:
    if not command or not isinstance(command, str):
        return ""
    detected = get_default_registry().detect_from_command(command)
    if detected and detected != "shell":
        return detected
    return ""


def detect_provider(
    command: str = "",
    title: str = "",
    hook_meta: dict[str, Any] | None = None,
) -> str:
    """Detect chat provider ('claude', 'agy', 'codex', 'acp', or 'shell')."""
    reg = get_default_registry()
    from_cmd = _detect_from_command(command)

    if isinstance(hook_meta, dict):
        tpath = str(hook_meta.get("transcript_path") or "").replace("\\", "/").lower()
        # AGY can trigger Claude-compatible hooks; transcript path or live command `agy`
        # must always normalize to "agy" rather than "claude".
        if "antigravity-cli/brain/" in tpath:
            return "agy"
        if from_cmd == "agy":
            return "agy"

        explicit = reg.resolve_id(str(hook_meta.get("provider") or hook_meta.get("agent") or ""))
        if explicit in ("claude", "agy", "codex", "acp"):
            return explicit

        if "/.claude/projects/" in tpath:
            return "claude"
        if "/.codex/sessions/" in tpath or "/.ducx/sessions/" in tpath:
            return "codex"

        if from_cmd:
            return from_cmd

        if hook_meta.get("hook_event_name") or hook_meta.get("claude_session_id"):
            return "claude"

    if from_cmd:
        return from_cmd

    from_title = _detect_from_text(title)
    if from_title:
        return from_title

    return "shell"


_collect_claimed_transcripts = collect_claimed_transcripts


def _discover_claude_transcript(
    cwd: str,
    *,
    session_name: str = "",
    agent_state_dir: str = "",
    claimed_paths: set[str] | None = None,
    extra_roots: list[str] | None = None,
    live_sessions: set[str] | None = None,
    screen_text: str = "",
    claude_home: str = "",
    max_age_s: float = _CLAUDE_DISCOVER_MAX_AGE_S,
) -> tuple[str, str]:
    """O(1) single-directory discovery of an unclaimed Claude Code transcript from *cwd*.

    Never globs `$HOME`, never recurses, and never blindly picks among multiple ambiguous
    candidates without screen verification.
    """
    candidates = _list_unclaimed_claude_candidates(
        cwd,
        session_name=session_name,
        agent_state_dir=agent_state_dir,
        claimed_paths=claimed_paths,
        extra_roots=extra_roots,
        claude_home=claude_home,
        live_sessions=live_sessions,
        max_age_s=max_age_s,
    )
    if len(candidates) == 1:
        _, best_path, best_sid = candidates[0]
        return best_path, best_sid
    if len(candidates) > 1 and screen_text:
        matched = _match_candidate_by_screen(candidates, screen_text)
        if matched is not None:
            return matched
    return "", ""


def resolve_session(
    session: str = "",
    *,
    provider: str = "",
    command: str = "",
    title: str = "",
    cwd: str = "",
    pane_id: str = "",
    hook_meta: dict[str, Any] | None = None,
    agent_state_dir: str = "",
    extra_roots: list[str] | None = None,
    live_sessions: set[str] | None = None,
    snapshot: PaneProcessSnapshot | None = None,
    claimed_paths: set[str] | None = None,
    screen_text: str = "",
    claude_home: str = "",
) -> dict[str, Any]:
    """Resolve provider, session_id, and validated transcript path for a session.

    Delegates live tmux binding to :func:`kore.chat.binding.resolve_pane_binding` while
    preserving backward compatibility for callers without a live tmux snapshot.
    """
    hook = hook_meta if isinstance(hook_meta, dict) else {}

    eff_hint = ""
    if snapshot is None:
        detected = detect_provider(command=command, title=title, hook_meta=hook)
        tpath = str(hook.get("transcript_path") or "")
        tpath_low = tpath.replace("\\", "/").lower()
        if "antigravity-cli/brain/" in tpath_low or _detect_from_command(command) == "agy":
            eff_hint = "agy"
        elif provider:
            key = provider.strip().lower()
            eff_hint = _PROVIDER_MAP[key].provider if key in _PROVIDER_MAP else key
        else:
            eff_hint = detected
        if eff_hint == "shell" and tpath:
            eff_hint = "agy" if "antigravity-cli/brain/" in tpath_low else "claude"
    elif provider:
        key = provider.strip().lower()
        eff_hint = _PROVIDER_MAP[key].provider if key in _PROVIDER_MAP else key

    binding: SessionBinding = resolve_pane_binding(
        session,
        pane=pane_id,
        snapshot=snapshot,
        hook_meta=hook,
        agent_state_dir=agent_state_dir,
        claimed_paths=claimed_paths,
        screen_text=screen_text,
        extra_roots=extra_roots,
        claude_home=claude_home,
        live_sessions=live_sessions,
        provider_hint=eff_hint,
        cwd_hint=cwd,
    )

    return {
        "provider": binding.provider,
        "provider_session_id": binding.provider_session_id,
        "transcript_path": binding.transcript_path,
        "cwd": binding.cwd,
        "state": str(hook.get("state") or "idle"),
        "pane_id": binding.pane_id,
        "source": binding.source,
        "verified": binding.verified,
    }


_RENDERABLE_TYPES = frozenset({
    "user_message",
    "assistant_message",
    "thinking",
    "tool_start",
    "file_change",
    "permission_request",
    "error",
    "subagent_update",
    "background_task",
    "task_list",
    "notice",
    "question",
})


def _latest_context_tokens(events: list[dict[str, Any]]) -> int | None:
    """Return latest usage turn's context token count (input + cache_read + cache_creation)."""
    for ev in reversed(events):
        if ev.get("type") != "usage":
            continue
        total = (
            int(ev.get("input_tokens") or 0)
            + int(ev.get("cache_read_tokens") or 0)
            + int(ev.get("cache_creation_tokens") or 0)
        )
        if total > 0:
            return total
    return None

_REVERSE_CHUNK_BYTES = 256 * 1024
_INITIAL_HISTORY_WINDOW = _REVERSE_CHUNK_BYTES
_MAX_HISTORY_WINDOW = 16 * 1024 * 1024  # scan up to 16 MiB backwards past huge api-request-blobs


def read_chat_history(
    provider: str,
    transcript_path: str,
    *,
    session_id: str = "",
    before_offset: int | None = None,
    limit: int = 80,
    max_bytes: int = DEFAULT_PAGE_MAX_BYTES,
    extra_roots: list[str] | None = None,
    allow_sidechain: bool = False,
) -> dict[str, Any]:
    """Validate transcript path, read a renderable-event-counted reverse page, and convert.

    Single-pass reverse chunk reader:
    - Reads 256 KiB blocks strictly backwards from *end* toward byte 0, carrying over only
      the split boundary fragment so every line is read and parsed at most once.
    - Stops immediately once *limit* renderable events are collected, *max_scan_bytes*
      (16 MiB) is reached, or byte 0 is reached.
    - Tracks exact UTF-8 byte offsets per JSONL record so `before_offset` pagination never
      duplicates or skips a line and `tool_start`/`tool_result` stay paired.
    """
    import json as _json  # noqa: PLC0415

    adapter = get_adapter(provider, allow_sidechain=allow_sidechain)
    eff_extra = normalize_provider_extra_roots(adapter.provider, extra_roots)
    real_path = validate_transcript_path(
        transcript_path,
        provider=adapter.provider,
        extra_roots=eff_extra,
    )
    try:
        st = os.stat(real_path)
    except FileNotFoundError:
        return {
            "ok": True,
            "provider": adapter.provider,
            "events": [],
            "next_before_offset": None,
            "has_more": False,
            "end_offset": 0,
            "inode": 0,
            "size": 0,
        }

    file_size = st.st_size
    inode = st.st_ino
    end = file_size if before_offset is None else max(0, min(int(before_offset), file_size))
    if end <= 0:
        return {
            "ok": True,
            "provider": adapter.provider,
            "events": [],
            "next_before_offset": None,
            "has_more": False,
            "end_offset": 0,
            "inode": inode,
            "size": file_size,
        }

    want = max(1, int(limit))
    chunk_bytes = _REVERSE_CHUNK_BYTES
    max_scan_bytes = max(_MAX_HISTORY_WINDOW, int(max_bytes))
    tail_end_offset = end

    probe_adapter = get_adapter(provider, allow_sidechain=allow_sidechain)
    rev_records: list[tuple[int, dict[str, Any]]] = []
    renderable_count = 0
    reached_limit = False
    first_kept: int | None = None
    earliest_complete = end

    cursor = end
    bytes_read = 0
    carry = b""
    first_chunk = True

    with open(real_path, "rb") as fh:
        while cursor > 0 and bytes_read < max_scan_bytes and not reached_limit:
            step = min(cursor, chunk_bytes, max_scan_bytes - bytes_read)
            new_cursor = cursor - step
            fh.seek(new_cursor)
            raw = fh.read(step)
            if not raw:
                break
            bytes_read += len(raw)

            buf = raw + carry
            parts = buf.split(b"\n")
            if new_cursor > 0:
                carry = parts[0]
                complete_parts = parts[1:]
                pos = new_cursor + len(parts[0]) + 1
            else:
                carry = b""
                complete_parts = parts
                pos = 0

            # Build (byte_offset, line_bytes) preserving exact UTF-8 byte offsets.
            line_entries: list[tuple[int, bytes]] = []
            cur_off = pos
            for part in complete_parts:
                line_entries.append((cur_off, part))
                cur_off += len(part) + 1

            # If reading at EOF and the trailing line is half-written invalid JSON, hold
            # `tail_end_offset` at its start so live delta picks it up once flushed.
            if first_chunk and line_entries:
                last_off, last_bytes = line_entries[-1]
                if before_offset is None and last_bytes.strip():
                    try:
                        parsed_last = _json.loads(last_bytes.decode("utf-8"))
                        if not isinstance(parsed_last, dict):
                            tail_end_offset = last_off
                            line_entries.pop()
                    except (UnicodeDecodeError, ValueError):
                        tail_end_offset = last_off
                        line_entries.pop()
                first_chunk = False
            elif first_chunk and new_cursor == 0:
                first_chunk = False

            if line_entries and line_entries[0][0] < end:
                earliest_complete = line_entries[0][0]

            for off, line_bytes in reversed(line_entries):
                if not line_bytes.strip():
                    continue
                try:
                    rec = _json.loads(line_bytes.decode("utf-8", errors="replace"))
                except ValueError:
                    continue
                if not isinstance(rec, dict):
                    continue
                evs = probe_adapter.parse_record(rec, session_id=session_id)
                if evs or (
                    adapter.provider == "codex"
                    and rec.get("type") in ("session_meta", "turn_context")
                ):
                    rev_records.append((off, rec))
                if evs:
                    for ev in evs:
                        if ev.get("type") in _RENDERABLE_TYPES:
                            renderable_count += 1
                    if renderable_count >= want:
                        first_kept = off
                        reached_limit = True
                        break

            cursor = new_cursor

    if reached_limit and first_kept is not None:
        has_more = first_kept > 0
        next_before: int | None = first_kept if has_more else None
    elif cursor == 0:
        has_more = False
        next_before = None
    else:
        floor = earliest_complete if earliest_complete < end else cursor
        has_more = floor > 0
        next_before = floor if has_more else None

    rev_records.reverse()
    kept_records = [rec for _, rec in rev_records]
    fresh_adapter = get_adapter(provider, allow_sidechain=allow_sidechain)
    events = fresh_adapter.parse_records(kept_records, session_id=session_id)
    return {
        "ok": True,
        "provider": fresh_adapter.provider,
        "events": events,
        "next_before_offset": next_before,
        "has_more": has_more,
        "end_offset": tail_end_offset,
        "inode": inode,
        "size": file_size,
        "context_tokens": _latest_context_tokens(events),
    }


def read_chat_delta(
    provider: str,
    transcript_path: str,
    *,
    session_id: str = "",
    offset: int = 0,
    inode: int = 0,
    max_bytes: int = DEFAULT_MAX_READ_BYTES,
    extra_roots: list[str] | None = None,
    allow_sidechain: bool = False,
) -> dict[str, Any]:
    """Validate transcript path, read newly appended records from (offset, inode), and convert."""
    adapter = get_adapter(provider, allow_sidechain=allow_sidechain)
    eff_extra = normalize_provider_extra_roots(adapter.provider, extra_roots)
    real_path = validate_transcript_path(
        transcript_path,
        provider=adapter.provider,
        extra_roots=eff_extra,
    )
    reader = IncrementalJsonlReader(real_path, offset=offset, inode=inode)
    chunk = reader.read_new(max_bytes=max_bytes)
    # When rebinding/replacing onto a large resumed transcript (>max_bytes), fast-forward
    # directly to the latest tail window instead of replaying from byte 0 (head).
    if (chunk.compacted or (offset == 0 and inode == 0 and max_bytes >= DEFAULT_MAX_READ_BYTES)) and (
        reader.committed_offset < chunk.size
    ):
        hist = read_chat_history(
            adapter.provider,
            real_path,
            session_id=session_id,
            limit=80,
            extra_roots=extra_roots,
            allow_sidechain=allow_sidechain,
        )
        return {
            "ok": True,
            "provider": hist["provider"],
            "events": hist["events"],
            "offset": hist["end_offset"],
            "inode": hist["inode"],
            "size": hist["size"],
            "compacted": True,
            "has_more": hist["has_more"],
            "next_before_offset": hist["next_before_offset"],
            "context_tokens": hist["context_tokens"],
        }
    events = adapter.parse_records(chunk.records, session_id=session_id)
    return {
        "ok": True,
        "provider": adapter.provider,
        "events": events,
        "offset": reader.committed_offset,
        "inode": chunk.inode,
        "size": chunk.size,
        "compacted": chunk.compacted,
        "context_tokens": _latest_context_tokens(events),
    }
