"""Safe, incremental, UTF-8-aware JSONL transcript reader and path validator.

Pure Python standard library. Never recursively globs $HOME on hot paths.
"""
from __future__ import annotations

import json
import os
import re
from typing import Any, NamedTuple

DEFAULT_MAX_READ_BYTES = 2 * 1024 * 1024
DEFAULT_PAGE_MAX_BYTES = 512 * 1024
DEFAULT_PAGE_CHUNK_BYTES = 64 * 1024
MAX_SINGLE_LINE_BYTES = 8 * 1024 * 1024

_CODEX_MAX_SCAN_DIRS = 64
_CODEX_MAX_SCAN_FILES = 2048

_PROVIDER_RELATIVE_ROOTS: dict[str, tuple[str, ...]] = {
    "claude": (os.path.join(".claude", "projects"),),
    "agy": (os.path.join(".gemini", "antigravity-cli", "brain"),),
    "codex": (
        os.path.join(".codex", "sessions"),
        os.path.join(".ducx", "sessions"),
    ),
    "acp": (
        os.path.join(".local", "share", "opencode"),
        ".opencode",
        ".kiro",
        ".pi",
        ".muse",
        ".aider",
    ),
}

_PROVIDER_ALIASES: dict[str, str] = {
    "claude": "claude",
    "claude-code": "claude",
    "claude_code": "claude",
    "agy": "agy",
    "antigravity": "agy",
    "codex": "codex",
    "openai-codex": "codex",
    "ducx": "codex",
    "ducxmax": "codex",
    "acp": "acp",
    "opencode": "acp",
    "kiro": "acp",
    "kiro-cli": "acp",
    "pi": "acp",
    "muse": "acp",
    "aider": "acp",
}

_SAFE_ID_RE = re.compile(r"^[A-Za-z0-9._-]+$")


class ReadChunk(NamedTuple):
    """Result of an incremental JSONL read."""

    records: list[dict[str, Any]]
    offset: int
    compacted: bool
    inode: int
    size: int


class PageResult(NamedTuple):
    """Result of a reverse-chunked JSONL page read."""

    records: list[dict[str, Any]]
    next_before_offset: int | None
    has_more: bool
    end_offset: int
    inode: int
    size: int


def _normalize_provider(provider: str) -> str:
    key = (provider or "").strip().lower()
    return _PROVIDER_ALIASES.get(key, key)


def _env_extra_roots() -> list[str]:
    raw = os.environ.get("KORE_CHAT_TRANSCRIPT_ROOTS", "")
    if not raw:
        return []
    return [part.strip() for part in raw.split(os.pathsep) if part.strip()]


def allowed_transcript_roots(
    provider: str = "",
    extra_roots: list[str] | None = None,
) -> list[str]:
    """Return canonicalized allowed root directories for transcript files."""
    home = os.path.expanduser("~")
    norm = _normalize_provider(provider)
    raw_roots: list[str] = []

    if norm in _PROVIDER_RELATIVE_ROOTS:
        for rel in _PROVIDER_RELATIVE_ROOTS[norm]:
            raw_roots.append(os.path.join(home, rel))
    else:
        for rels in _PROVIDER_RELATIVE_ROOTS.values():
            for rel in rels:
                raw_roots.append(os.path.join(home, rel))

    if norm in ("", "codex"):
        for env_key in ("CODEX_HOME", "DUCX_HOME"):
            env_dir = (os.environ.get(env_key) or "").strip()
            if env_dir:
                raw_roots.append(os.path.join(env_dir, "sessions"))
    if norm in ("", "claude"):
        claude_cfg = (os.environ.get("CLAUDE_CONFIG_DIR") or "").strip()
        if claude_cfg:
            raw_roots.append(os.path.join(claude_cfg, "projects"))

    raw_roots.extend(_env_extra_roots())
    if extra_roots:
        raw_roots.extend(extra_roots)

    seen: set[str] = set()
    out: list[str] = []
    for root in raw_roots:
        if not root or not isinstance(root, str) or "\x00" in root:
            continue
        real_root = os.path.realpath(os.path.expanduser(root))
        if real_root not in seen:
            seen.add(real_root)
            out.append(real_root)
    return out


