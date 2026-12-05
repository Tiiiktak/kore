"""Provider registry, detection, and high-level history/delta read helpers.

Pure Python standard library.
"""
from __future__ import annotations

import json
import os
import re
import shlex
import time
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
    _claude_project_slugs,
    allowed_transcript_roots,
    resolve_provider_transcript,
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
    from_cmd = _detect_from_command(command)

    if isinstance(hook_meta, dict):
        tpath = str(hook_meta.get("transcript_path") or "").replace("\\", "/").lower()
        # AGY can trigger Claude-compatible hooks; transcript path or live command `agy`
        # must always normalize to "agy" rather than "claude".
        if "antigravity-cli/brain/" in tpath:
            return "agy"
        if from_cmd == "agy":
            return "agy"

        explicit = str(hook_meta.get("provider") or hook_meta.get("agent") or "").strip().lower()
        if explicit in _PROVIDER_MAP:
            return _PROVIDER_MAP[explicit].provider

        if "/.claude/projects/" in tpath:
            return "claude"
        if "/.codex/sessions/" in tpath:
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


_CLAUDE_DISCOVER_MAX_AGE_S = 7 * 86400.0


def _collect_claimed_transcripts(
    agent_state_dir: str,
    *,
    exclude_session: str = "",
    live_sessions: set[str] | None = None,
) -> set[str]:
    """Collect realpaths of transcripts already claimed by other sessions in agent-state/.

    Reads only the flat host-local `agent-state/` directory (never recursive, never $HOME).
    """
    claimed: set[str] = set()
    if not agent_state_dir or not os.path.isdir(agent_state_dir):
        return claimed
    try:
        entries = list(os.scandir(agent_state_dir))
    except OSError:
        return claimed

    for entry in entries:
        if not entry.name.endswith(".json"):
            continue
        try:
            if not entry.is_file(follow_symlinks=True):
                continue
        except OSError:
            continue
        stem = entry.name[:-5]
        base_sess = stem.split("__p", 1)[0]
        if exclude_session and (stem == exclude_session or base_sess == exclude_session):
            continue
        if live_sessions is not None and base_sess not in live_sessions:
            continue
        try:
            with open(entry.path, "r", encoding="utf-8") as fh:
                rec = json.load(fh)
        except (OSError, ValueError):
            continue
        if not isinstance(rec, dict):
            continue
        if str(rec.get("state") or "").lower() == "ended":
            continue
        tp = rec.get("transcript_path")
        if isinstance(tp, str) and tp.strip():
            claimed.add(os.path.realpath(os.path.expanduser(tp.strip())))
        panes = rec.get("panes")
        if isinstance(panes, dict):
            for sub in panes.values():
                if isinstance(sub, dict) and str(sub.get("state") or "").lower() != "ended":
                    stp = sub.get("transcript_path")
                    if isinstance(stp, str) and stp.strip():
                        claimed.add(os.path.realpath(os.path.expanduser(stp.strip())))
    return claimed


