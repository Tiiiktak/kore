"""Host-local SSD checkpoint store (GHOSTSNP + session/binding metadata) for Immortal Native-PTY.

Strictly writes to host-local SSD (``<runtime_dir>/pty/vt/`` or ``$DSHOK_HOT_ROOT``)
using 0700/0600 atomic temp+rename and CRC32-verified ``GHOSTSNP`` binary encoding.
NEVER writes high-frequency VT checkpoints to GPFS/NFS.

100% Python stdlib only.
"""
from __future__ import annotations

import dataclasses
import hashlib
import json
import os
import time
from typing import Any

from kore.protocols.binary_wire import decode_ghostsnp, encode_ghostsnp


@dataclasses.dataclass
class VtCheckpoint:
    name: str
    entity_id: str = ""
    block_id: str = ""
    block_type: str = "terminal"
    label: str = ""
    provider: str = "shell"
    cwd: str = ""
    live_cwd: str = ""
    cols: int = 120
    rows: int = 36
    pixel_w: int = 0
    pixel_h: int = 0
    role: str = ""
    default_view: str = "terminal"
    ephemeral: bool = False
    title: str = ""
    # SessionBinder / Provider resume persistence
    detected_provider: str = ""
    bound_session_id: str = ""
    bound_transcript_path: str = ""
    binding_confidence: str = ""
    first_prompt: str = ""
    generated_title: str = ""
    title_source: str = ""
    fg_process: str = ""
    resume_binary: str = ""
    resume_argv: list[str] = dataclasses.field(default_factory=list)
    # Exact monotonic stream & shim tracking
    checkpoint_byte_seq: int = 0
    ring_seq: int = 0
    shim_sock: str = ""
    shim_pid: int = 0
    child_pid: int = 0
    child_start_ticks: int = 0
    saved_at: float = 0.0
    # Terminal visual state
    viewport: bytes = b""
    scrollback: bytes = b""
    cx: int = 0
    cy: int = 0
    mode_bits: int = 0

    def to_meta_dict(self) -> dict[str, Any]:
        return {
            "version": 1,
            "name": self.name,
            "entity_id": self.entity_id,
            "block_id": self.block_id,
            "block_type": self.block_type,
            "label": self.label or self.name,
            "provider": self.provider,
            "cwd": self.cwd,
            "live_cwd": self.live_cwd or self.cwd,
            "cols": int(self.cols),
            "rows": int(self.rows),
            "pixel_w": int(self.pixel_w),
            "pixel_h": int(self.pixel_h),
            "role": self.role,
            "default_view": self.default_view,
            "ephemeral": bool(self.ephemeral),
            "title": self.title,
            "detected_provider": self.detected_provider,
            "bound_session_id": self.bound_session_id,
            "bound_transcript_path": self.bound_transcript_path,
            "binding_confidence": self.binding_confidence,
            "first_prompt": self.first_prompt,
            "generated_title": self.generated_title,
            "title_source": self.title_source,
            "fg_process": self.fg_process,
            "resume_binary": self.resume_binary,
            "resume_argv": list(self.resume_argv),
            "checkpoint_byte_seq": int(self.checkpoint_byte_seq),
            "ring_seq": int(self.ring_seq),
            "shim_sock": self.shim_sock,
            "shim_pid": int(self.shim_pid),
            "child_pid": int(self.child_pid),
            "child_start_ticks": int(self.child_start_ticks),
            "saved_at": float(self.saved_at or time.time()),
        }


def _write_atomic_0600(path: str, data: bytes) -> None:
    parent = os.path.dirname(os.path.abspath(path))
    os.makedirs(parent, mode=0o700, exist_ok=True)
    tmp = f"{path}.tmp.{os.getpid()}.{time.monotonic_ns()}"
    fd = os.open(tmp, os.O_CREAT | os.O_WRONLY | os.O_TRUNC, 0o600)
    try:
        try:
            fh = os.fdopen(fd, "wb")
        except Exception:
            os.close(fd)
            raise
        with fh:
            fh.write(data)
            fh.flush()
        os.chmod(tmp, 0o600)
        os.replace(tmp, path)
    except Exception:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise


def _session_key_hash(name: str) -> str:
    return hashlib.sha256(name.encode("utf-8")).hexdigest()[:16]


class VtStore:
    """Atomic, CRC32-verified host-local checkpoint store for Immortal Native-PTY."""

    def __init__(self, vt_dir: str) -> None:
        self.vt_dir = os.path.abspath(os.path.expanduser(vt_dir))
        self._gen_seq = 0

    def _next_gen(self) -> str:
        self._gen_seq += 1
        return f"{time.monotonic_ns():x}-{os.getpid():x}-{self._gen_seq:x}"

    def _resolve_snap_path_from_meta(self, meta: dict[str, Any], legacy_snap_path: str) -> str:
        snap_file = meta.get("snap_file")
        if isinstance(snap_file, str) and snap_file:
            if os.path.basename(snap_file) == snap_file and snap_file.endswith(".ghostsnp"):
                return os.path.join(self.vt_dir, snap_file)
            return ""
        return legacy_snap_path

    def _paths(self, name: str) -> tuple[str, str]:
        h = _session_key_hash(name)
        meta_path = os.path.join(self.vt_dir, f"{h}.meta.json")
        legacy_snap = os.path.join(self.vt_dir, f"{h}.ghostsnp")
        if os.path.isfile(meta_path):
            try:
                with open(meta_path, "r", encoding="utf-8") as fh:
                    meta = json.load(fh)
                if isinstance(meta, dict):
                    resolved = self._resolve_snap_path_from_meta(meta, legacy_snap)
                    if resolved:
                        return (meta_path, resolved)
            except (OSError, ValueError):
                pass
        return (meta_path, legacy_snap)

    def _cleanup_old_snaps(self, h: str, *, keep_filename: str | None = None) -> None:
        try:
            entries = os.listdir(self.vt_dir)
        except OSError:
            return
        legacy_name = f"{h}.ghostsnp"
        prefix = f"{h}."
        for fn in entries:
            if fn == keep_filename:
                continue
            if fn == legacy_name or (fn.startswith(prefix) and fn.endswith(".ghostsnp")):
                try:
                    os.unlink(os.path.join(self.vt_dir, fn))
                except OSError:
                    pass

    def save(self, ckpt: VtCheckpoint, *, compress: bool = True) -> None:
        os.makedirs(self.vt_dir, mode=0o700, exist_ok=True)
        h = _session_key_hash(ckpt.name)
        meta_path = os.path.join(self.vt_dir, f"{h}.meta.json")
        gen = self._next_gen()
        snap_filename = f"{h}.{gen}.ghostsnp"
        snap_path = os.path.join(self.vt_dir, snap_filename)
        ckpt.saved_at = ckpt.saved_at or time.time()
        snap_bytes = encode_ghostsnp(
            max(2, int(ckpt.cols)),
            max(1, int(ckpt.rows)),
            max(0, int(ckpt.cx)),
            max(0, int(ckpt.cy)),
            int(ckpt.mode_bits),
            bytes(ckpt.viewport or b""),
            bytes(ckpt.scrollback or b""),
            compress=compress,
        )
        meta_dict = ckpt.to_meta_dict()
        meta_dict["snap_file"] = snap_filename
        meta_bytes = json.dumps(meta_dict, ensure_ascii=False, sort_keys=True).encode("utf-8")
        # Write new generation GHOSTSNP first, then atomically replace meta.json (commit point),
        # then clean up any previous GHOSTSNP generations for this session hash.
        _write_atomic_0600(snap_path, snap_bytes)
        _write_atomic_0600(meta_path, meta_bytes)
        self._cleanup_old_snaps(h, keep_filename=snap_filename)

    def _load_pair(self, meta_path: str, legacy_snap_path: str) -> VtCheckpoint | None:
        try:
            with open(meta_path, "r", encoding="utf-8") as fh:
                meta = json.load(fh)
            if not isinstance(meta, dict) or not meta.get("name"):
                return None
        except (OSError, ValueError):
            return None

        snap_path = self._resolve_snap_path_from_meta(meta, legacy_snap_path)
        viewport = b""
        scrollback = b""
        cols = int(meta.get("cols") or 120)
        rows = int(meta.get("rows") or 36)
        cx = 0
        cy = 0
        mode_bits = 0
        if snap_path and os.path.isfile(snap_path):
            try:
                with open(snap_path, "rb") as fh:
                    raw = fh.read()
                decoded = decode_ghostsnp(raw)
                cols = int(decoded.get("cols") or cols)
                rows = int(decoded.get("rows") or rows)
                cx = int(decoded.get("cx") or 0)
                cy = int(decoded.get("cy") or 0)
                mode_bits = int(decoded.get("mode_bits") or 0)
                viewport = bytes(decoded.get("viewport") or b"")
                scrollback = bytes(decoded.get("scrollback") or b"")
            except (OSError, ValueError):
                # Corrupt/truncated snapshot: still allow metadata recovery with empty screen
                viewport = b""
                scrollback = b""

        raw_argv = meta.get("resume_argv")
        resume_argv = [str(x) for x in raw_argv] if isinstance(raw_argv, list) else []

        return VtCheckpoint(
            name=str(meta["name"]),
            entity_id=str(meta.get("entity_id") or ""),
            block_id=str(meta.get("block_id") or ""),
            block_type=str(meta.get("block_type") or "terminal"),
            label=str(meta.get("label") or meta["name"]),
            provider=str(meta.get("provider") or "shell"),
            cwd=str(meta.get("cwd") or ""),
            live_cwd=str(meta.get("live_cwd") or meta.get("cwd") or ""),
            cols=cols,
            rows=rows,
            pixel_w=int(meta.get("pixel_w") or 0),
            pixel_h=int(meta.get("pixel_h") or 0),
            role=str(meta.get("role") or ""),
            default_view=str(meta.get("default_view") or "terminal"),
            ephemeral=bool(meta.get("ephemeral", False)),
            title=str(meta.get("title") or ""),
            detected_provider=str(meta.get("detected_provider") or ""),
            bound_session_id=str(meta.get("bound_session_id") or ""),
            bound_transcript_path=str(meta.get("bound_transcript_path") or ""),
            binding_confidence=str(meta.get("binding_confidence") or ""),
            first_prompt=str(meta.get("first_prompt") or ""),
            generated_title=str(meta.get("generated_title") or ""),
            title_source=str(meta.get("title_source") or ""),
            fg_process=str(meta.get("fg_process") or ""),
            resume_binary=str(meta.get("resume_binary") or ""),
            resume_argv=resume_argv,
            checkpoint_byte_seq=int(meta.get("checkpoint_byte_seq") or 0),
            ring_seq=int(meta.get("ring_seq") or 0),
            shim_sock=str(meta.get("shim_sock") or ""),
            shim_pid=int(meta.get("shim_pid") or 0),
            child_pid=int(meta.get("child_pid") or 0),
            child_start_ticks=int(meta.get("child_start_ticks") or 0),
            saved_at=float(meta.get("saved_at") or 0.0),
            viewport=viewport,
            scrollback=scrollback,
            cx=cx,
            cy=cy,
            mode_bits=mode_bits,
        )

    def load(self, name: str) -> VtCheckpoint | None:
        h = _session_key_hash(name)
        meta_path = os.path.join(self.vt_dir, f"{h}.meta.json")
        legacy_snap = os.path.join(self.vt_dir, f"{h}.ghostsnp")
        return self._load_pair(meta_path, legacy_snap)

    def load_all(self) -> list[VtCheckpoint]:
        out: list[VtCheckpoint] = []
        if not os.path.isdir(self.vt_dir):
            return out
        try:
            entries = sorted(os.listdir(self.vt_dir))
        except OSError:
            return out
        for fn in entries:
            if not fn.endswith(".meta.json"):
                continue
            stem = fn[: -len(".meta.json")]
            ckpt = self._load_pair(
                os.path.join(self.vt_dir, fn),
                os.path.join(self.vt_dir, f"{stem}.ghostsnp"),
            )
            if ckpt is not None:
                out.append(ckpt)
        return out

    def remove(self, name: str) -> None:
        h = _session_key_hash(name)
        meta_path = os.path.join(self.vt_dir, f"{h}.meta.json")
        try:
            os.unlink(meta_path)
        except OSError:
            pass
        self._cleanup_old_snaps(h, keep_filename=None)