def validate_transcript_path(
    path: str,
    provider: str = "",
    extra_roots: list[str] | None = None,
) -> str:
    """Canonicalize *path* and enforce allowed transcript root + `.jsonl` constraints.

    Fails closed by raising ``ValueError`` on path traversal, symlinks escaping
    allowed roots, directories, or non-``.jsonl`` files.
    """
    if not isinstance(path, str) or not path.strip():
        raise ValueError("transcript path must be a non-empty string")
    if "\x00" in path:
        raise ValueError("transcript path contains null byte")

    expanded = os.path.expanduser(path.strip())
    if os.path.islink(expanded) and not os.path.exists(expanded):
        raise ValueError(f"transcript path is a dangling symlink: {expanded!r}")
    real_path = os.path.realpath(expanded)

    if not real_path.lower().endswith(".jsonl"):
        raise ValueError(f"transcript path must end with .jsonl: {real_path!r}")

    if os.path.exists(real_path) and not os.path.isfile(real_path):
        raise ValueError(f"transcript path is not a regular file: {real_path!r}")

    roots = allowed_transcript_roots(provider=provider, extra_roots=extra_roots)
    for root in roots:
        try:
            common = os.path.commonpath([real_path, root])
        except ValueError:
            continue
        if common == root and real_path != root:
            return real_path

    raise ValueError(f"transcript path outside allowed roots: {real_path!r}")


def _parse_jsonl_line(raw_line: bytes) -> dict[str, Any] | None:
    stripped = raw_line.strip()
    if not stripped:
        return None
    try:
        text = stripped.decode("utf-8", errors="replace")
        obj = json.loads(text)
    except (json.JSONDecodeError, ValueError):
        return None
    return obj if isinstance(obj, dict) else None


