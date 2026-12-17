"""Universal Adapter-Driven SessionBinder, ExclusiveClaimTable, first_prompt & TitleGenerator.

Single convergent binding engine shared across `native-pty` AND `tmux` (local & remote nodes):
- Pass 1 (Deterministic): Plain-shell guard -> PID/FD/Cmdline ground truth -> Verified hook
  (with `hook_pid` + `hook_pid_start_ticks` verification).
- Pass 2 (Collision-Free Correlation): Unclaimed CWD candidates + screen fingerprinting,
  strictly protected by `ExclusiveClaimTable` so 2+ sibling terminals in the exact same `cwd`
  running the same agent NEVER cross-bind.
- O(1) mtime-cached `extract_first_prompt()` across Claude, Codex/DUCX, AGY, ACP, Structured.
- Pluggable `TitleGenerator` registry + strict `user > llm > first_prompt > cwd` display title
  cascade.

Pure Python standard library.
"""
from __future__ import annotations

import json
import os
import re
import threading
import time
from collections import OrderedDict
from dataclasses import dataclass
from typing import Any, Callable, Optional, Protocol, Sequence

from kore.chat.transcript import (
    _is_safe_session_id,
    resolve_provider_transcript,
    validate_transcript_path,
)
from .base import (
    BoundTerminalInfo,
    ProviderBindHit,
    TerminalProcessSnapshot,
    TranscriptCandidate,
    clean_prompt_preview,
    is_agy_subagent_transcript,
    is_same_process,
    is_subagent_transcript_path,
    normalize_fg_process,
    read_pid_start_ticks,
    read_proc_boot_time,
    read_proc_start_epoch,
)
from .drivers import (
    ProviderRegistry,
    collect_explicit_provider_roots,
    get_default_registry,
    normalize_provider_extra_roots,
)

# ------------------------------------------------------------------ constants & helpers

_PROMPT_CACHE_LOCK = threading.Lock()
_PROMPT_CACHE: OrderedDict[tuple[str, str, int, int, str, tuple[str, ...]], tuple[str, str, float]] = OrderedDict()
_PROMPT_CACHE_MAX = 512
_PROMPT_EMPTY_TITLE_TTL_S = 5.0

_ANSI_RE = re.compile(r"\x1b\[[0-9;:?]*[A-Za-z]|\x1b\][^\x07]*\x07|\x1b[()][AB012]")
_RULE_LINE_RE = re.compile(r"^[\s─━╭╰│╯╮┌┐└┘\-_=]{6,}$")
_SPINNER_LINE_RE = re.compile(
    r"^\s*[·✢✳✶✻✽*⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏]\s+[A-Z][^…]{1,48}…\s*(?:\(.*\))?\s*$"
)
_PAST_DURATION_RE = re.compile(r"^[A-Z][a-z-]+ed for \d+\s*[hms]\b|·\s*done\b")
_LEADING_GLYPH_RE = re.compile(r"^[\s│|●❯>⎿•\-*·✢✳✶✻✽]+")
_WS_RE = re.compile(r"\s+")
_AGY_BRAIN_RE = re.compile(r"(?:antigravity-cli/)?brain/([A-Za-z0-9._-]+)/", re.IGNORECASE)
_CODEX_ROLLOUT_ID_RE = re.compile(
    r"rollout-\d{4}-\d{2}-\d{2}T\d{2}-\d{2}-\d{2}-([A-Za-z0-9._-]+)\.jsonl$",
    re.IGNORECASE,
)

_SCREEN_TAIL_READ_BYTES = 128 * 1024
_SCREEN_MAX_CANDIDATES = 12

_SCREEN_CHROME_SUBSTRINGS = (
    "bypass permissions",
    "auto mode on",
    "accept edits on",
    "plan mode on",
    "manual mode on",
    "shift+tab",
    "esc to interrupt",
    "esc to cancel",
    "new task?",
    "/clear to save",
    "? for shortcuts",
    "← for agents",
    "api usage billing",
    "claude code v",
    "welcome back",
    "for getting started",
    "enter to select",
    "↑/↓ to navigate",
    "ctrl+o to expand",
    "⏵⏵",
)

_CLAUDE_NOISE_TYPES = frozenset({
    "queue-operation",
    "attachment",
    "api-request",
    "api-request-shape",
    "api-request-blob",
    "last-prompt",
    "cost-state",
    "atis-latch",
    "progress",
    "file-history-snapshot",
    "mode",
    "permission-mode",
    "tools-used",
})

CONFIDENCE_RANK_FD = 40
CONFIDENCE_RANK_CMDLINE = 35
CONFIDENCE_RANK_HOOK_PID_VERIFIED = 35
CONFIDENCE_RANK_HOOK = 25
CONFIDENCE_RANK_CORRELATED_SCREEN = 20
CONFIDENCE_RANK_CORRELATED_SINGLE = 10

_NON_SHELL_PROVIDERS = frozenset({"claude", "codex", "agy", "acp"})
_LAST_KNOWN_MAX = 512


# ------------------------------------------------------------------ ExclusiveClaimTable


@dataclass
class ClaimEntry:
    """Exclusive 1-to-1 binding claim for a single provider conversation."""

    transcript_key: str  # canonical `f"{provider}:{session_id}"` or realpath
    entity_id: str  # immutable terminal entity_id (fallback `f"{runtime}:{session}"`)
    session: str
    agent_pid: int
    agent_start_ticks: int
    confidence: str  # "hook" | "fd" | "cmdline" | "correlated"
    confidence_rank: int
    claimed_at: float
    transcript_path: str = ""
    provider: str = ""


class ExclusiveClaimTable:
    """Thread-safe 1-to-1 claim table (`transcript_key <-> entity_id`).

    Guarantees two live terminals can NEVER bind to the same conversation transcript,
    even when running the same agent inside the exact same `cwd`.
    """

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._by_key: dict[str, ClaimEntry] = {}
        self._by_entity: dict[str, str] = {}
        self._path_to_key: dict[str, str] = {}

    @staticmethod
    def make_key(provider: str, session_id: str = "", transcript_path: str = "") -> str:
        prov = (provider or "").strip().lower()
        sid = (session_id or "").strip()
        if prov and sid:
            return f"{prov}:{sid}"
        if transcript_path:
            return os.path.realpath(os.path.expanduser(transcript_path))
        return ""

    def _remove_key_locked(self, key: str) -> None:
        old = self._by_key.pop(key, None)
        if old is None:
            return
        if self._by_entity.get(old.entity_id) == key:
            self._by_entity.pop(old.entity_id, None)
        if old.transcript_path:
            rp = os.path.realpath(os.path.expanduser(old.transcript_path))
            if self._path_to_key.get(rp) == key:
                self._path_to_key.pop(rp, None)

    def release_entity(self, entity_id: str) -> None:
        if not entity_id:
            return
        with self._lock:
            old_key = self._by_entity.pop(entity_id, None)
            if old_key:
                self._remove_key_locked(old_key)

    def evict_stale(
        self,
        live_entities: set[str],
        *,
        proc_root: str = "/proc",
        full_universe: bool = True,
    ) -> int:
        """Evict claims whose terminal vanished or whose agent PID/start_ticks exited."""
        evicted = 0
        has_proc = bool(proc_root and os.path.isdir(proc_root))
        with self._lock:
            to_drop: list[str] = []
            for key, entry in self._by_key.items():
                if full_universe and entry.entity_id not in live_entities:
                    to_drop.append(key)
                    continue
                if entry.agent_pid > 0 and has_proc:
                    if not is_same_process(entry.agent_pid, entry.agent_start_ticks, proc_root=proc_root):
                        to_drop.append(key)
            for key in to_drop:
                self._remove_key_locked(key)
                evicted += 1
        return evicted

    def claim(self, entry: ClaimEntry) -> bool:
        """Attempt to claim `entry.transcript_key` for `entry.entity_id`.

        Higher `confidence_rank` preempts a lower-rank claim; equal-rank conflict keeps
        the existing live owner and returns `False`.
        """
        if not entry.transcript_key or not entry.entity_id:
            return False
        real_path = (
            os.path.realpath(os.path.expanduser(entry.transcript_path))
            if entry.transcript_path
            else ""
        )
        with self._lock:
            # Check primary key conflict and secondary realpath conflict.
            conflict_keys: set[str] = set()
            existing = self._by_key.get(entry.transcript_key)
            if existing is not None and existing.entity_id != entry.entity_id:
                conflict_keys.add(existing.transcript_key)
            if real_path:
                mapped_key = self._path_to_key.get(real_path)
                if mapped_key and mapped_key in self._by_key:
                    other = self._by_key[mapped_key]
                    if other.entity_id != entry.entity_id:
                        conflict_keys.add(mapped_key)

            for ckey in conflict_keys:
                other = self._by_key[ckey]
                if entry.confidence_rank <= other.confidence_rank:
                    return False

            # Preempt any strictly lower-rank conflicts.
            for ckey in conflict_keys:
                self._remove_key_locked(ckey)

            # Release entity's previous claim if switching to a new conversation.
            prev_key = self._by_entity.get(entry.entity_id)
            if prev_key and prev_key != entry.transcript_key:
                self._remove_key_locked(prev_key)

            self._by_key[entry.transcript_key] = entry
            self._by_entity[entry.entity_id] = entry.transcript_key
            if real_path:
                self._path_to_key[real_path] = entry.transcript_key
            return True

    def claimed_keys_except(self, entity_id: str) -> set[str]:
        """Return all transcript keys and realpaths currently claimed by OTHER entities."""
        out: set[str] = set()
        with self._lock:
            for key, entry in self._by_key.items():
                if entry.entity_id == entity_id:
                    continue
                out.add(key)
                if entry.transcript_path:
                    out.add(os.path.realpath(os.path.expanduser(entry.transcript_path)))
        return out

    def owner_of(self, transcript_key: str) -> ClaimEntry | None:
        with self._lock:
            return self._by_key.get(transcript_key)

    def claim_for_entity(self, entity_id: str) -> ClaimEntry | None:
        if not entity_id:
            return None
        with self._lock:
            key = self._by_entity.get(entity_id)
            if not key:
                return None
            return self._by_key.get(key)

    def clear(self) -> None:
        with self._lock:
            self._by_key.clear()
            self._by_entity.clear()
            self._path_to_key.clear()