def _discover_claude_transcript(
    cwd: str,
    *,
    session_name: str = "",
    agent_state_dir: str = "",
    claimed_paths: set[str] | None = None,
    extra_roots: list[str] | None = None,
    live_sessions: set[str] | None = None,
    max_age_s: float = _CLAUDE_DISCOVER_MAX_AGE_S,
) -> tuple[str, str]:
    """O(1) single-directory discovery of a Claude Code transcript from *cwd*.

    Never globs `$HOME` or recurses: only scans `~/.claude/projects/<slug>` via `os.scandir`.
    Excludes `agent-*` subagent files and transcripts already claimed by another session's
    hook metadata in `agent-state/`. Picks the most recently modified `.jsonl` (within
    `max_age_s`, or the sole file if only one exists).
    """
    if not cwd or not isinstance(cwd, str):
        return "", ""
    slugs = _claude_project_slugs(cwd)
    if not slugs:
        return "", ""

    claimed: set[str] = set()
    if claimed_paths:
        for p in claimed_paths:
            if isinstance(p, str) and p.strip():
                claimed.add(os.path.realpath(os.path.expanduser(p.strip())))
    if agent_state_dir:
        claimed.update(
            _collect_claimed_transcripts(
                agent_state_dir,
                exclude_session=session_name,
                live_sessions=live_sessions,
            )
        )

    roots = allowed_transcript_roots(provider="claude", extra_roots=extra_roots)
    now = time.time()
    seen_dirs: set[str] = set()

    for root in roots:
        for slug in slugs:
            proj_dir = os.path.join(root, slug)
            if proj_dir in seen_dirs or not os.path.isdir(proj_dir):
                continue
            seen_dirs.add(proj_dir)
            candidates: list[tuple[float, str, str]] = []
            try:
                with os.scandir(proj_dir) as it:
                    for entry in it:
                        name = entry.name
                        if not name.endswith(".jsonl") or name.startswith("agent-"):
                            continue
                        try:
                            if not entry.is_file(follow_symlinks=True):
                                continue
                            st = entry.stat(follow_symlinks=True)
                        except OSError:
                            continue
                        try:
                            validated = validate_transcript_path(
                                entry.path,
                                provider="claude",
                                extra_roots=extra_roots,
                            )
                        except ValueError:
                            continue
                        if validated in claimed:
                            continue
                        candidates.append((float(st.st_mtime), validated, name[:-6]))
            except OSError:
                continue

            if not candidates:
                continue
            candidates.sort(key=lambda x: x[0], reverse=True)
            if len(candidates) == 1:
                _, best_path, best_sid = candidates[0]
                return best_path, best_sid
            recent = [c for c in candidates if (now - c[0]) <= max_age_s]
            if recent:
                _, best_path, best_sid = recent[0]
                return best_path, best_sid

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
) -> dict[str, Any]:
    """Resolve provider, session_id, and validated transcript path for a session.

    Falls back to O(1) Claude project-slug discovery when `provider == "claude"` and
    hook metadata lacks a valid `transcript_path`.
    """
    hook = hook_meta if isinstance(hook_meta, dict) else {}
    detected = detect_provider(command=command, title=title, hook_meta=hook)

    # Normalize explicit provider; AGY transcript path or `agy` command overrides stale "claude".
    tpath = str(hook.get("transcript_path") or "")
    tpath_low = tpath.replace("\\", "/").lower()
    if "antigravity-cli/brain/" in tpath_low or _detect_from_command(command) == "agy":
        eff_provider = "agy"
    elif provider:
        key = provider.strip().lower()
        eff_provider = _PROVIDER_MAP[key].provider if key in _PROVIDER_MAP else key
    else:
        eff_provider = detected

    if eff_provider == "shell" and tpath:
        eff_provider = "agy" if "antigravity-cli/brain/" in tpath_low else "claude"

    sid = str(hook.get("provider_session_id") or "")
    eff_cwd = cwd or str(hook.get("cwd") or "")

    resolved = resolve_provider_transcript(
        eff_provider,
        session_id=sid,
        transcript_path=tpath,
        cwd=eff_cwd,
        extra_roots=extra_roots,
    )
    if not resolved and eff_provider == "claude" and eff_cwd:
        disc_path, disc_sid = _discover_claude_transcript(
            eff_cwd,
            session_name=session,
            agent_state_dir=agent_state_dir,
            extra_roots=extra_roots,
            live_sessions=live_sessions,
        )
        if disc_path:
            resolved = disc_path
            if not sid and disc_sid:
                sid = disc_sid

    return {
        "provider": eff_provider,
        "provider_session_id": sid,
        "transcript_path": resolved or "",
        "cwd": eff_cwd,
        "state": str(hook.get("state") or "idle"),
        "pane_id": str(hook.get("pane_id") or pane_id or ""),
    }


_RENDERABLE_TYPES = frozenset({
    "user_message",
    "assistant_message",
    "thinking",
    "tool_start",
    "file_change",
    "permission_request",
    "error",
})