class IncrementalJsonlReader:
    """UTF-8-safe incremental JSONL reader with compaction/replacement recovery."""

    def __init__(
        self,
        path: str,
        *,
        offset: int = 0,
        inode: int = 0,
        partial_buf: bytes = b"",
    ) -> None:
        self.path = path
        self.offset = max(0, int(offset))
        self.inode = int(inode)
        self.size = 0
        self.partial_buf = bytes(partial_buf)

    @property
    def committed_offset(self) -> int:
        """Byte offset immediately after the last complete newline-terminated line."""
        return max(0, self.offset - len(self.partial_buf))

    def read_new(self, max_bytes: int = DEFAULT_MAX_READ_BYTES) -> ReadChunk:
        """Read newly appended JSONL records without splitting UTF-8 or partial lines."""
        try:
            st = os.stat(self.path)
        except FileNotFoundError:
            self.size = 0
            return ReadChunk([], self.offset, False, self.inode, 0)

        compacted = False
        if (self.inode and st.st_ino != self.inode) or st.st_size < self.offset:
            compacted = True
            self.offset = 0
            self.partial_buf = b""

        self.inode = st.st_ino
        self.size = st.st_size

        avail = st.st_size - self.offset
        if avail <= 0:
            return ReadChunk([], self.offset, compacted, self.inode, self.size)

        to_read = min(avail, int(max_bytes)) if max_bytes > 0 else avail
        with open(self.path, "rb") as fh:
            fh.seek(self.offset)
            chunk = fh.read(to_read)

        if not chunk:
            return ReadChunk([], self.offset, compacted, self.inode, self.size)

        self.offset += len(chunk)
        combined = self.partial_buf + chunk
        lines = combined.split(b"\n")
        self.partial_buf = lines.pop()

        # Guard against unbounded memory growth on pathological files with no newlines.
        if len(self.partial_buf) > MAX_SINGLE_LINE_BYTES:
            self.partial_buf = b""

        records: list[dict[str, Any]] = []
        for raw_line in lines:
            rec = _parse_jsonl_line(raw_line)
            if rec is not None:
                records.append(rec)

        return ReadChunk(
            records=records,
            offset=self.offset,
            compacted=compacted,
            inode=self.inode,
            size=self.size,
        )

    @staticmethod
    def read_page(
        path: str,
        *,
        before_offset: int | None = None,
        limit: int = 80,
        max_bytes: int = DEFAULT_PAGE_MAX_BYTES,
    ) -> PageResult:
        """Reverse-chunked JSONL pagination from EOF (or *before_offset*).

        Reads backwards in bounded chunks so opening a multi-megabyte JSONL only
        touches the tail window. Returns records in chronological order.
        """
        try:
            st = os.stat(path)
        except FileNotFoundError:
            return PageResult([], None, False, 0, 0, 0)

        file_size = st.st_size
        inode = st.st_ino
        limit = max(1, int(limit))
        budget = max(1, int(max_bytes))
        hard_budget = max(budget, MAX_SINGLE_LINE_BYTES)

        end_pos = file_size if before_offset is None else max(0, min(int(before_offset), file_size))
        if end_pos == 0:
            return PageResult([], None, False, 0, inode, file_size)

        chunk_step = min(DEFAULT_PAGE_CHUNK_BYTES, budget)
        cursor = end_pos
        bytes_read = 0
        carry = b""
        collected: list[tuple[int, dict[str, Any]]] = []
        tail_end_offset = end_pos
        first_chunk = True

        with open(path, "rb") as fh:
            while cursor > 0 and len(collected) < limit:
                if bytes_read >= budget:
                    # Only extend past max_bytes if we haven't finished even one record
                    # due to a single very long line spanning the chunk boundary.
                    if collected or bytes_read >= hard_budget:
                        break
                    step = min(cursor, DEFAULT_PAGE_CHUNK_BYTES, hard_budget - bytes_read)
                else:
                    step = min(cursor, chunk_step, budget - bytes_read)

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

                # Build (byte_start, raw_line, is_trailing_unterminated) tuples.
                line_entries: list[tuple[int, bytes, bool]] = []
                cur = pos
                total_complete = len(complete_parts)
                for idx, part in enumerate(complete_parts):
                    is_last_in_file = first_chunk and (idx == total_complete - 1)
                    line_entries.append((cur, part, is_last_in_file))
                    cur += len(part) + 1

                if first_chunk and complete_parts:
                    last_start, last_bytes, _ = line_entries[-1]
                    # If the file does not end with '\n' and the trailing fragment is
                    # not yet valid JSON, keep tail_end_offset at its start so live
                    # delta tailing picks it up once the writer finishes flushing.
                    if before_offset is None and last_bytes.strip():
                        if _parse_jsonl_line(last_bytes) is None:
                            tail_end_offset = last_start
                    first_chunk = False
                elif first_chunk and new_cursor == 0:
                    first_chunk = False

                for line_start, raw_line, _ in reversed(line_entries):
                    rec = _parse_jsonl_line(raw_line)
                    if rec is not None:
                        collected.append((line_start, rec))
                        if len(collected) >= limit:
                            break

                cursor = new_cursor

        collected.reverse()
        records = [rec for _, rec in collected]

        if collected:
            oldest_start = collected[0][0]
            has_more = oldest_start > 0
            next_before: int | None = oldest_start if has_more else None
        else:
            if cursor > 0:
                has_more = True
                next_before = cursor + len(carry) if carry else cursor
            else:
                has_more = False
                next_before = None

        return PageResult(
            records=records,
            next_before_offset=next_before,
            has_more=has_more,
            end_offset=tail_end_offset,
            inode=inode,
            size=file_size,
        )


read_page = IncrementalJsonlReader.read_page


def _claude_project_slugs(cwd: str) -> list[str]:
    """Derive deterministic O(1) Claude Code project directory slug candidates."""
    if not cwd or not isinstance(cwd, str):
        return []
    candidates: list[str] = []
    paths = [cwd.rstrip("/") or "/"]
    real_cwd = os.path.realpath(cwd)
    if real_cwd and real_cwd not in paths:
        paths.append(real_cwd)

    for p in paths:
        slug_norm = re.sub(r"[^A-Za-z0-9-]", "-", p)
        slug_slash = p.replace("/", "-")
        for slug in (slug_norm, slug_slash):
            if slug and slug not in candidates:
                candidates.append(slug)
    return candidates


def _is_safe_session_id(session_id: str) -> bool:
    return bool(session_id) and bool(_SAFE_ID_RE.match(session_id)) and ".." not in session_id