# ------------------------------------------------------------------ O(1) mtime-cached first_prompt


def _extract_structured_prompt_and_title(transcript_path: str) -> tuple[str, str]:
    if not transcript_path or not os.path.isfile(transcript_path):
        return "", ""
    # Support both `meta.json` and JSONL structured event ledgers.
    if transcript_path.endswith(".json"):
        try:
            with open(transcript_path, "r", encoding="utf-8") as fh:
                meta = json.load(fh)
            if isinstance(meta, dict):
                fp = clean_prompt_preview(str(meta.get("first_prompt") or ""))
                nt = clean_prompt_preview(str(meta.get("title") or ""), max_chars=120)
                return fp, nt
        except (OSError, ValueError):
            return "", ""
    first_prompt = ""
    native_title = ""
    try:
        with open(transcript_path, "rb") as fh:
            head = fh.read(64 * 1024)
        for lb in head.split(b"\n"):
            if not lb.strip():
                continue
            try:
                rec = json.loads(lb.decode("utf-8", errors="replace"))
            except ValueError:
                continue
            if not isinstance(rec, dict):
                continue
            rtype = str(rec.get("type") or "").lower()
            if rtype == "user_message" and not first_prompt:
                cand = clean_prompt_preview(str(rec.get("text") or rec.get("content") or ""))
                if cand:
                    first_prompt = cand
            elif rtype in ("session_info", "title") and not native_title:
                cand = clean_prompt_preview(str(rec.get("title") or ""), max_chars=120)
                if cand:
                    native_title = cand
            if first_prompt and native_title:
                break
    except OSError:
        pass
    return first_prompt, native_title


def extract_prompt_and_title(
    provider: str,
    transcript_path: str,
    session_id: str = "",
    *,
    extra_roots: Sequence[str] | None = None,
    registry: ProviderRegistry | None = None,
) -> tuple[str, str]:
    """O(1) mtime-cached `(first_prompt, native_title)` extractor for all providers."""
    reg = registry or get_default_registry()
    norm_prov = reg.resolve_id(provider) or (provider or "").strip().lower()
    if norm_prov == "shell":
        return "", ""

    real_path = ""
    mtime_ns = 0
    size = 0
    if transcript_path:
        real_path = os.path.realpath(os.path.expanduser(transcript_path))
        try:
            st = os.stat(real_path)
            mtime_ns = int(getattr(st, "st_mtime_ns", int(st.st_mtime * 1e9)))
            size = int(st.st_size)
        except OSError:
            real_path = ""

    extra_key = tuple(str(r) for r in (extra_roots or ()) if r)
    cache_key = (norm_prov, real_path, mtime_ns, size, session_id.strip(), extra_key)
    now_mono = time.monotonic()
    if real_path:
        with _PROMPT_CACHE_LOCK:
            cached = _PROMPT_CACHE.get(cache_key)
            if cached is not None:
                fp_c, nt_c, ts_c = cached
                if nt_c or (now_mono - ts_c) < _PROMPT_EMPTY_TITLE_TTL_S:
                    _PROMPT_CACHE.move_to_end(cache_key)
                    return fp_c, nt_c
                _PROMPT_CACHE.pop(cache_key, None)

    if norm_prov == "structured":
        res = _extract_structured_prompt_and_title(real_path)
    else:
        drv = reg.get(norm_prov)
        if drv is not None:
            res = drv.extract_prompt_and_title(
                real_path or transcript_path,
                session_id=session_id,
                extra_roots=extra_roots,
            )
        else:
            res = _extract_structured_prompt_and_title(real_path)

    if real_path:
        with _PROMPT_CACHE_LOCK:
            _PROMPT_CACHE[cache_key] = (res[0], res[1], time.monotonic())
            _PROMPT_CACHE.move_to_end(cache_key)
            while len(_PROMPT_CACHE) > _PROMPT_CACHE_MAX:
                _PROMPT_CACHE.popitem(last=False)
    return res


def extract_first_prompt(
    provider: str,
    transcript_path: str,
    session_id: str = "",
    *,
    extra_roots: Sequence[str] | None = None,
    registry: ProviderRegistry | None = None,
) -> str:
    """O(1) mtime-cached first user utterance extractor for Claude, Codex/DUCX, AGY, ACP, Structured."""
    prompt, _title = extract_prompt_and_title(
        provider,
        transcript_path,
        session_id=session_id,
        extra_roots=extra_roots,
        registry=registry,
    )
    return prompt


def clear_prompt_cache() -> None:
    with _PROMPT_CACHE_LOCK:
        _PROMPT_CACHE.clear()


# ------------------------------------------------------------------ Pluggable TitleGenerator


class TitleGenerator(Protocol):
    """Pluggable title generator interface (e.g. lightweight LLM summarizer)."""

    def generate(
        self,
        *,
        provider: str,
        first_prompt: str,
        cwd: str,
        session_id: str = "",
    ) -> str | None: ...


TitleGeneratorFn = Callable[..., Optional[str]]

_TITLE_GEN_LOCK = threading.Lock()
_TITLE_GENERATOR: TitleGenerator | TitleGeneratorFn | None = None


def register_title_generator(fn: TitleGenerator | TitleGeneratorFn | None) -> None:
    """Register (or clear when `None`) the pluggable LLM `TitleGenerator`."""
    global _TITLE_GENERATOR
    with _TITLE_GEN_LOCK:
        _TITLE_GENERATOR = fn


def get_title_generator() -> TitleGenerator | TitleGeneratorFn | None:
    with _TITLE_GEN_LOCK:
        return _TITLE_GENERATOR


