"""Provider registry, detection, and high-level history/delta read helpers.

Pure Python standard library.
"""
from __future__ import annotations

import os
import re
import shlex
from typing import Any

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

_PROVIDER_MAP: dict[str, type[TranscriptAdapter]] = {
    "claude": ClaudeTranscriptAdapter,
    "claude-code": ClaudeTranscriptAdapter,
    "claude_code": ClaudeTranscriptAdapter,
    "agy": AgyTranscriptAdapter,
    "antigravity": AgyTranscriptAdapter,
    "codex": CodexTranscriptAdapter,
    "openai-codex": CodexTranscriptAdapter,
}

_CLAUDE_RE = re.compile(r"(?:^|[\s/\\_-])claude(?:-code)?(?:$|[\s._-])", re.IGNORECASE)
_AGY_RE = re.compile(r"(?:^|[\s/\\_-])(?:agy|antigravity)(?:$|[\s._-])", re.IGNORECASE)
_CODEX_RE = re.compile(r"(?:^|[\s/\\_-])codex(?:$|[\s._-])", re.IGNORECASE)


def get_adapter(provider: str) -> TranscriptAdapter:
    """Return a fresh TranscriptAdapter instance for *provider*."""
    key = (provider or "").strip().lower()
    cls = _PROVIDER_MAP.get(key)
    if cls is None:
        raise ValueError(f"unsupported chat provider: {provider!r}")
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
    return ""


def _detect_from_command(command: str) -> str:
    if not command or not isinstance(command, str):
        return ""
    try:
        tokens = shlex.split(command)
    except ValueError:
        tokens = command.split()

    for tok in tokens:
        if "=" in tok and not tok.startswith("-"):
            # Skip leading env assignments like FOO=bar
            continue
        base = os.path.basename(tok).lower()
        if base in ("claude", "claude-code", "@anthropic-ai/claude-code"):
            return "claude"
        if base in ("agy", "antigravity", "antigravity-cli"):
            return "agy"
        if base in ("codex", "@openai/codex"):
            return "codex"
        if base in ("env", "npx", "node", "python", "python3", "bash", "sh", "zsh"):
            continue
        break

    return _detect_from_text(command)


def detect_provider(
    command: str = "",
    title: str = "",
    hook_meta: dict[str, Any] | None = None,
) -> str:
    """Detect chat provider ('claude', 'agy', 'codex', or 'shell')."""
    if isinstance(hook_meta, dict):
        explicit = str(hook_meta.get("provider") or "").strip().lower()
        if explicit in _PROVIDER_MAP:
            return _PROVIDER_MAP[explicit].provider

        tpath = str(hook_meta.get("transcript_path") or "").replace("\\", "/").lower()
        if "/.claude/projects/" in tpath:
            return "claude"
        if "/.gemini/antigravity-cli/brain/" in tpath:
            return "agy"
        if "/.codex/sessions/" in tpath:
            return "codex"

        if hook_meta.get("hook_event_name") or hook_meta.get("claude_session_id"):
            return "claude"

    from_cmd = _detect_from_command(command)
    if from_cmd:
        return from_cmd

    from_title = _detect_from_text(title)
    if from_title:
        return from_title

    return "shell"


def read_chat_history(
    provider: str,
    transcript_path: str,
    *,
    session_id: str = "",
    before_offset: int | None = None,
    limit: int = 80,
    max_bytes: int = DEFAULT_PAGE_MAX_BYTES,
    extra_roots: list[str] | None = None,
) -> dict[str, Any]:
    """Validate transcript path, read a reverse-paginated page, and convert to ChatEvent v1."""
    adapter = get_adapter(provider)
    real_path = validate_transcript_path(
        transcript_path,
        provider=adapter.provider,
        extra_roots=extra_roots,
    )
    page = IncrementalJsonlReader.read_page(
        real_path,
        before_offset=before_offset,
        limit=limit,
        max_bytes=max_bytes,
    )
    events = adapter.parse_records(page.records, session_id=session_id)
    return {
        "ok": True,
        "provider": adapter.provider,
        "events": events,
        "next_before_offset": page.next_before_offset,
        "has_more": page.has_more,
        "end_offset": page.end_offset,
        "inode": page.inode,
        "size": page.size,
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
) -> dict[str, Any]:
    """Validate transcript path, read newly appended records from (offset, inode), and convert."""
    adapter = get_adapter(provider)
    real_path = validate_transcript_path(
        transcript_path,
        provider=adapter.provider,
        extra_roots=extra_roots,
    )
    reader = IncrementalJsonlReader(real_path, offset=offset, inode=inode)
    chunk = reader.read_new(max_bytes=max_bytes)
    events = adapter.parse_records(chunk.records, session_id=session_id)
    return {
        "ok": True,
        "provider": adapter.provider,
        "events": events,
        "offset": reader.committed_offset,
        "inode": chunk.inode,
        "size": chunk.size,
        "compacted": chunk.compacted,
    }