def _find_codex_session(roots: list[str], session_id: str) -> str | None:
    """Bounded reverse-chronological lookup inside ~/.codex/sessions (never globs $HOME)."""
    suffix = f"{session_id}.jsonl"

    for root in roots:
        if not os.path.isdir(root):
            continue
        direct = os.path.join(root, suffix)
        if os.path.isfile(direct):
            return direct

        # Walk up to depth 3 (YYYY/MM/DD) newest-first with strict per-root caps.
        scanned_dirs = 0
        scanned_files = 0
        stack: list[tuple[str, int]] = [(root, 0)]
        while stack and scanned_dirs < _CODEX_MAX_SCAN_DIRS and scanned_files < _CODEX_MAX_SCAN_FILES:
            cur_dir, depth = stack.pop()
            scanned_dirs += 1
            try:
                entries = sorted(os.scandir(cur_dir), key=lambda e: e.name)
            except OSError:
                continue

            subdirs: list[str] = []
            for entry in reversed(entries):
                if entry.is_file(follow_symlinks=False):
                    scanned_files += 1
                    name = entry.name
                    if name.endswith(".jsonl") and (name == suffix or session_id in name):
                        return entry.path
                    if scanned_files >= _CODEX_MAX_SCAN_FILES:
                        break
                elif depth < 3 and entry.is_dir(follow_symlinks=False):
                    subdirs.append(entry.path)
            # Push ascending so newest (highest YYYY/MM/DD) pops first.
            for sd in reversed(subdirs):
                stack.append((sd, depth + 1))

    return None


def resolve_provider_transcript(
    provider: str,
    *,
    session_id: str = "",
    transcript_path: str = "",
    cwd: str = "",
    extra_roots: list[str] | None = None,
) -> str | None:
    """Resolve a validated transcript JSONL path without recursively globbing $HOME."""
    norm = _normalize_provider(provider)

    # 1. Explicit transcript_path from Hook metadata always wins if valid & present.
    if transcript_path:
        try:
            validated = validate_transcript_path(
                transcript_path,
                provider=norm,
                extra_roots=extra_roots,
            )
        except ValueError:
            return None
        if os.path.isfile(validated):
            # For Antigravity transcript import: if a hook names
            # compact `transcript.jsonl`, prefer the sibling `transcript_full.jsonl`
            # when readable so tool outputs are not truncated.
            if os.path.basename(validated) == "transcript.jsonl":
                full_cand = os.path.join(os.path.dirname(validated), "transcript_full.jsonl")
                if os.path.isfile(full_cand):
                    try:
                        return validate_transcript_path(
                            full_cand, provider=norm, extra_roots=extra_roots
                        )
                    except ValueError:
                        pass
            return validated

    if not _is_safe_session_id(session_id):
        return None

    roots = allowed_transcript_roots(provider=norm, extra_roots=extra_roots)

    # 2. Antigravity: O(1) direct stat under brain/<session_id>/.system_generated/logs/
    if norm == "agy":
        for root in roots:
            log_dir = os.path.join(root, session_id, ".system_generated", "logs")
            for fname in ("transcript_full.jsonl", "transcript.jsonl"):
                cand = os.path.join(log_dir, fname)
                if os.path.isfile(cand):
                    try:
                        return validate_transcript_path(cand, provider="agy", extra_roots=extra_roots)
                    except ValueError:
                        continue
        return None

    # 3. Claude Code: O(1) direct stat via derived project slug
    if norm == "claude" and cwd:
        slugs = _claude_project_slugs(cwd)
        for root in roots:
            for slug in slugs:
                cand = os.path.join(root, slug, f"{session_id}.jsonl")
                if os.path.isfile(cand):
                    try:
                        return validate_transcript_path(cand, provider="claude", extra_roots=extra_roots)
                    except ValueError:
                        continue
        return None

    # 4. Codex: bounded lookup inside ~/.codex/sessions only
    if norm == "codex":
        found = _find_codex_session(roots, session_id)
        if found:
            try:
                return validate_transcript_path(found, provider="codex", extra_roots=extra_roots)
            except ValueError:
                return None

    return None