def invoke_title_generator(
    *,
    provider: str,
    first_prompt: str,
    cwd: str,
    session_id: str = "",
) -> str:
    """Run the registered `TitleGenerator` if present, safely returning a cleaned title or `''`."""
    gen = get_title_generator()
    if gen is None or not first_prompt:
        return ""
    try:
        if hasattr(gen, "generate") and callable(gen.generate):
            raw = gen.generate(
                provider=provider,
                first_prompt=first_prompt,
                cwd=cwd,
                session_id=session_id,
            )
        elif callable(gen):
            raw = gen(
                provider=provider,
                first_prompt=first_prompt,
                cwd=cwd,
                session_id=session_id,
            )
        else:
            raw = None
    except Exception:  # noqa: BLE001 - pluggable generator must never break roster
        return ""
    if isinstance(raw, str) and raw.strip():
        return clean_prompt_preview(raw, max_chars=80)
    return ""


def _cwd_display_basename(cwd: str) -> str:
    raw = (cwd or "").strip()
    if not raw:
        return "~"
    home = os.path.realpath(os.path.expanduser("~"))
    try:
        real = os.path.realpath(os.path.expanduser(raw))
    except OSError:
        real = raw
    if real == home or raw == "~":
        return "~"
    base = os.path.basename(raw.rstrip("/"))
    return base or "/"


def resolve_display_title(
    *,
    user_title: str = "",
    llm_title: str = "",
    native_title: str = "",
    first_prompt: str = "",
    cwd: str = "",
    session_name: str = "",
) -> tuple[str, str]:
    """Resolve `(display_title, title_source)` with strict priority `user > llm > first_prompt > cwd`."""
    u = clean_prompt_preview(user_title, max_chars=80)
    if u:
        return u, "user"
    lt = clean_prompt_preview(llm_title, max_chars=80) or clean_prompt_preview(native_title, max_chars=80)
    if lt:
        return lt, "llm"
    fp = clean_prompt_preview(first_prompt, max_chars=80)
    if fp:
        return fp, "first_prompt"
    if cwd and cwd.strip():
        return _cwd_display_basename(cwd), "cwd"
    if session_name and session_name.strip():
        return session_name.strip(), "cwd"
    return "~", "cwd"


# ------------------------------------------------------------------ screen fingerprinting


def extract_screen_fingerprints(screen_text: str) -> list[str]:
    """Extract distinctive non-chrome conversation lines from captured terminal screen text."""
    if not screen_text or not isinstance(screen_text, str):
        return []
    plain = _ANSI_RE.sub("", screen_text)
    out: list[str] = []
    seen: set[str] = set()
    for raw_line in plain.splitlines():
        if not raw_line.strip():
            continue
        if _RULE_LINE_RE.match(raw_line) or _SPINNER_LINE_RE.match(raw_line):
            continue
        cleaned = _LEADING_GLYPH_RE.sub("", raw_line).strip()
        cleaned = _WS_RE.sub(" ", cleaned)
        if not cleaned:
            continue
        low = cleaned.lower()
        if any(m in low for m in _SCREEN_CHROME_SUBSTRINGS):
            continue
        if _PAST_DURATION_RE.search(cleaned):
            continue
        has_cjk = any(ord(ch) > 0x2E7F for ch in cleaned)
        min_len = 8 if has_cjk else 16
        if len(cleaned) < min_len:
            continue
        if cleaned not in seen:
            seen.add(cleaned)
            out.append(cleaned)
    return out[-20:]


def _extract_record_corpus_text(provider: str, rec: dict[str, Any]) -> str:
    if provider == "claude":
        rt = str(rec.get("type") or "")
        if not rt or rt in _CLAUDE_NOISE_TYPES:
            return ""
        if rec.get("isSidechain") is True:
            return ""
        if rt == "user" and rec.get("isMeta") is True:
            return ""
        msg = rec.get("message")
        if not isinstance(msg, dict):
            return ""
        content = msg.get("content")
        parts: list[str] = []
        if isinstance(content, str):
            parts.append(content)
        elif isinstance(content, list):
            for blk in content:
                if not isinstance(blk, dict):
                    continue
                btype = blk.get("type")
                if btype == "text" and isinstance(blk.get("text"), str):
                    parts.append(blk["text"])
                elif btype == "tool_use":
                    inp = blk.get("input")
                    if isinstance(inp, dict):
                        for k in ("command", "file_path", "pattern"):
                            v = inp.get(k)
                            if isinstance(v, str) and v:
                                parts.append(v)
        return "\n".join(parts)

    if provider == "codex":
        rt = str(rec.get("type") or "")
        payload = rec.get("payload")
        if rt == "event_msg" and isinstance(payload, dict):
            msg = payload.get("message") or payload.get("text")
            return str(msg) if isinstance(msg, str) else ""
        if rt == "response_item" and isinstance(payload, dict):
            content = payload.get("content")
            if isinstance(content, str):
                return content
            if isinstance(content, list):
                return "\n".join(
                    str(b.get("text") or "")
                    for b in content
                    if isinstance(b, dict) and isinstance(b.get("text"), str)
                )
        return ""

    if provider == "agy":
        content = rec.get("content") or rec.get("text") or ""
        return str(content) if isinstance(content, str) else ""

    return str(rec.get("text") or rec.get("content") or "")


def _read_tail_corpus(provider: str, path: str, max_bytes: int = _SCREEN_TAIL_READ_BYTES) -> str:
    if not path:
        return ""
    try:
        st = os.stat(path)
    except OSError:
        return ""
    if st.st_size <= 0:
        return ""
    start = max(0, st.st_size - max_bytes)
    try:
        with open(path, "rb") as fh:
            if start > 0:
                fh.seek(start)
            raw = fh.read(max_bytes)
    except OSError:
        return ""
    lines = raw.split(b"\n")
    if start > 0 and lines:
        lines = lines[1:]
    chunks: list[str] = []
    for lb in lines:
        if not lb.strip():
            continue
        try:
            rec = json.loads(lb.decode("utf-8", errors="replace"))
        except ValueError:
            continue
        if not isinstance(rec, dict):
            continue
        txt = _extract_record_corpus_text(provider, rec)
        if txt:
            chunks.append(_WS_RE.sub(" ", txt))
    return "\n".join(chunks)


def match_candidate_by_screen(
    candidates: Sequence[TranscriptCandidate],
    screen_text: str,
) -> TranscriptCandidate | None:
    """Match distinctive screen lines against candidate transcript tails.

    Returns a `TranscriptCandidate` ONLY when a unique candidate matches with clear margin.
    """
    fingerprints = extract_screen_fingerprints(screen_text)
    if not fingerprints:
        return None
    scored: list[tuple[int, float, TranscriptCandidate]] = []
    for cand in candidates[:_SCREEN_MAX_CANDIDATES]:
        corpus = _read_tail_corpus(cand.provider, cand.transcript_path)
        if not corpus:
            if cand.first_prompt:
                corpus = _WS_RE.sub(" ", cand.first_prompt)
            else:
                continue
        hits = sum(1 for fp in fingerprints if fp in corpus)
        if hits > 0:
            scored.append((hits, cand.mtime, cand))
    if not scored:
        return None
    if len(scored) == 1:
        return scored[0][2]
    scored.sort(key=lambda x: (x[0], x[1]), reverse=True)
    if scored[0][0] >= 2 and scored[0][0] >= scored[1][0] + 2:
        return scored[0][2]
    return None


# ------------------------------------------------------------------ Hook helpers


def _extract_hook_timestamp(hook_meta: dict[str, Any]) -> float:
    if not isinstance(hook_meta, dict) or not hook_meta:
        return 0.0
    for key in ("ts", "updated_at", "since"):
        val = hook_meta.get(key)
        if isinstance(val, (int, float)) and val > 0:
            fv = float(val)
            return fv / 1000.0 if fv > 1e12 else fv
        if isinstance(val, str) and val.strip():
            try:
                fv = float(val.strip())
                if fv > 0:
                    return fv / 1000.0 if fv > 1e12 else fv
            except ValueError:
                continue
    return 0.0


