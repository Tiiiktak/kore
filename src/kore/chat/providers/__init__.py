"""Provider transcript adapters normalizing JSONL records to ChatEvent v1."""
from __future__ import annotations

from typing import Any


class TranscriptAdapter:
    """Base class for provider JSONL transcript adapters."""

    provider: str = ""

    def __init__(self) -> None:
        self._seq: int = 0
        self._seen_ids: set[str] = set()

    def reset(self) -> None:
        """Reset stateful pairing and deduplication state (e.g. after compaction)."""
        self._seq = 0
        self._seen_ids.clear()

    def _next_seq(self) -> int:
        self._seq += 1
        return self._seq

    def _dedup(self, events: list[dict[str, Any]]) -> list[dict[str, Any]]:
        out: list[dict[str, Any]] = []
        for ev in events:
            eid = ev.get("id")
            if isinstance(eid, str) and eid:
                if eid in self._seen_ids:
                    continue
                self._seen_ids.add(eid)
            out.append(ev)
        return out

    def _parse_record(
        self,
        record: dict[str, Any],
        *,
        session_id: str = "",
    ) -> list[dict[str, Any]]:
        raise NotImplementedError

    def parse_record(
        self,
        record: dict[str, Any],
        *,
        session_id: str = "",
    ) -> list[dict[str, Any]]:
        if not isinstance(record, dict):
            return []
        raw = self._parse_record(record, session_id=session_id)
        return self._dedup(raw) if raw else []

    def parse_records(
        self,
        records: list[dict[str, Any]],
        *,
        session_id: str = "",
    ) -> list[dict[str, Any]]:
        out: list[dict[str, Any]] = []
        for rec in records:
            evs = self.parse_record(rec, session_id=session_id)
            if evs:
                out.extend(evs)
        return out


from .agy import AgyTranscriptAdapter  # noqa: E402
from .claude import ClaudeTranscriptAdapter  # noqa: E402
from .codex import CodexTranscriptAdapter  # noqa: E402

__all__ = [
    "TranscriptAdapter",
    "ClaudeTranscriptAdapter",
    "AgyTranscriptAdapter",
    "CodexTranscriptAdapter",
]