_INITIAL_HISTORY_WINDOW = 256 * 1024
_MAX_HISTORY_WINDOW = 16 * 1024 * 1024  # match cccr/claude-chat: widen past huge api-request-blobs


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
    """Validate transcript path, read a renderable-event-counted reverse page, and convert.

    Directly mirrors `claude-chat/src/transcript.ts` (`historyPage`) and `cccr/server/chat.py`:
    - Widens the reverse byte window geometrically (256 KiB -> 1 MiB -> 4 MiB -> 16 MiB)
      so transcripts full of `api-request-blob` noise still return a full page of real
      visible chat events.
    - Tracks exact UTF-8 byte offsets per JSONL record and slices cleanly at `first_kept_offset`
      so `limit` is honored accurately and `tool_start`/`tool_result` stay paired.
    """
    import json as _json  # noqa: PLC0415

    adapter = get_adapter(provider)
    real_path = validate_transcript_path(
        transcript_path,
        provider=adapter.provider,
        extra_roots=extra_roots,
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
    window = max(_INITIAL_HISTORY_WINDOW, min(int(max_bytes), _MAX_HISTORY_WINDOW))
    tail_end_offset = end

    while True:
        start = max(0, end - window)
        with open(real_path, "rb") as fh:
            fh.seek(start)
            raw = fh.read(end - start)

        # Split into (byte_offset, line_bytes) preserving exact byte offsets for UTF-8 safety.
        parts = raw.split(b"\n")
        line_entries: list[tuple[int, bytes]] = []
        pos = start
        for part in parts:
            line_entries.append((pos, part))
            pos += len(part) + 1

        # Starting mid-file slices the leading record in half — drop it.
        if start > 0 and line_entries:
            line_entries.pop(0)

        # If reading at EOF and the trailing line is half-written invalid JSON, hold
        # `tail_end_offset` at its start so live delta picks it up once flushed.
        tail_end_offset = end
        if before_offset is None and line_entries:
            last_off, last_bytes = line_entries[-1]
            if last_bytes.strip():
                try:
                    parsed_last = _json.loads(last_bytes.decode("utf-8"))
                    if not isinstance(parsed_last, dict):
                        tail_end_offset = last_off
                        line_entries.pop()
                except (UnicodeDecodeError, ValueError):
                    tail_end_offset = last_off
                    line_entries.pop()

        probe_adapter = get_adapter(provider)
        parsed_records: list[tuple[int, dict[str, Any]]] = []
        collected: list[tuple[int, dict[str, Any]]] = []
        for off, line_bytes in line_entries:
            if not line_bytes.strip():
                continue
            try:
                rec = _json.loads(line_bytes.decode("utf-8", errors="replace"))
            except ValueError:
                continue
            if not isinstance(rec, dict):
                continue
            parsed_records.append((off, rec))
            for ev in probe_adapter.parse_record(rec, session_id=session_id):
                collected.append((off, ev))

        renderable = [c for c in collected if c[1].get("type") in _RENDERABLE_TYPES]
        exhausted = start == 0 or window >= _MAX_HISTORY_WINDOW
        if len(renderable) >= want or exhausted:
            if len(renderable) > want:
                first_kept = renderable[-want][0]
            elif collected:
                first_kept = collected[0][0]
            else:
                first_kept = start

            kept_records = [rec for off, rec in parsed_records if off >= first_kept]
            fresh_adapter = get_adapter(provider)
            events = fresh_adapter.parse_records(kept_records, session_id=session_id)
            has_more = first_kept > 0
            return {
                "ok": True,
                "provider": fresh_adapter.provider,
                "events": events,
                "next_before_offset": first_kept if has_more else None,
                "has_more": has_more,
                "end_offset": tail_end_offset,
                "inode": inode,
                "size": file_size,
            }

        window = min(window * 4, _MAX_HISTORY_WINDOW)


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