def infer_hook_provider(hook_meta: dict[str, Any], *, registry: ProviderRegistry | None = None) -> str:
    if not isinstance(hook_meta, dict) or not hook_meta:
        return ""
    reg = registry or get_default_registry()
    tpath = str(hook_meta.get("transcript_path") or "").replace("\\", "/").lower()
    if "antigravity-cli/brain/" in tpath or "/.system_generated/logs/transcript" in tpath:
        return "agy"
    if "/.claude/projects/" in tpath:
        return "claude"
    if "/.codex/sessions/" in tpath or "/.ducx/sessions/" in tpath:
        return "codex"
    explicit = reg.resolve_id(str(hook_meta.get("provider") or hook_meta.get("agent") or ""))
    if explicit in ("claude", "agy", "codex", "acp"):
        return explicit
    if hook_meta.get("hook_event_name") or hook_meta.get("claude_session_id"):
        return "claude"
    return ""


def _ordered_snapshot_pids(snapshot: TerminalProcessSnapshot) -> list[int]:
    seen: set[int] = set()
    ordered: list[int] = []
    for pid in snapshot.descendant_pids:
        if pid not in seen:
            seen.add(pid)
            ordered.append(pid)
    for pid in snapshot.descendant_commands:
        if pid not in seen:
            seen.add(pid)
            ordered.append(pid)
    if snapshot.fg_pid > 0 and snapshot.fg_pid not in seen:
        seen.add(snapshot.fg_pid)
        ordered.append(snapshot.fg_pid)
    if snapshot.root_pid > 0 and snapshot.root_pid not in seen:
        seen.add(snapshot.root_pid)
        ordered.append(snapshot.root_pid)
    return ordered


def _extract_agy_cid_from_path(path: str, extra_roots: Sequence[str] | None = None) -> str:
    if not path:
        return ""
    norm = path.replace("\\", "/")
    m = _AGY_BRAIN_RE.search(norm)
    if m and _is_safe_session_id(m.group(1)):
        return m.group(1)
    if extra_roots:
        real_p = os.path.realpath(os.path.expanduser(path))
        for r in extra_roots:
            if not r:
                continue
            real_r = os.path.realpath(os.path.expanduser(r))
            try:
                rel = os.path.relpath(real_p, real_r)
            except ValueError:
                continue
            if rel.startswith(".."):
                continue
            parts = rel.replace("\\", "/").split("/")
            if len(parts) >= 2 and _is_safe_session_id(parts[0]):
                return parts[0]
    return ""


def _extract_codex_sid_from_path(tpath: str) -> str:
    try:
        with open(tpath, "r", encoding="utf-8", errors="replace") as fh:
            first_line = fh.readline(8192).strip()
        if first_line:
            rec = json.loads(first_line)
            if isinstance(rec, dict) and rec.get("type") == "session_meta":
                payload = rec.get("payload")
                if isinstance(payload, dict):
                    sid = str(payload.get("id") or "").strip()
                    if _is_safe_session_id(sid):
                        return sid
    except (OSError, ValueError):
        pass
    base = os.path.basename(tpath)
    m = _CODEX_ROLLOUT_ID_RE.match(base)
    if m and _is_safe_session_id(m.group(1)):
        return m.group(1)
    stem = base[:-6] if base.lower().endswith(".jsonl") else base
    return stem if _is_safe_session_id(stem) else ""


# ------------------------------------------------------------------ SessionBinder


class SessionBinder:
    """2-pass batch session binder with ExclusiveClaimTable, first_prompt, and TitleGenerator."""

    def __init__(
        self,
        *,
        registry: ProviderRegistry | None = None,
        claims: ExclusiveClaimTable | None = None,
    ) -> None:
        self.registry = registry or get_default_registry()
        self.claims = claims or ExclusiveClaimTable()
        self._last_known_lock = threading.Lock()
        self._last_known: OrderedDict[str, dict[str, Any]] = OrderedDict()

    def _normalize_non_shell_provider(self, raw: str) -> str:
        val = str(raw or "").strip()
        if not val:
            return ""
        resolved = self.registry.resolve_id(val) or val.lower()
        return resolved if resolved in _NON_SHELL_PROVIDERS else ""

    def seed_last_known(
        self,
        entity_id: str,
        *,
        session: str = "",
        runtime: str = "",
        provider: str = "",
        bound_session_id: str = "",
        bound_transcript_path: str = "",
        binding_confidence: str = "",
        binding_source: str = "",
        binding_verified: bool = False,
        first_prompt: str = "",
        native_title: str = "",
        generated_title: str = "",
        title_source: str = "",
        agent_pid: int = 0,
    ) -> None:
        """Seed last-known non-shell provider & verified binding for post-exit preservation."""
        prov = self._normalize_non_shell_provider(provider)
        if not prov:
            return
        ekey = str(entity_id or "").strip() or (f"{runtime}:{session}" if runtime and session else session)
        if not ekey:
            return
        with self._last_known_lock:
            prev = self._last_known.get(ekey)
            same_prov = prev is not None and prev.get("detected_provider") == prov
            if same_prov and prev is not None and not bound_session_id and not bound_transcript_path:
                # Never overwrite an already-verified binding of the same provider with empty fields.
                self._last_known.move_to_end(ekey)
                return
            rec = {
                "entity_id": ekey,
                "session": str(session or (prev.get("session") if prev else "") or ""),
                "runtime": str(runtime or (prev.get("runtime") if prev else "") or ""),
                "detected_provider": prov,
                "bound_session_id": str(bound_session_id or ""),
                "bound_transcript_path": str(bound_transcript_path or ""),
                "binding_confidence": str(binding_confidence or "none"),
                "binding_source": str(binding_source or ("preserved_post_exit" if bound_transcript_path else "declared_provider")),
                "binding_verified": bool(binding_verified),
                "first_prompt": str(first_prompt or ""),
                "native_title": str(native_title or ""),
                "generated_title": str(generated_title or ""),
                "title_source": str(title_source or "cwd"),
                "agent_pid": int(agent_pid or 0),
                "updated_at": time.time(),
            }
            self._last_known[ekey] = rec
            self._last_known.move_to_end(ekey)
            while len(self._last_known) > _LAST_KNOWN_MAX:
                self._last_known.popitem(last=False)

    def last_known_for(
        self,
        entity_id: str = "",
        *,
        session: str = "",
        runtime: str = "",
    ) -> dict[str, Any] | None:
        """Look up last-known non-shell provider & verified binding for a terminal entity."""
        with self._last_known_lock:
            keys_to_try: list[str] = []
            if entity_id and entity_id.strip():
                keys_to_try.append(entity_id.strip())
            if runtime and session:
                keys_to_try.append(f"{runtime}:{session}")
            if session:
                keys_to_try.append(session)
            for k in keys_to_try:
                hit = self._last_known.get(k)
                if hit is not None:
                    return dict(hit)
            if session:
                for rec in reversed(self._last_known.values()):
                    if rec.get("session") == session and (not runtime or rec.get("runtime") == runtime):
                        return dict(rec)
        return None

    def _record_last_known(self, ekey: str, info: BoundTerminalInfo) -> None:
        prov = self._normalize_non_shell_provider(info.detected_provider)
        if not prov:
            return
        with self._last_known_lock:
            prev = self._last_known.get(ekey)
            same_prov = prev is not None and prev.get("detected_provider") == prov
            has_new_binding = bool(info.bound_session_id or info.bound_transcript_path)
            if same_prov and prev is not None and not has_new_binding and (prev.get("bound_session_id") or prev.get("bound_transcript_path")):
                # Keep previously verified binding on same provider if this pass had no new binding.
                rec = dict(prev)
                rec["session"] = info.session
                rec["runtime"] = info.runtime
                if info.agent_pid:
                    rec["agent_pid"] = info.agent_pid
                rec["updated_at"] = time.time()
            else:
                rec = {
                    "entity_id": ekey,
                    "session": info.session,
                    "runtime": info.runtime,
                    "detected_provider": prov,
                    "bound_session_id": info.bound_session_id,
                    "bound_transcript_path": info.bound_transcript_path,
                    "binding_confidence": info.binding_confidence,
                    "binding_source": info.binding_source,
                    "binding_verified": info.binding_verified,
                    "first_prompt": info.first_prompt,
                    "native_title": info.native_title,
                    "generated_title": info.generated_title,
                    "title_source": info.title_source,
                    "agent_pid": info.agent_pid,
                    "updated_at": time.time(),
                }
            self._last_known[ekey] = rec
            self._last_known.move_to_end(ekey)
            while len(self._last_known) > _LAST_KNOWN_MAX:
                self._last_known.popitem(last=False)

    @staticmethod
    def _entity_key(snap: TerminalProcessSnapshot) -> str:
        if snap.entity_id and snap.entity_id.strip():
            return snap.entity_id.strip()
        return f"{snap.runtime}:{snap.session}"

    def _detect_terminal_agent(
        self,
        snap: TerminalProcessSnapshot,
        *,
        proc_root: str = "/proc",
        claude_home: str = "",
        profiles: Sequence[dict[str, Any]] | None = None,
    ) -> tuple[str, list[int], str, int]:
        """Return `(detected_provider, matching_agent_pids, fg_process, fg_pid)`."""
        ordered_pids = _ordered_snapshot_pids(snap)
        detected = ""
        agent_pids: list[int] = []

        for pid in ordered_pids:
            argv = snap.descendant_commands.get(pid, ())
            cls = self.registry.detect_from_argv(
                argv,
                pid=0,
                proc_root=proc_root,
                claude_home=claude_home,
                profiles=profiles,
            )
            if cls:
                if not detected:
                    detected = cls
                if cls == detected:
                    agent_pids.append(pid)

        # Fallback: check Claude PID session files (handles native binaries whose comm is a version string).
        if not detected or detected == "claude":
            claude_drv = self.registry.get("claude")
            if claude_drv is not None:
                for pid in ordered_pids:
                    if pid in agent_pids:
                        continue
                    if claude_drv.detect_from_process(
                        (),
                        pid=pid,
                        proc_root=proc_root,
                        claude_home=claude_home,
                    ):
                        if not detected:
                            detected = "claude"
                        if detected == "claude":
                            agent_pids.append(pid)

        # Fallback to fg_process or tmux pane_current_command when descendant cmdlines are absent.
        if not detected:
            for hint_cmd in (snap.fg_process, snap.command):
                if not hint_cmd:
                    continue
                cls = self.registry.detect_from_command(hint_cmd, profiles=profiles)
                if cls and cls != "shell":
                    detected = cls
                    break

        # Compute clean fg_process / fg_pid for ProgramIcon.
        # Prefer agent_pids[0] when a live AI agent is detected so child MCP/LSP/Bash subprocesses
        # never overshadow the agent itself.
        if detected and agent_pids:
            fg_pid = agent_pids[0]
            if fg_pid in snap.descendant_commands:
                fg_process = normalize_fg_process(snap.descendant_commands[fg_pid], detected)
            else:
                fg_process = snap.fg_process.strip() or detected
        else:
            fg_pid = snap.fg_pid or snap.root_pid
            fg_process = snap.fg_process.strip()
            if not fg_process:
                if fg_pid and fg_pid in snap.descendant_commands:
                    fg_process = normalize_fg_process(snap.descendant_commands[fg_pid], snap.command)
                elif snap.command:
                    fg_process = normalize_fg_process([snap.command], snap.command)
                else:
                    fg_process = detected or "shell"

        return (detected or "shell"), (agent_pids or ordered_pids), fg_process, fg_pid

    def _earliest_agent_start_epoch(
        self,
        snap: TerminalProcessSnapshot,
        agent_pids: Sequence[int],
        *,
        proc_root: str = "/proc",
        btime: float = 0.0,
    ) -> float:
        starts: list[float] = []
        for pid in agent_pids:
            ep = snap.descendant_start_epoch.get(pid, 0.0)
            if ep <= 0.0 and proc_root and btime > 0.0:
                ep = read_proc_start_epoch(pid, proc_root=proc_root, btime=btime)
            if ep > 0.0:
                starts.append(ep)
        return min(starts) if starts else 0.0

    def _verify_hook(
        self,
        snap: TerminalProcessSnapshot,
        hook: dict[str, Any],
        detected_provider: str,
        agent_pids: Sequence[int],
        earliest_start_epoch: float,
        *,
        proc_root: str = "/proc",
    ) -> tuple[bool, bool]:
        """Validate hook consistency. Returns `(hook_ok, hook_pid_verified)`."""
        if not isinstance(hook, dict) or not hook:
            return False, False
        if str(hook.get("state") or "").strip().lower() == "ended":
            return False, False

        hook_pane = str(hook.get("pane_id") or "").strip()
        if snap.pane_id and hook_pane and hook_pane != snap.pane_id:
            return False, False

        hook_entity = str(hook.get("entity_id") or "").strip()
        if snap.entity_id and hook_entity and hook_entity != snap.entity_id:
            return False, False

        hook_prov = infer_hook_provider(hook, registry=self.registry)
        if hook_prov and hook_prov != detected_provider:
            return False, False

        # Cryptographic-grade PID + start_ticks verification when hook recorded hook_pid.
        raw_hpid = hook.get("hook_pid")
        raw_hticks = hook.get("hook_pid_start_ticks")
        if isinstance(raw_hpid, int) and raw_hpid > 0:
            all_pids = set(_ordered_snapshot_pids(snap))
            if all_pids and raw_hpid not in all_pids:
                return False, False
            if isinstance(raw_hticks, int) and raw_hticks > 0:
                snap_ticks = snap.descendant_start_ticks.get(raw_hpid, 0) or read_pid_start_ticks(
                    raw_hpid, proc_root=proc_root
                )
                if snap_ticks > 0:
                    if snap_ticks != raw_hticks:
                        return False, False
                    return True, True
            return True, True

        # Fallback: timestamp freshness check against earliest live agent start time.
        hook_ts = _extract_hook_timestamp(hook)
        if earliest_start_epoch > 0.0 and hook_ts > 0.0 and hook_ts < (earliest_start_epoch - 2.0):
            return False, False

        return True, False

    def _resolve_hook_hit(
        self,
        snap: TerminalProcessSnapshot,
        hook: dict[str, Any],
        detected_provider: str,
        hook_pid_verified: bool,
        agent_pids: Sequence[int],
        *,
        extra_roots: Sequence[str] | None = None,
        claude_home: str = "",
        proc_root: str = "/proc",
    ) -> ProviderBindHit | None:
        hook_tpath = str(hook.get("transcript_path") or "").strip()
        hook_sid = str(hook.get("provider_session_id") or "").strip()
        hook_cwd = str(hook.get("cwd") or "").strip()
        if not hook_tpath and not hook_sid:
            return None

        eff_extra = normalize_provider_extra_roots(
            detected_provider,
            extra_roots,
            pids=agent_pids,
            proc_root=proc_root,
            claude_home=claude_home,
        )
        resolved = ""
        if hook_tpath and not (
            detected_provider == "claude" and is_subagent_transcript_path(hook_tpath)
        ):
            resolved = (
                resolve_provider_transcript(
                    detected_provider,
                    transcript_path=hook_tpath,
                    extra_roots=eff_extra,
                )
                or ""
            )
        if not resolved and hook_sid and not (
            detected_provider == "claude" and hook_tpath and is_subagent_transcript_path(hook_tpath)
        ):
            resolved = (
                resolve_provider_transcript(
                    detected_provider,
                    session_id=hook_sid,
                    cwd=snap.live_cwd or hook_cwd,
                    extra_roots=eff_extra,
                )
                or ""
            )
        if resolved and detected_provider == "claude" and is_subagent_transcript_path(resolved):
            resolved = ""
        if resolved and detected_provider == "agy" and is_agy_subagent_transcript(resolved):
            resolved = ""

        if not resolved or not os.path.isfile(resolved):
            return None

        if detected_provider == "agy":
            real_sid = _extract_agy_cid_from_path(resolved, extra_roots=eff_extra) or hook_sid
        elif detected_provider == "claude":
            stem = os.path.basename(resolved)[:-6]
            real_sid = stem if _is_safe_session_id(stem) else hook_sid
        elif detected_provider == "codex":
            real_sid = hook_sid or _extract_codex_sid_from_path(resolved)
        else:
            real_sid = hook_sid

        hpid = hook.get("hook_pid") if isinstance(hook.get("hook_pid"), int) else (agent_pids[0] if agent_pids else 0)
        hticks = (
            hook.get("hook_pid_start_ticks")
            if isinstance(hook.get("hook_pid_start_ticks"), int) and hook.get("hook_pid_start_ticks") > 0
            else (
                (snap.descendant_start_ticks.get(hpid, 0) or read_pid_start_ticks(hpid, proc_root=proc_root))
                if hpid
                else 0
            )
        )
        return ProviderBindHit(
            provider=detected_provider,
            session_id=real_sid,
            transcript_path=resolved,
            confidence="hook",
            source="hook_pane",
            verified=True,
            agent_pid=int(hpid or 0),
            agent_start_ticks=int(hticks or 0),
            cwd=snap.live_cwd or hook_cwd,
        )

    def _effective_hook_state(
        self,
        hook: dict[str, Any],
        hook_ok: bool,
        hit: ProviderBindHit | None,
    ) -> tuple[str, float | None, str]:
        if not hook_ok or not hook:
            return "idle", None, ""
        raw_state = str(hook.get("state") or "idle").strip().lower()
        if raw_state not in ("busy", "waiting", "idle"):
            return "idle", None, ""
        if hit is not None and hit.session_id and hook.get("provider_session_id"):
            if str(hook.get("provider_session_id")) != hit.session_id and hit.confidence != "hook":
                return "idle", None, ""
        since_val = hook.get("since")
        since = float(since_val) if isinstance(since_val, (int, float)) else None
        detail = str(hook.get("detail") or "")
        return raw_state, since, detail

    def resolve_batch(
        self,
        snapshots: Sequence[TerminalProcessSnapshot],
        hooks: dict[str, dict[str, Any]] | None = None,
        *,
        external_claimed: set[str] | None = None,
        screen_texts: dict[str, str] | None = None,
        screen_fn: Callable[[TerminalProcessSnapshot], str] | None = None,
        extra_roots: Sequence[str] | None = None,
        claude_home: str = "",
        proc_root: str = "/proc",
        user_titles: dict[str, str] | None = None,
        llm_titles: dict[str, str] | None = None,
        profiles: Sequence[dict[str, Any]] | None = None,
        use_title_generator: bool = False,
        full_universe: bool = True,
        declared_providers: dict[str, str] | None = None,
    ) -> dict[str, BoundTerminalInfo]:
        """Resolve all live terminals on a node in 2 deterministic passes with zero cross-binding."""
        hooks_map = hooks or {}
        screens_map = screen_texts or {}
        user_titles_map = user_titles or {}
        llm_titles_map = llm_titles or {}
        decl_map = declared_providers or {}
        ext_claimed = {
            os.path.realpath(os.path.expanduser(p)) if os.path.isabs(p) else p
            for p in (external_claimed or ())
            if isinstance(p, str) and p.strip()
        }

        live_entities = {self._entity_key(s) for s in snapshots}
        self.claims.evict_stale(live_entities, proc_root=proc_root, full_universe=full_universe)
        btime = read_proc_boot_time(proc_root) if proc_root and os.path.isdir(proc_root) else 0.0
        now = time.time()

        # Per-terminal intermediate state between Pass 1 and Pass 2.
        pass1_hits: dict[str, ProviderBindHit | None] = {}
        meta_by_entity: dict[str, dict[str, Any]] = {}
        unbound_entities: list[str] = []

        # -------------------- Pass 1: Shell Guard + Deterministic Ground Truth --------------------
        for snap in snapshots:
            ekey = self._entity_key(snap)
            try:
                hook = (
                    hooks_map.get(ekey)
                    or hooks_map.get(snap.session)
                    or (hooks_map.get(f"{snap.session}::{snap.pane_id}") if snap.pane_id else None)
                    or {}
                )
                detected, agent_pids, fg_process, fg_pid = self._detect_terminal_agent(
                    snap,
                    proc_root=proc_root,
                    claude_home=claude_home,
                    profiles=profiles,
                )

                if detected == "shell":
                    self.claims.release_entity(ekey)
                    meta_by_entity[ekey] = {
                        "snap": snap,
                        "detected": "shell",
                        "agent_pids": [],
                        "fg_process": fg_process or "bash",
                        "fg_pid": fg_pid,
                        "hook": {},
                        "hook_ok": False,
                        "earliest_start": 0.0,
                    }
                    pass1_hits[ekey] = None
                    continue

                existing_claim = self.claims.claim_for_entity(ekey)
                if existing_claim is not None:
                    existing_prov = existing_claim.provider
                    if (
                        not existing_prov
                        and ":" in existing_claim.transcript_key
                        and not existing_claim.transcript_key.startswith("/")
                    ):
                        existing_prov = existing_claim.transcript_key.split(":", 1)[0].strip().lower()
                    if existing_prov and existing_prov != detected:
                        self.claims.release_entity(ekey)

                earliest_start = self._earliest_agent_start_epoch(
                    snap, agent_pids, proc_root=proc_root, btime=btime
                )
                hook_ok, hook_pid_verified = self._verify_hook(
                    snap,
                    hook,
                    detected,
                    agent_pids,
                    earliest_start,
                    proc_root=proc_root,
                )
                meta_by_entity[ekey] = {
                    "snap": snap,
                    "detected": detected,
                    "agent_pids": agent_pids,
                    "fg_process": fg_process,
                    "fg_pid": fg_pid,
                    "hook": hook,
                    "hook_ok": hook_ok,
                    "hook_pid_verified": hook_pid_verified,
                    "earliest_start": earliest_start,
                }

                driver = self.registry.get(detected)
                hit: ProviderBindHit | None = None
                hit_rank = 0

                if driver is not None:
                    fd_hit = driver.bind_from_pid_or_fd(
                        agent_pids,
                        snap,
                        proc_root=proc_root,
                        extra_roots=extra_roots,
                        claude_home=claude_home,
                    )
                    if fd_hit is not None:
                        # If PID file gave an exact session_id whose JSONL isn't located yet,
                        # accept a verified hook ONLY if it points to that EXACT session_id.
                        if not fd_hit.transcript_path and hook_ok:
                            hk = self._resolve_hook_hit(
                                snap,
                                hook,
                                detected,
                                hook_pid_verified,
                                agent_pids,
                                extra_roots=extra_roots,
                                claude_home=claude_home,
                                proc_root=proc_root,
                            )
                            if hk is not None and hk.session_id == fd_hit.session_id and hk.transcript_path:
                                fd_hit = ProviderBindHit(
                                    provider=fd_hit.provider,
                                    session_id=fd_hit.session_id,
                                    transcript_path=hk.transcript_path,
                                    confidence=fd_hit.confidence,
                                    source=fd_hit.source,
                                    verified=True,
                                    agent_pid=fd_hit.agent_pid,
                                    agent_start_ticks=fd_hit.agent_start_ticks,
                                    cwd=fd_hit.cwd,
                                    native_title=fd_hit.native_title,
                                    first_prompt=fd_hit.first_prompt,
                                )
                        hit = fd_hit
                        hit_rank = CONFIDENCE_RANK_FD

                    if hit is None:
                        cmd_hit = driver.bind_from_cmdline(
                            agent_pids,
                            snap,
                            proc_root=proc_root,
                            extra_roots=extra_roots,
                            claude_home=claude_home,
                        )
                        if cmd_hit is not None:
                            hit = cmd_hit
                            hit_rank = CONFIDENCE_RANK_CMDLINE

                if hit is None and hook_ok:
                    hk_hit = self._resolve_hook_hit(
                        snap,
                        hook,
                        detected,
                        hook_pid_verified,
                        agent_pids,
                        extra_roots=extra_roots,
                        claude_home=claude_home,
                        proc_root=proc_root,
                    )
                    if hk_hit is not None:
                        hit = hk_hit
                        hit_rank = (
                            CONFIDENCE_RANK_HOOK_PID_VERIFIED
                            if hook_pid_verified
                            else CONFIDENCE_RANK_HOOK
                        )

                if hit is not None:
                    tkey = ExclusiveClaimTable.make_key(hit.provider, hit.session_id, hit.transcript_path)
                    if tkey:
                        claimed = self.claims.claim(
                            ClaimEntry(
                                transcript_key=tkey,
                                entity_id=ekey,
                                session=snap.session,
                                agent_pid=hit.agent_pid,
                                agent_start_ticks=hit.agent_start_ticks,
                                confidence=hit.confidence,
                                confidence_rank=hit_rank,
                                claimed_at=now,
                                transcript_path=hit.transcript_path,
                                provider=hit.provider,
                            )
                        )
                        if claimed:
                            pass1_hits[ekey] = hit
                        else:
                            # Conflict with equal/higher-rank existing live owner -> do not cross-bind!
                            pass1_hits[ekey] = None
                            unbound_entities.append(ekey)
                    else:
                        pass1_hits[ekey] = hit
                else:
                    pass1_hits[ekey] = None
                    unbound_entities.append(ekey)
            except Exception:  # noqa: BLE001 - isolate bad snapshot/driver error to this terminal only
                meta_by_entity.setdefault(
                    ekey,
                    {
                        "snap": snap,
                        "detected": "shell",
                        "agent_pids": [],
                        "fg_process": snap.fg_process or "bash",
                        "fg_pid": snap.fg_pid,
                        "hook": {},
                        "hook_ok": False,
                        "earliest_start": 0.0,
                    },
                )
                pass1_hits[ekey] = None

        # -------------------- Pass 2: Collision-Free CWD Correlation --------------------
        if unbound_entities:
            # Sort deterministically by (earliest_agent_start_epoch, entity_id).
            unbound_entities.sort(
                key=lambda ek: (meta_by_entity[ek]["earliest_start"], ek)
            )
            # Count unbound siblings sharing (provider, realpath(live_cwd)).
            cwd_groups: dict[tuple[str, str], int] = {}
            for ek in unbound_entities:
                m = meta_by_entity[ek]
                snap: TerminalProcessSnapshot = m["snap"]
                norm_cwd = (
                    os.path.realpath(os.path.expanduser(snap.live_cwd))
                    if snap.live_cwd
                    else ""
                )
                gk = (m["detected"], norm_cwd)
                cwd_groups[gk] = cwd_groups.get(gk, 0) + 1

            for ek in unbound_entities:
                try:
                    m = meta_by_entity[ek]
                    snap = m["snap"]
                    detected = m["detected"]
                    if not snap.live_cwd:
                        continue
                    driver = self.registry.get(detected)
                    if driver is None:
                        continue
                    claimed_keys = self.claims.claimed_keys_except(ek) | ext_claimed
                    eff_extra = collect_explicit_provider_roots(
                        detected,
                        extra_roots,
                        pids=m["agent_pids"],
                        proc_root=proc_root,
                        claude_home=claude_home,
                    )
                    candidates = driver.list_unclaimed_cwd_candidates(
                        snap.live_cwd,
                        claimed_keys=claimed_keys,
                        extra_roots=eff_extra,
                        agent_start_epoch=m["earliest_start"],
                        claude_home=claude_home,
                    )
                    if not candidates:
                        continue

                    norm_cwd = os.path.realpath(os.path.expanduser(snap.live_cwd))
                    sibling_count = cwd_groups.get((detected, norm_cwd), 1)
                    chosen: TranscriptCandidate | None = None
                    chosen_source = ""
                    chosen_verified = False
                    chosen_rank = 0

                    earliest_start = float(m["earliest_start"] or 0.0)
                    cand0 = candidates[0]
                    cand_birth = cand0.created_at if cand0.created_at > 0.0 else cand0.mtime
                    single_is_fresh = (
                        len(candidates) == 1
                        and sibling_count == 1
                        and (
                            earliest_start <= 0.0
                            or (cand_birth >= earliest_start - 5.0 and cand0.mtime >= earliest_start - 5.0)
                        )
                    )
                    if single_is_fresh:
                        chosen = cand0
                        chosen_source = "single_cwd_candidate"
                        chosen_verified = False
                        chosen_rank = CONFIDENCE_RANK_CORRELATED_SINGLE
                    else:
                        screen_text = (
                            screens_map.get(ek)
                            or screens_map.get(snap.session)
                            or (screen_fn(snap) if screen_fn is not None else "")
                        )
                        if screen_text:
                            matched = match_candidate_by_screen(candidates, screen_text)
                            if matched is not None:
                                chosen = matched
                                chosen_source = "screen_verified_cwd"
                                chosen_verified = True
                                chosen_rank = CONFIDENCE_RANK_CORRELATED_SCREEN

                    if chosen is None:
                        continue

                    tkey = ExclusiveClaimTable.make_key(
                        chosen.provider, chosen.session_id, chosen.transcript_path
                    )
                    if not tkey:
                        continue
                    apid = m["agent_pids"][0] if m["agent_pids"] else 0
                    aticks = (
                        (snap.descendant_start_ticks.get(apid, 0) or read_pid_start_ticks(apid, proc_root=proc_root))
                        if apid
                        else 0
                    )
                    ok = self.claims.claim(
                        ClaimEntry(
                            transcript_key=tkey,
                            entity_id=ek,
                            session=snap.session,
                            agent_pid=apid,
                            agent_start_ticks=aticks,
                            confidence="correlated",
                            confidence_rank=chosen_rank,
                            claimed_at=now,
                            transcript_path=chosen.transcript_path,
                            provider=chosen.provider,
                        )
                    )
                    if ok:
                        pass1_hits[ek] = ProviderBindHit(
                            provider=chosen.provider,
                            session_id=chosen.session_id,
                            transcript_path=chosen.transcript_path,
                            confidence="correlated",
                            source=chosen_source,
                            verified=chosen_verified,
                            agent_pid=apid,
                            agent_start_ticks=aticks,
                            cwd=snap.live_cwd,
                            native_title=chosen.native_title,
                            first_prompt=chosen.first_prompt,
                        )
                except Exception:  # noqa: BLE001 - isolate bad pass-2 candidate/driver error
                    continue

        # Release stale claims for any entity in this batch that ended Pass-1+Pass-2 unbound.
        for snap in snapshots:
            ekey = self._entity_key(snap)
            if pass1_hits.get(ekey) is None:
                self.claims.release_entity(ekey)

        # -------------------- Build Final BoundTerminalInfo Results --------------------
        results: dict[str, BoundTerminalInfo] = {}
        for snap in snapshots:
            ekey = self._entity_key(snap)
            m = meta_by_entity[ekey]
            detected: str = m["detected"]
            hit = pass1_hits.get(ekey)

            if detected == "shell":
                u_title = user_titles_map.get(ekey) or user_titles_map.get(snap.session) or ""
                prev_known = self.last_known_for(ekey, session=snap.session, runtime=snap.runtime)
                raw_decl = (
                    decl_map.get(ekey)
                    or decl_map.get(f"{snap.runtime}:{snap.session}")
                    or decl_map.get(snap.session)
                    or ""
                )
                decl_prov = self._normalize_non_shell_provider(raw_decl)
                prev_prov = (
                    self._normalize_non_shell_provider(str(prev_known.get("detected_provider") or ""))
                    if prev_known
                    else ""
                )
                preserved_prov = prev_prov or decl_prov
                if preserved_prov:
                    # Preserve last non-shell provider & last verified binding across transient
                    # subprocesses (e.g. npm/node) or post-exit return to bash so chat history stays readable.
                    p_sid = ""
                    p_tp = ""
                    p_conf = "none"
                    p_src = "preserved_provider" if prev_prov else "declared_provider"
                    p_ver = False
                    p_fp = ""
                    p_nt = ""
                    if prev_known and prev_prov == preserved_prov:
                        cand_sid = str(prev_known.get("bound_session_id") or "")
                        cand_tp = str(prev_known.get("bound_transcript_path") or "")
                        tkey = ExclusiveClaimTable.make_key(preserved_prov, cand_sid, cand_tp)
                        owner = self.claims.owner_of(tkey) if tkey else None
                        tp_ok = (not cand_tp) or os.path.isfile(cand_tp)
                        if (cand_sid or cand_tp) and tp_ok and (owner is None or owner.entity_id == ekey):
                            p_sid = cand_sid
                            p_tp = cand_tp
                            p_conf = str(prev_known.get("binding_confidence") or "none")
                            p_src = str(prev_known.get("binding_source") or "preserved_post_exit")
                            p_ver = bool(prev_known.get("binding_verified", False))
                            p_fp = str(prev_known.get("first_prompt") or "")
                            p_nt = str(prev_known.get("native_title") or "")
                    gen_title, title_src = resolve_display_title(
                        user_title=u_title,
                        native_title=p_nt,
                        first_prompt=p_fp,
                        cwd=snap.live_cwd,
                        session_name=snap.session,
                    )
                    results[ekey] = BoundTerminalInfo(
                        session=snap.session,
                        entity_id=ekey,
                        runtime=snap.runtime,
                        live_cwd=snap.live_cwd,
                        fg_pid=m["fg_pid"],
                        fg_process=m["fg_process"],
                        detected_provider=preserved_prov,
                        agent_pid=0,
                        agent_start_ticks=0,
                        bound_session_id=p_sid,
                        bound_transcript_path=p_tp,
                        binding_confidence=p_conf,
                        binding_source=p_src,
                        binding_verified=p_ver,
                        first_prompt=p_fp,
                        generated_title=gen_title,
                        title_source=title_src,
                        pane_id=snap.pane_id,
                        has_transcript=bool(p_tp),
                        chat_capable=True,
                        native_title=p_nt,
                        state="idle",
                    )
                    continue
                gen_title, title_src = resolve_display_title(
                    user_title=u_title,
                    cwd=snap.live_cwd,
                    session_name=snap.session,
                )
                results[ekey] = BoundTerminalInfo(
                    session=snap.session,
                    entity_id=ekey,
                    runtime=snap.runtime,
                    live_cwd=snap.live_cwd,
                    fg_pid=m["fg_pid"],
                    fg_process=m["fg_process"],
                    detected_provider="shell",
                    agent_pid=0,
                    agent_start_ticks=0,
                    bound_session_id="",
                    bound_transcript_path="",
                    binding_confidence="none",
                    binding_source="proc_shell",
                    binding_verified=True,
                    first_prompt="",
                    generated_title=gen_title,
                    title_source=title_src,
                    pane_id=snap.pane_id,
                    has_transcript=False,
                    chat_capable=False,
                    native_title="",
                    state="idle",
                )
                continue

            bound_sid = hit.session_id if hit else ""
            bound_tp = hit.transcript_path if hit else ""
            conf = hit.confidence if hit else "none"
            src = hit.source if hit else "unbound"
            verified = hit.verified if hit else False
            apid = (hit.agent_pid if hit and hit.agent_pid else (m["agent_pids"][0] if m["agent_pids"] else 0))
            if hit is None and apid:
                prev_same = self.last_known_for(ekey, session=snap.session, runtime=snap.runtime)
                if (
                    prev_same
                    and prev_same.get("detected_provider") == detected
                    and int(prev_same.get("agent_pid") or 0) == apid
                ):
                    cand_sid = str(prev_same.get("bound_session_id") or "")
                    cand_tp = str(prev_same.get("bound_transcript_path") or "")
                    tkey = ExclusiveClaimTable.make_key(detected, cand_sid, cand_tp)
                    owner = self.claims.owner_of(tkey) if tkey else None
                    tp_ok = (not cand_tp) or os.path.isfile(cand_tp)
                    if (
                        (cand_sid or cand_tp)
                        and tp_ok
                        and (owner is None or owner.entity_id == ekey)
                        and (not tkey or tkey not in ext_claimed)
                    ):
                        bound_sid = cand_sid
                        bound_tp = cand_tp
                        conf = str(prev_same.get("binding_confidence") or "none")
                        src = str(prev_same.get("binding_source") or "preserved_post_exit")
                        verified = bool(prev_same.get("binding_verified", False))
            aticks = (
                hit.agent_start_ticks
                if hit and hit.agent_start_ticks
                else (
                    (snap.descendant_start_ticks.get(apid, 0) or read_pid_start_ticks(apid, proc_root=proc_root))
                    if apid
                    else 0
                )
            )

            first_prompt = hit.first_prompt if hit else ""
            native_title = hit.native_title if hit else ""
            if (bound_tp or bound_sid) and (not first_prompt or not native_title):
                eff_extra = collect_explicit_provider_roots(
                    detected,
                    extra_roots,
                    pids=m["agent_pids"],
                    proc_root=proc_root,
                    claude_home=claude_home,
                )
                fp_ext, nt_ext = extract_prompt_and_title(
                    detected,
                    bound_tp,
                    session_id=bound_sid,
                    extra_roots=eff_extra,
                    registry=self.registry,
                )
                first_prompt = first_prompt or fp_ext
                native_title = native_title or nt_ext

            u_title = user_titles_map.get(ekey) or user_titles_map.get(snap.session) or ""
            l_title = llm_titles_map.get(ekey) or llm_titles_map.get(snap.session) or ""
            if use_title_generator and not u_title and not l_title and not native_title and first_prompt:
                l_title = invoke_title_generator(
                    provider=detected,
                    first_prompt=first_prompt,
                    cwd=snap.live_cwd,
                    session_id=bound_sid,
                )

            gen_title, title_src = resolve_display_title(
                user_title=u_title,
                llm_title=l_title,
                native_title=native_title,
                first_prompt=first_prompt,
                cwd=snap.live_cwd,
                session_name=snap.session,
            )
            state, state_since, state_detail = self._effective_hook_state(
                m["hook"], m["hook_ok"], hit
            )

            info_obj = BoundTerminalInfo(
                session=snap.session,
                entity_id=ekey,
                runtime=snap.runtime,
                live_cwd=snap.live_cwd,
                fg_pid=m["fg_pid"],
                fg_process=m["fg_process"],
                detected_provider=detected,
                agent_pid=apid,
                agent_start_ticks=aticks,
                bound_session_id=bound_sid,
                bound_transcript_path=bound_tp,
                binding_confidence=conf,
                binding_source=src,
                binding_verified=verified,
                first_prompt=first_prompt,
                generated_title=gen_title,
                title_source=title_src,
                pane_id=snap.pane_id,
                has_transcript=bool(bound_tp),
                chat_capable=bool(bound_tp) or detected in ("claude", "codex", "agy", "acp"),
                native_title=native_title,
                state=state,
                state_since=state_since,
                state_detail=state_detail,
            )
            self._record_last_known(ekey, info_obj)
            results[ekey] = info_obj

        return results


_NODE_BINDER_LOCK = threading.Lock()
_NODE_BINDER: SessionBinder | None = None


def get_node_session_binder() -> SessionBinder:
    """Return process-wide singleton `SessionBinder` maintaining node-local `ExclusiveClaimTable`."""
    global _NODE_BINDER
    with _NODE_BINDER_LOCK:
        if _NODE_BINDER is None:
            _NODE_BINDER = SessionBinder()
        return _NODE_BINDER


__all__ = [
    "TerminalProcessSnapshot",
    "ProviderBindHit",
    "TranscriptCandidate",
    "BoundTerminalInfo",
    "ClaimEntry",
    "ExclusiveClaimTable",
    "SessionBinder",
    "TitleGenerator",
    "clean_prompt_preview",
    "extract_first_prompt",
    "extract_prompt_and_title",
    "clear_prompt_cache",
    "register_title_generator",
    "get_title_generator",
    "invoke_title_generator",
    "resolve_display_title",
    "extract_screen_fingerprints",
    "match_candidate_by_screen",
    "infer_hook_provider",
    "get_node_session_binder",
]
