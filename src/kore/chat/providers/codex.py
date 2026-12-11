"""Codex CLI JSONL transcript adapter -> ChatEvent v1. Pure stdlib."""
from __future__ import annotations

import json
import mimetypes
import os
import re
from typing import Any

from ..events import make_event, stable_event_id
from . import TranscriptAdapter

_WS_RE = re.compile(r"\s+")
_DATA_URL_MIME_RE = re.compile(r"^data:([^;,\s]+)", re.IGNORECASE)
_EXEC_EXIT_CODE_RE = re.compile(r"Process exited with code (-?\d+)", re.IGNORECASE)
_EXEC_WALL_TIME_RE = re.compile(r"Wall time:\s*([0-9]+(?:\.[0-9]+)?)\s*seconds?", re.IGNORECASE)

_NOISE_USER_BLOCK_RES: tuple[re.Pattern[str], ...] = (
    re.compile(r"<skill\b[^>]*>.*?</skill>", re.DOTALL | re.IGNORECASE),
    re.compile(r"<skills_instructions\b[^>]*>.*?</skills_instructions>", re.DOTALL | re.IGNORECASE),
    re.compile(r"<environment_context\b[^>]*>.*?</environment_context>", re.DOTALL | re.IGNORECASE),
    re.compile(
        r"<permissions\s+instructions\b[^>]*>.*?</permissions\s+instructions>",
        re.DOTALL | re.IGNORECASE,
    ),
    re.compile(r"<collaboration_mode\b[^>]*>.*?</collaboration_mode>", re.DOTALL | re.IGNORECASE),
    re.compile(r"<multi_agent_mode\b[^>]*>.*?</multi_agent_mode>", re.DOTALL | re.IGNORECASE),
    re.compile(r"<multi_agent_role\b[^>]*>.*?</multi_agent_role>", re.DOTALL | re.IGNORECASE),
    re.compile(r"<model_switch\b[^>]*>.*?</model_switch>", re.DOTALL | re.IGNORECASE),
    re.compile(r"<turn_aborted\b[^>]*>.*?</turn_aborted>", re.DOTALL | re.IGNORECASE),
    re.compile(r"<AGENTS\.md\b[^>]*>.*?</AGENTS\.md>", re.DOTALL | re.IGNORECASE),
    re.compile(r"<INSTRUCTIONS\b[^>]*>.*?</INSTRUCTIONS>", re.DOTALL | re.IGNORECASE),
)

_AGENTS_MD_PREFIX_RE = re.compile(
    r"^\s*#\s*AGENTS\.md\s+instructions\b[^\n]*\n?",
    re.IGNORECASE,
)
_IMAGE_WRAPPER_TAG_RE = re.compile(r"</?image\b[^>]*>", re.IGNORECASE)
_EXCESS_NEWLINES_RE = re.compile(r"\n{3,}")

_SHELL_TOOL_NAMES = frozenset({
    "shell",
    "shell_command",
    "exec_command",
    "exec",
    "local_shell",
})

_BUILTIN_NAMESPACES = frozenset({
    "multi_agent",
    "functions",
    "default",
    "builtin",
    "codex",
})


def _one_line(text: str, max_len: int = 100) -> str:
    flat = _WS_RE.sub(" ", text or "").strip()
    return (flat[: max_len - 1] + "…") if len(flat) > max_len else flat


def _normalize_dedup_text(text: str) -> str:
    return _WS_RE.sub(" ", text or "").strip()


def _clean_codex_user_text(text: str) -> str:
    """Strip harness-injected XML/skill/environment/AGENTS wrappers from user text."""
    if not text:
        return ""
    cleaned = text
    for pattern in _NOISE_USER_BLOCK_RES:
        cleaned = pattern.sub("", cleaned)
    cleaned = _AGENTS_MD_PREFIX_RE.sub("", cleaned)
    cleaned = _IMAGE_WRAPPER_TAG_RE.sub("", cleaned)
    cleaned = _EXCESS_NEWLINES_RE.sub("\n\n", cleaned)
    return cleaned.strip()


def _extract_codex_text(content: Any) -> str:
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        parts: list[str] = []
        for item in content:
            if isinstance(item, str):
                parts.append(item)
            elif isinstance(item, dict):
                btype = str(item.get("type") or "").lower()
                if btype in ("input_image", "image", "local_image", "encrypted_content"):
                    continue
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


def _guess_image_mime(path_or_url: str) -> str:
    if not path_or_url:
        return "image/png"
    m = _DATA_URL_MIME_RE.match(path_or_url.strip())
    if m:
        return m.group(1).lower()
    clean = path_or_url.split("?", 1)[0].split("#", 1)[0]
    mime, _ = mimetypes.guess_type(clean)
    if mime and mime.startswith("image/"):
        return mime
    return "image/png"


def _make_media_item(
    *,
    image_url: str = "",
    path: str = "",
    mime_type: str = "",
    label: str = "",
) -> dict[str, Any] | None:
    url = image_url.strip()
    fpath = path.strip()
    if not url and not fpath:
        return None
    mime = mime_type.strip() or _guess_image_mime(url or fpath)
    entry: dict[str, Any] = {"mime_type": mime}
    if url:
        if url.lower().startswith("data:"):
            entry["data_url"] = url
        else:
            entry["uri"] = url
    if fpath:
        entry["path"] = fpath
    resolved_label = label.strip() or (os.path.basename(fpath.rstrip("/\\")) if fpath else "")
    if resolved_label:
        entry["label"] = resolved_label
    return entry


def _extract_codex_media(
    content: Any = None,
    *,
    path_hint: str = "",
    images: Any = None,
    local_images: Any = None,
) -> list[dict[str, Any]]:
    """Extract MediaAttachment dicts from Codex content blocks and image arrays."""
    items: list[dict[str, Any]] = []
    seen: set[tuple[str, str, str]] = set()

    def _add(entry: dict[str, Any] | None) -> None:
        if not entry:
            return
        key = (
            str(entry.get("data_url") or ""),
            str(entry.get("uri") or ""),
            str(entry.get("path") or ""),
        )
        if key in seen:
            return
        seen.add(key)
        items.append(entry)

    def _inspect_block(blk: Any) -> None:
        if not isinstance(blk, dict):
            return
        btype = str(blk.get("type") or "").lower()
        if btype in ("input_image", "image", "image_url"):
            url_val = blk.get("image_url") or blk.get("data_url") or blk.get("url") or blk.get("uri")
            if isinstance(url_val, dict):
                url_val = url_val.get("url") or url_val.get("uri") or ""
            src = blk.get("source")
            mime = str(blk.get("mime_type") or blk.get("media_type") or "")
            if not url_val and isinstance(src, dict):
                stype = str(src.get("type") or "").lower()
                mime = mime or str(src.get("media_type") or src.get("mime_type") or "")
                if stype == "base64" and isinstance(src.get("data"), str):
                    url_val = f"data:{mime or 'image/png'};base64,{src['data']}"
                elif isinstance(src.get("url"), str):
                    url_val = src["url"]
            elif not url_val and isinstance(blk.get("data"), str):
                url_val = f"data:{mime or 'image/png'};base64,{blk['data']}"
            bpath = str(blk.get("path") or path_hint or "")
            _add(
                _make_media_item(
                    image_url=str(url_val or ""),
                    path=bpath,
                    mime_type=mime,
                    label=str(blk.get("label") or ""),
                )
            )
        elif btype == "local_image":
            bpath = str(blk.get("path") or blk.get("file_path") or path_hint or "")
            _add(
                _make_media_item(
                    path=bpath,
                    mime_type=str(blk.get("mime_type") or ""),
                    label=str(blk.get("label") or ""),
                )
            )

    if isinstance(content, list):
        for blk in content:
            _inspect_block(blk)
    elif isinstance(content, dict):
        _inspect_block(content)

    if isinstance(images, list):
        for img in images:
            if isinstance(img, str) and img.strip():
                s = img.strip()
                if s.lower().startswith(("data:", "http://", "https://", "blob:")):
                    _add(_make_media_item(image_url=s))
                else:
                    _add(_make_media_item(path=s))
            elif isinstance(img, dict):
                _inspect_block(img)
                if not img.get("type"):
                    _add(
                        _make_media_item(
                            image_url=str(img.get("image_url") or img.get("url") or img.get("data_url") or ""),
                            path=str(img.get("path") or ""),
                            mime_type=str(img.get("mime_type") or ""),
                            label=str(img.get("label") or ""),
                        )
                    )

    if isinstance(local_images, list):
        for img in local_images:
            if isinstance(img, str) and img.strip():
                _add(_make_media_item(path=img.strip()))
            elif isinstance(img, dict):
                _add(
                    _make_media_item(
                        path=str(img.get("path") or img.get("file_path") or ""),
                        mime_type=str(img.get("mime_type") or ""),
                        label=str(img.get("label") or ""),
                    )
                )

    return items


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


def _parse_int_opt(val: Any) -> int | None:
    if isinstance(val, bool) or val is None:
        return None
    if isinstance(val, int):
        return val
    if isinstance(val, float):
        return int(round(val))
    if isinstance(val, str):
        s = val.strip()
        try:
            return int(s)
        except ValueError:
            return None
    return None


def _duration_obj_to_ms(val: Any) -> int | None:
    """Convert Codex duration formats ({secs, nanos}, ms int/float) to integer milliseconds."""
    if isinstance(val, bool) or val is None:
        return None
    if isinstance(val, (int, float)):
        return max(0, int(round(val)))
    if isinstance(val, dict):
        secs = val.get("secs")
        nanos = val.get("nanos")
        if isinstance(secs, (int, float)) or isinstance(nanos, (int, float)):
            s = float(secs or 0)
            n = float(nanos or 0)
            return max(0, int(round(s * 1000.0 + n / 1_000_000.0)))
    return None


def _duration_seconds_to_ms(val: Any) -> int | None:
    if isinstance(val, bool) or val is None:
        return None
    if isinstance(val, (int, float)):
        return max(0, int(round(float(val) * 1000.0)))
    if isinstance(val, str):
        try:
            return max(0, int(round(float(val.strip()) * 1000.0)))
        except ValueError:
            return None
    return None


def _unwrap_codex_tool_output(
    raw_output: Any,
    *,
    is_shell: bool = False,
) -> tuple[str, int | None, int | None, bool | None]:
    """Unwrap Codex shell JSON outputs into (text, exit_code, duration_ms, explicit_is_error)."""
    parsed_obj: dict[str, Any] | None = None
    if isinstance(raw_output, dict):
        parsed_obj = raw_output
    elif isinstance(raw_output, str):
        stripped = raw_output.strip()
        if stripped.startswith("{") and stripped.endswith("}"):
            try:
                decoded = json.loads(stripped)
                if isinstance(decoded, dict):
                    parsed_obj = decoded
            except (json.JSONDecodeError, ValueError):
                parsed_obj = None

    if parsed_obj is not None:
        meta = parsed_obj.get("metadata") if isinstance(parsed_obj.get("metadata"), dict) else {}
        has_shell_envelope = (
            ("output" in parsed_obj and isinstance(meta, dict) and bool(meta))
            or "exit_code" in meta
            or "exit_code" in parsed_obj
            or "duration_seconds" in meta
            or "duration_ms" in meta
            or ("stdout" in parsed_obj or "stderr" in parsed_obj)
        )
        if has_shell_envelope:
            exit_code = _parse_int_opt(meta.get("exit_code"))
            if exit_code is None:
                exit_code = _parse_int_opt(parsed_obj.get("exit_code"))

            duration_ms = _duration_obj_to_ms(meta.get("duration_ms"))
            if duration_ms is None:
                duration_ms = _duration_seconds_to_ms(meta.get("duration_seconds"))
            if duration_ms is None:
                duration_ms = _duration_obj_to_ms(meta.get("duration"))
            if duration_ms is None:
                duration_ms = _duration_obj_to_ms(parsed_obj.get("duration_ms"))
            if duration_ms is None:
                duration_ms = _duration_seconds_to_ms(parsed_obj.get("duration_seconds"))
            if duration_ms is None:
                duration_ms = _duration_obj_to_ms(parsed_obj.get("duration"))

            if isinstance(parsed_obj.get("output"), str):
                out_text = parsed_obj["output"]
            else:
                parts: list[str] = []
                if isinstance(parsed_obj.get("stdout"), str) and parsed_obj["stdout"]:
                    parts.append(parsed_obj["stdout"])
                if isinstance(parsed_obj.get("stderr"), str) and parsed_obj["stderr"]:
                    parts.append(parsed_obj["stderr"])
                out_text = "\n".join(parts) if parts else _extract_codex_text(parsed_obj.get("output"))

            explicit_err: bool | None = None
            if exit_code is not None:
                explicit_err = exit_code != 0
            return out_text, exit_code, duration_ms, explicit_err

    out_text = _extract_codex_text(raw_output)
    exit_code = None
    duration_ms = None
    explicit_err = None
    if is_shell and out_text:
        m_exit = _EXEC_EXIT_CODE_RE.search(out_text)
        if m_exit:
            exit_code = _parse_int_opt(m_exit.group(1))
            if exit_code is not None:
                explicit_err = exit_code != 0
        m_wall = _EXEC_WALL_TIME_RE.search(out_text)
        if m_wall:
            duration_ms = _duration_seconds_to_ms(m_wall.group(1))
    return out_text, exit_code, duration_ms, explicit_err


def _detect_codex_output_error(
    payload: dict[str, Any],
    output_str: str,
    exit_code: int | None = None,
) -> bool:
    if payload.get("is_error") is True:
        return True
    if exit_code is not None and exit_code != 0:
        return True
    raw_out = payload.get("output")
    if isinstance(raw_out, str) and raw_out.strip().startswith("{"):
        try:
            parsed = json.loads(raw_out)
            if isinstance(parsed, dict):
                meta = parsed.get("metadata")
                if isinstance(meta, dict):
                    ec = _parse_int_opt(meta.get("exit_code"))
                    if ec is not None and ec != 0:
                        return True
        except (json.JSONDecodeError, ValueError):
            pass
    return False


def _normalize_codex_plan(raw_plan: Any) -> list[dict[str, Any]]:
    """Normalize Codex `update_plan` list (`[{step, status}]`) into ChatEvent `task_list` items."""
    if not isinstance(raw_plan, list):
        return []
    tasks: list[dict[str, Any]] = []
    for item in raw_plan:
        if not isinstance(item, dict):
            continue
        content = str(
            item.get("step") or item.get("content") or item.get("title") or ""
        ).strip()
        if not content:
            continue
        raw_status = str(item.get("status") or "").strip().lower()
        if raw_status in ("completed", "done"):
            status = "completed"
        elif raw_status in ("in_progress", "working", "running"):
            status = "in_progress"
        else:
            status = "pending"
        entry: dict[str, Any] = {"content": content, "status": status}
        tid = str(item.get("id") or "").strip()
        if tid:
            entry["id"] = tid
        tasks.append(entry)
    return tasks


def _format_synthetic_diff(
    path: str,
    kind: str,
    *,
    content: str = "",
    content_lines: list[str] | None = None,
    unified_diff: str = "",
    old_path: str = "",
) -> str:
    """Build a unified diff string for create/edit/delete file changes."""
    label = path or "file"
    src_label = old_path or label
    raw_diff = (unified_diff or "").strip("\n")
    if raw_diff:
        if raw_diff.startswith(("--- ", "diff ")):
            return raw_diff
        from_hdr = "/dev/null" if kind == "create" else f"a/{src_label}"
        to_hdr = "/dev/null" if kind == "delete" else f"b/{label}"
        return f"--- {from_hdr}\n+++ {to_hdr}\n{raw_diff}"

    lines = list(content_lines) if content_lines is not None else (content.splitlines() if content else [])
    if kind == "create":
        header = [f"--- /dev/null", f"+++ b/{label}"]
        if lines:
            header.append(f"@@ -0,0 +1,{len(lines)} @@")
            header.extend(f"+{ln}" for ln in lines)
        return "\n".join(header)
    if kind == "delete":
        header = [f"--- a/{src_label}", "+++ /dev/null"]
        if lines:
            header.append(f"@@ -1,{len(lines)} +0,0 @@")
            header.extend(f"-{ln}" for ln in lines)
        return "\n".join(header)
    header = [f"--- a/{src_label}", f"+++ b/{label}"]
    if lines:
        header.append(f"@@ -1,{len(lines)} +1,{len(lines)} @@")
        header.extend(f" {ln}" for ln in lines)
    return "\n".join(header)


def _format_update_hunks(old_path: str, new_path: str, body_lines: list[str]) -> str:
    """Convert Codex `*** Update File:` hunk lines into a valid unified diff."""
    out: list[str] = [f"--- a/{old_path}", f"+++ b/{new_path}"]
    hunks: list[tuple[str, list[str]]] = []
    cur_header: str | None = None
    cur_lines: list[str] = []

    for line in body_lines:
        if line == "*** End of File":
            continue
        if line.startswith("@@"):
            if cur_header is not None or cur_lines:
                hunks.append((cur_header or "@@", cur_lines))
            cur_header = line
            cur_lines = []
            continue
        if cur_header is None:
            cur_header = "@@"
        if line == "":
            cur_lines.append(" ")
        elif line[0] in ("+", "-", " ", "\\"):
            cur_lines.append(line)
        else:
            cur_lines.append(f" {line}")

    if cur_header is not None or cur_lines:
        hunks.append((cur_header or "@@", cur_lines))

    for hdr, hlines in hunks:
        if re.match(r"^@@\s+-\d+(?:,\d+)?\s+\+\d+(?:,\d+)?\s+@@", hdr):
            out.append(hdr)
        else:
            old_count = sum(1 for ln in hlines if ln.startswith((" ", "-")))
            new_count = sum(1 for ln in hlines if ln.startswith((" ", "+")))
            ctx = hdr[2:].strip()
            if ctx.endswith("@@"):
                ctx = ctx[:-2].strip()
            suffix = f" {ctx}" if ctx else ""
            out.append(f"@@ -1,{old_count} +1,{new_count} @@{suffix}")
        out.extend(hlines)

    return "\n".join(out)


def _parse_begin_patch(raw: str) -> list[dict[str, Any]]:
    """Parse Codex `*** Begin Patch` format into normalized file change dicts.

    Supports `*** Add File:`, `*** Update File:`, `*** Delete File:`, and `*** Move to:`
    sections and emits `{path, kind, diff}` entries with unified diff strings.
    """
    if not isinstance(raw, str) or not raw.strip():
        return []

    lines = raw.replace("\r\n", "\n").replace("\r", "\n").split("\n")
    in_patch = False
    started_implicitly = False
    results: list[dict[str, Any]] = []

    cur_kind: str | None = None
    cur_path: str = ""
    cur_move_path: str = ""
    cur_body: list[str] = []

    def _flush() -> None:
        nonlocal cur_kind, cur_path, cur_move_path, cur_body
        if not cur_kind or not cur_path:
            cur_kind = None
            cur_path = ""
            cur_move_path = ""
            cur_body = []
            return

        if cur_kind == "create":
            added = [ln[1:] if ln.startswith("+") else ln for ln in cur_body if ln != "*** End of File"]
            diff = _format_synthetic_diff(cur_path, "create", content_lines=added)
            results.append({"path": cur_path, "kind": "create", "diff": diff})
        elif cur_kind == "delete":
            removed = [ln[1:] if ln.startswith("-") else ln for ln in cur_body if ln != "*** End of File"]
            diff = _format_synthetic_diff(cur_path, "delete", content_lines=removed)
            results.append({"path": cur_path, "kind": "delete", "diff": diff})
        else:
            target_path = cur_move_path or cur_path
            diff = _format_update_hunks(cur_path, target_path, cur_body)
            results.append({"path": target_path, "kind": "edit", "diff": diff})

        cur_kind = None
        cur_path = ""
        cur_move_path = ""
        cur_body = []

    for line in lines:
        stripped = line.strip()
        if stripped == "*** Begin Patch":
            in_patch = True
            continue
        if stripped == "*** End Patch":
            _flush()
            break

        if not in_patch:
            if stripped.startswith(("*** Add File:", "*** Update File:", "*** Delete File:")):
                in_patch = True
                started_implicitly = True
            else:
                continue

        if line.startswith("*** Add File:"):
            _flush()
            cur_kind = "create"
            cur_path = line[len("*** Add File:") :].strip()
            continue
        if line.startswith("*** Update File:"):
            _flush()
            cur_kind = "edit"
            cur_path = line[len("*** Update File:") :].strip()
            continue
        if line.startswith("*** Delete File:"):
            _flush()
            cur_kind = "delete"
            cur_path = line[len("*** Delete File:") :].strip()
            continue
        if line.startswith("*** Move to:") and cur_kind == "edit":
            cur_move_path = line[len("*** Move to:") :].strip()
            continue

        if cur_kind is not None:
            cur_body.append(line)

    if in_patch or started_implicitly:
        _flush()
    return results


def _normalize_file_change_kind(raw_kind: Any) -> str:
    k = str(raw_kind or "").strip().lower()
    if k in ("add", "added", "create", "created", "new"):
        return "create"
    if k in ("delete", "deleted", "remove", "removed"):
        return "delete"
    return "edit"


def _parse_patch_changes(changes: Any) -> list[dict[str, Any]]:
    """Normalize Codex `patch_apply_end` map or `FileChange` list/map into file_change dicts."""
    out: list[dict[str, Any]] = []
    if isinstance(changes, dict):
        for orig_path, detail in changes.items():
            if not isinstance(orig_path, str) or not orig_path:
                continue
            if isinstance(detail, dict):
                kind = _normalize_file_change_kind(detail.get("type") or detail.get("kind"))
                move_path = str(detail.get("move_path") or detail.get("new_path") or "").strip()
                target_path = move_path or orig_path
                diff = _format_synthetic_diff(
                    target_path,
                    kind,
                    content=str(detail.get("content") or ""),
                    unified_diff=str(detail.get("unified_diff") or detail.get("diff") or ""),
                    old_path=orig_path,
                )
                out.append({"path": target_path, "kind": kind, "diff": diff})
            elif isinstance(detail, str):
                kind = _normalize_file_change_kind(detail)
                out.append({"path": orig_path, "kind": kind, "diff": ""})
    elif isinstance(changes, list):
        for entry in changes:
            if not isinstance(entry, dict):
                continue
            orig_path = str(entry.get("path") or entry.get("file_path") or "").strip()
            if not orig_path:
                continue
            kind = _normalize_file_change_kind(entry.get("kind") or entry.get("type"))
            move_path = str(entry.get("move_path") or entry.get("new_path") or "").strip()
            target_path = move_path or orig_path
            diff = _format_synthetic_diff(
                target_path,
                kind,
                content=str(entry.get("content") or ""),
                unified_diff=str(entry.get("unified_diff") or entry.get("diff") or ""),
                old_path=orig_path,
            )
            out.append({"path": target_path, "kind": kind, "diff": diff})
    return out


def _parse_codex_agent_status_value(val: Any, *, default: str = "working") -> tuple[str, str]:
    """Normalize Codex subagent status (string or tagged enum dict) into (state, detail_text)."""
    if isinstance(val, str):
        s = val.strip().lower()
        if s in ("completed", "done", "finished", "success", "succeeded"):
            return "completed", ""
        if s in ("failed", "error", "errored"):
            return "failed", ""
        if s in ("stopped", "closed", "shutdown", "interrupted", "cancelled", "canceled", "killed"):
            return "stopped", ""
        if s in ("working", "running", "started", "spawned", "in_progress", "interacted", "pending", "pending_init"):
            return "working", ""
        if s == "idle":
            return "idle", ""
        return default, ""

    if isinstance(val, dict):
        if "status" in val or "state" in val:
            state, _ = _parse_codex_agent_status_value(
                val.get("status") if "status" in val else val.get("state"),
                default=default,
            )
            msg = str(val.get("message") or val.get("result") or val.get("output") or val.get("error") or "").strip()
            return state, msg
        for key in ("completed", "done", "errored", "failed", "error", "shutdown", "stopped", "interrupted", "running", "working"):
            if key in val:
                state, _ = _parse_codex_agent_status_value(key, default=default)
                raw_msg = val[key]
                msg = raw_msg.strip() if isinstance(raw_msg, str) else (_extract_codex_text(raw_msg).strip() if raw_msg else "")
                return state, msg
    return default, ""


def _extract_web_results(data: Any) -> list[dict[str, Any]]:
    """Extract clickable WebResultLink dicts ({title, url, snippet?}) from search payloads."""
    if isinstance(data, str):
        s = data.strip()
        if s.startswith(("{", "[")):
            try:
                data = json.loads(s)
            except (json.JSONDecodeError, ValueError):
                return []
        else:
            return []

    raw_list: list[Any] = []
    if isinstance(data, list):
        raw_list = data
    elif isinstance(data, dict):
        for key in ("web_results", "sources", "results", "items", "citations"):
            val = data.get(key)
            if isinstance(val, list) and val:
                raw_list = val
                break
        if not raw_list and isinstance(data.get("action"), dict):
            return _extract_web_results(data["action"])

    out: list[dict[str, Any]] = []
    seen_urls: set[str] = set()
    for item in raw_list:
        if not isinstance(item, dict):
            continue
        url = str(item.get("url") or item.get("uri") or item.get("link") or "").strip()
        if not url or not url.lower().startswith(("http://", "https://")):
            continue
        if url in seen_urls:
            continue
        seen_urls.add(url)
        title = str(item.get("title") or item.get("name") or url).strip()
        entry: dict[str, Any] = {"title": title, "url": url}
        snippet = str(item.get("snippet") or item.get("description") or item.get("summary") or "").strip()
        if snippet:
            entry["snippet"] = snippet[:300]
        out.append(entry)
    return out


def _extract_mcp_server(name: str, payload: dict[str, Any] | None = None) -> str:
    """Resolve MCP server name from invocation/payload metadata or `mcp__<server>__<tool>`."""
    if isinstance(payload, dict):
        for key in ("mcp_server", "server"):
            v = payload.get(key)
            if isinstance(v, str) and v.strip():
                return v.strip()
        inv = payload.get("invocation")
        if isinstance(inv, dict) and isinstance(inv.get("server"), str) and inv["server"].strip():
            return inv["server"].strip()
        ns = payload.get("namespace")
        if isinstance(ns, str) and ns.strip() and ns.strip().lower() not in _BUILTIN_NAMESPACES:
            return ns.strip()
    if name.startswith("mcp__"):
        parts = name.split("__")
        if len(parts) >= 3 and parts[1]:
            return parts[1]
    return ""


def _codex_tool_summary(name: str, tool_input: dict[str, Any]) -> str:
    def _pick(key: str) -> str:
        val = tool_input.get(key)
        if isinstance(val, str):
            return val
        if isinstance(val, list) and all(isinstance(x, str) for x in val):
            return " ".join(val)
        return ""

    if name in _SHELL_TOOL_NAMES:
        return _one_line(_pick("command") or _pick("cmd") or _pick("raw"))
    if name == "view_image":
        return _one_line(_pick("path") or _pick("file_path"))
    if name == "web_search":
        return _one_line(_pick("query") or _pick("q"))
    return _one_line(
        _pick("description")
        or _pick("path")
        or _pick("file_path")
        or _pick("command")
        or _pick("cmd")
        or _pick("query")
        or _pick("url"),
        80,
    )


def _agent_label_from_path(agent_path: str, fallback: str = "Subagent") -> str:
    cleaned = (agent_path or "").strip().strip("/")
    if not cleaned:
        return fallback
    tail = cleaned.split("/")[-1].strip()
    return _one_line(tail or cleaned, 100)


def _codex_record_key(record: dict[str, Any], payload: dict[str, Any]) -> str:
    rtype = str(record.get("type") or "")
    ptype = str(payload.get("type") or "")
    prefix = f"{rtype}:{ptype}"
    for candidate in (
        record.get("id"),
        payload.get("id"),
    ):
        if isinstance(candidate, str) and candidate:
            return f"{prefix}:{candidate}"
    item = payload.get("item")
    if isinstance(item, dict):
        item_id = item.get("id")
        if isinstance(item_id, str) and item_id:
            return f"{prefix}:{item.get('type') or ''}:{item_id}"
    call_id = payload.get("call_id")
    if isinstance(call_id, str) and call_id:
        return f"{prefix}:{call_id}"
    ts = str(record.get("timestamp") or "")
    ordinal = record.get("ordinal")
    turn_id = str(payload.get("turn_id") or "")
    snippet = json.dumps(payload, sort_keys=True, ensure_ascii=False)[:192]
    return f"{prefix}:{turn_id}:{ordinal}:{ts}:{snippet}"


class CodexTranscriptAdapter(TranscriptAdapter):
    """Parses Codex CLI JSONL rollout transcripts into ChatEvent v1 dicts."""

    provider = "codex"

    def __init__(self) -> None:
        super().__init__()
        self._model: str = ""
        self._session_id: str = ""
        self._tool_names: dict[str, str] = {}
        self._suppressed_tool_results: set[str] = set()
        self._completed_tool_results: set[str] = set()
        self._started_tool_ids: set[str] = set()
        self._emitted_patch_calls: set[str] = set()
        self._open_shell_calls: list[str] = []
        self._view_image_paths: dict[str, str] = {}
        self._mcp_servers: dict[str, str] = {}
        self._tool_mcp_servers: dict[str, str] = {}
        self._subagents: dict[str, dict[str, Any]] = {}
        self._subagent_by_id: dict[str, dict[str, Any]] = {}
        self._spawn_calls: set[str] = set()
        self._wait_calls: set[str] = set()
        self._pending_inter_agent_meta: dict[str, Any] | None = None
        self._turn_user_sources: dict[str, set[str]] = {}
        self._turn_assistant_sources: dict[str, set[str]] = {}
        self._turn_reasoning_sources: dict[str, set[str]] = {}
        self._seen_assistant_msg_ids: set[str] = set()
        self._seen_reasoning_ids: set[str] = set()

    def reset(self) -> None:
        super().reset()
        self._model = ""
        self._session_id = ""
        self._tool_names.clear()
        self._suppressed_tool_results.clear()
        self._completed_tool_results.clear()
        self._started_tool_ids.clear()
        self._emitted_patch_calls.clear()
        self._open_shell_calls.clear()
        self._view_image_paths.clear()
        self._mcp_servers.clear()
        self._tool_mcp_servers.clear()
        self._subagents.clear()
        self._subagent_by_id.clear()
        self._spawn_calls.clear()
        self._wait_calls.clear()
        self._pending_inter_agent_meta = None
        self._reset_turn_dedup()
        self._seen_assistant_msg_ids.clear()
        self._seen_reasoning_ids.clear()

    def _reset_turn_dedup(self) -> None:
        self._turn_user_sources.clear()
        self._turn_assistant_sources.clear()
        self._turn_reasoning_sources.clear()

    def _should_emit_user(self, text: str, source: str, *, has_media: bool = False) -> bool:
        norm = _normalize_dedup_text(text)
        if not norm:
            if not has_media:
                return False
            norm = "__media_only__"
        sources = self._turn_user_sources.get(norm)
        if sources is not None:
            if source not in sources:
                sources.add(source)
                return False
            self._turn_user_sources[norm] = {source}
        else:
            self._turn_user_sources[norm] = {source}
        self._turn_assistant_sources.clear()
        self._turn_reasoning_sources.clear()
        return True

    def _should_emit_assistant(self, text: str, source: str, *, msg_id: str = "") -> bool:
        norm = _normalize_dedup_text(text)
        if not norm:
            return False
        if msg_id and msg_id in self._seen_assistant_msg_ids:
            return False
        sources = self._turn_assistant_sources.get(norm)
        if sources is not None:
            if source not in sources:
                sources.add(source)
                if msg_id:
                    self._seen_assistant_msg_ids.add(msg_id)
                return False
            self._turn_assistant_sources[norm] = {source}
        else:
            self._turn_assistant_sources[norm] = {source}
        if msg_id:
            self._seen_assistant_msg_ids.add(msg_id)
        self._turn_user_sources.clear()
        return True

    def _should_emit_reasoning(self, text: str, source: str, *, item_id: str = "") -> bool:
        norm = _normalize_dedup_text(text)
        if not norm:
            return False
        if item_id and item_id in self._seen_reasoning_ids:
            return False
        sources = self._turn_reasoning_sources.get(norm)
        if sources is not None:
            if source not in sources:
                sources.add(source)
                if item_id:
                    self._seen_reasoning_ids.add(item_id)
                return False
            self._turn_reasoning_sources[norm] = {source}
        else:
            self._turn_reasoning_sources[norm] = {source}
        if item_id:
            self._seen_reasoning_ids.add(item_id)
        self._turn_user_sources.clear()
        return True

    def _emit_compaction_notice(
        self,
        payload: dict[str, Any],
        *,
        sid: str,
        ts: Any,
        rkey: str,
    ) -> list[dict[str, Any]]:
        tokens_before = _parse_int_opt(
            payload.get("tokens_before")
            or payload.get("pre_tokens")
            or payload.get("preTokens")
        )
        tokens_after = _parse_int_opt(
            payload.get("tokens_after")
            or payload.get("post_tokens")
            or payload.get("postTokens")
        )
        return [
            make_event(
                "notice",
                session_id=sid,
                seq=self._next_seq(),
                event_id=stable_event_id("codex", rkey, 0, "notice"),
                ts=ts,
                provider=self.provider,
                kind="compaction",
                label="上下文已压缩",
                tone="info",
                tokens_before=tokens_before,
                tokens_after=tokens_after,
            )
        ]

    def _emit_file_changes(
        self,
        changes: list[dict[str, Any]],
        *,
        sid: str,
        ts: Any,
        rkey: str,
        tool_id: str = "",
    ) -> list[dict[str, Any]]:
        events: list[dict[str, Any]] = []
        for idx, ch in enumerate(changes):
            path = str(ch.get("path") or "").strip()
            if not path:
                continue
            events.append(
                make_event(
                    "file_change",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("codex", rkey, idx, "file_change"),
                    ts=ts,
                    provider=self.provider,
                    path=path,
                    diff=str(ch.get("diff") or ""),
                    kind=str(ch.get("kind") or "edit"),
                    tool_id=tool_id or None,
                )
            )
        return events

    def _register_subagent(
        self,
        *,
        agent_id: str,
        tool_id: str = "",
        label: str = "",
        agent_type: str = "",
        model: str = "",
        description: str = "",
        aliases: tuple[str, ...] = (),
        track_spawn_tool: bool = False,
    ) -> dict[str, Any]:
        existing = (
            self._subagent_by_id.get(agent_id)
            or (self._subagents.get(tool_id) if tool_id else None)
            or next((self._subagent_by_id[a] for a in aliases if a and a in self._subagent_by_id), None)
        )
        meta: dict[str, Any] = dict(existing) if existing else {}
        if agent_id:
            meta["agent_id"] = agent_id
        elif tool_id and not meta.get("agent_id"):
            meta["agent_id"] = tool_id
        if tool_id and track_spawn_tool:
            meta["tool_id"] = tool_id
        if label:
            meta["label"] = label
        elif not meta.get("label"):
            meta["label"] = agent_id or "Subagent"
        if agent_type:
            meta["agent_type"] = agent_type
        if model:
            meta["model"] = model
        if description:
            meta["description"] = description

        if tool_id and track_spawn_tool:
            self._subagents[tool_id] = meta
            self._spawn_calls.add(tool_id)
        if meta.get("agent_id"):
            self._subagent_by_id[str(meta["agent_id"])] = meta
        for alias in aliases:
            if alias:
                self._subagent_by_id[alias] = meta
        return meta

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

        if rtype == "compacted":
            self._reset_turn_dedup()
            return self._emit_compaction_notice(payload, sid=sid, ts=ts, rkey=rkey)

        if rtype == "inter_agent_communication_metadata":
            return self._parse_inter_agent_metadata(payload, sid=sid, ts=ts, rkey=rkey)

        if rtype == "response_item":
            return self._parse_response_item(payload, sid=sid, ts=ts, rkey=rkey)
        if rtype == "event_msg":
            return self._parse_event_msg(payload, sid=sid, ts=ts, rkey=rkey)
        return []

    def _parse_inter_agent_metadata(
        self,
        payload: dict[str, Any],
        *,
        sid: str,
        ts: Any,
        rkey: str,
    ) -> list[dict[str, Any]]:
        text = _extract_codex_text(
            payload.get("message") or payload.get("text") or payload.get("content")
        ).strip()
        author = str(
            payload.get("author")
            or payload.get("sender")
            or payload.get("from")
            or payload.get("sender_id")
            or ""
        ).strip()
        recipient = str(
            payload.get("recipient")
            or payload.get("target")
            or payload.get("to")
            or ""
        ).strip()
        if not text:
            self._pending_inter_agent_meta = dict(payload)
            return []
        meta = self._subagent_by_id.get(author) if author else None
        sender_label = (meta.get("label") if meta else "") or _agent_label_from_path(author, "Subagent")
        direction = "outbound" if author.lower() in ("parent", "root", "main") else "inbound"
        sender_kind = "parent" if direction == "outbound" else "subagent"
        return [
            make_event(
                "agent_message",
                session_id=sid,
                seq=self._next_seq(),
                event_id=stable_event_id("codex", rkey, 0, "agent_message"),
                ts=ts,
                provider=self.provider,
                sender_id=author or None,
                sender_label=sender_label,
                sender_kind=sender_kind,
                target=recipient or None,
                direction=direction,
                summary=_one_line(text, 120),
                text=text,
            )
        ]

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
            content = payload.get("content")
            if role == "user":
                raw_text = _extract_codex_text(content)
                text = _clean_codex_user_text(raw_text)
                media = _extract_codex_media(content)
                if not text and not media:
                    return []
                if not self._should_emit_user(text, "ri", has_media=bool(media)):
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
                        media=media or None,
                    )
                ]
            if role == "assistant":
                text = _extract_codex_text(content).strip()
                msg_id = str(payload.get("id") or "")
                if not text or not self._should_emit_assistant(text, "ri", msg_id=msg_id):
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
                        message_id=msg_id or None,
                        model=self._model or None,
                    )
                ]
            return []

        if ptype == "agent_message":
            self._pending_inter_agent_meta = None
            author = str(payload.get("author") or payload.get("sender") or "").strip()
            recipient = str(payload.get("recipient") or payload.get("target") or "").strip()
            text = _extract_codex_text(
                payload.get("content") or payload.get("message") or payload.get("text")
            ).strip()
            if not text:
                return []
            meta = self._subagent_by_id.get(author) if author else None
            is_parent = author.lower() in ("parent", "root", "main")
            sender_kind = "parent" if is_parent else "subagent"
            direction = "outbound" if is_parent else "inbound"
            sender_label = (
                "parent"
                if is_parent
                else ((meta.get("label") if meta else "") or _agent_label_from_path(author, "Subagent"))
            )
            return [
                make_event(
                    "agent_message",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("codex", rkey, 0, "agent_message"),
                    ts=ts,
                    provider=self.provider,
                    sender_id=author or None,
                    sender_label=sender_label,
                    sender_kind=sender_kind,
                    target=recipient or None,
                    direction=direction,
                    summary=_one_line(text, 120),
                    text=text,
                )
            ]

        if ptype == "reasoning":
            text = _extract_codex_text(
                payload.get("summary") or payload.get("content") or payload.get("text")
            ).strip()
            item_id = str(payload.get("id") or "")
            if not text or not self._should_emit_reasoning(text, "ri", item_id=item_id):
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
            return self._parse_tool_call(payload, sid=sid, ts=ts, rkey=rkey)

        if ptype in ("function_call_output", "custom_tool_call_output", "local_shell_call_output"):
            return self._parse_tool_output(payload, sid=sid, ts=ts, rkey=rkey)

        if ptype == "local_shell_call":
            return self._parse_local_shell_call(payload, sid=sid, ts=ts, rkey=rkey)

        if ptype == "web_search_call":
            return self._parse_web_search_call(payload, sid=sid, ts=ts, rkey=rkey)

        if ptype == "compaction":
            self._reset_turn_dedup()
            return self._emit_compaction_notice(payload, sid=sid, ts=ts, rkey=rkey)

        return []

    def _parse_local_shell_call(
        self,
        payload: dict[str, Any],
        *,
        sid: str,
        ts: Any,
        rkey: str,
    ) -> list[dict[str, Any]]:
        tool_id = str(payload.get("call_id") or payload.get("id") or "")
        action = payload.get("action") if isinstance(payload.get("action"), dict) else {}
        cmd = (
            action.get("command")
            if action.get("command") is not None
            else (
                action.get("cmd")
                if action.get("cmd") is not None
                else (payload.get("command") if payload.get("command") is not None else payload.get("cmd"))
            )
        )
        tool_input: dict[str, Any] = {}
        if cmd is not None:
            tool_input["command"] = cmd
        cwd = action.get("working_directory") or action.get("cwd") or payload.get("cwd")
        if isinstance(cwd, str) and cwd:
            tool_input["cwd"] = cwd
        if tool_id:
            self._tool_names[tool_id] = "local_shell"
            self._started_tool_ids.add(tool_id)
            self._open_shell_calls.append(tool_id)
        self._turn_user_sources.clear()
        self._turn_assistant_sources.clear()
        summary = _codex_tool_summary("local_shell", tool_input)
        return [
            make_event(
                "tool_start",
                session_id=sid,
                seq=self._next_seq(),
                event_id=stable_event_id("codex", rkey, 0, "tool_start"),
                ts=ts,
                provider=self.provider,
                tool_id=tool_id,
                name="local_shell",
                input=tool_input,
                summary=summary or None,
            )
        ]

    def _parse_web_search_call(
        self,
        payload: dict[str, Any],
        *,
        sid: str,
        ts: Any,
        rkey: str,
    ) -> list[dict[str, Any]]:
        tool_id = str(payload.get("call_id") or payload.get("id") or stable_event_id("codex", rkey, 0, "ws"))
        action = payload.get("action") if isinstance(payload.get("action"), dict) else {}
        query = str(action.get("query") or payload.get("query") or "").strip()
        if not query and isinstance(action.get("queries"), list) and action["queries"]:
            query = str(action["queries"][0] or "").strip()
        tool_input: dict[str, Any] = {}
        if query:
            tool_input["query"] = query
        elif action:
            tool_input = dict(action)
        self._tool_names[tool_id] = "web_search"
        self._started_tool_ids.add(tool_id)
        self._turn_user_sources.clear()
        self._turn_assistant_sources.clear()

        events: list[dict[str, Any]] = [
            make_event(
                "tool_start",
                session_id=sid,
                seq=self._next_seq(),
                event_id=stable_event_id("codex", rkey, 0, "tool_start"),
                ts=ts,
                provider=self.provider,
                tool_id=tool_id,
                name="web_search",
                input=tool_input,
                summary=_one_line(query) or None,
            )
        ]

        web_results = _extract_web_results(action) or _extract_web_results(payload)
        if web_results:
            self._completed_tool_results.add(tool_id)
            summary_lines = [f"- {r['title']} ({r['url']})" for r in web_results[:10]]
            events.append(
                make_event(
                    "tool_result",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("codex", rkey, 1, "tool_result"),
                    ts=ts,
                    provider=self.provider,
                    tool_id=tool_id,
                    name="web_search",
                    output="\n".join(summary_lines),
                    is_error=False,
                    web_results=web_results,
                )
            )
        return events

    def _parse_tool_call(
        self,
        payload: dict[str, Any],
        *,
        sid: str,
        ts: Any,
        rkey: str,
    ) -> list[dict[str, Any]]:
        tool_id = str(payload.get("call_id") or payload.get("id") or "")
        name = str(payload.get("name") or "")
        raw_args = payload.get("arguments")
        if raw_args is None:
            raw_args = payload.get("input")
        parsed_args = _parse_codex_args(raw_args)

        if tool_id and name:
            self._tool_names[tool_id] = name

        self._turn_user_sources.clear()
        self._turn_assistant_sources.clear()

        # 1. update_plan -> task_list
        if name == "update_plan":
            if tool_id:
                self._suppressed_tool_results.add(tool_id)
            tasks = _normalize_codex_plan(parsed_args.get("plan") or parsed_args.get("steps"))
            explanation = str(parsed_args.get("explanation") or "").strip() or None
            return [
                make_event(
                    "task_list",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("codex", rkey, 0, "task_list"),
                    ts=ts,
                    provider=self.provider,
                    tasks=tasks,
                    explanation=explanation,
                )
            ]

        # 2. apply_patch -> file_change
        if name == "apply_patch":
            raw_patch = ""
            for key in ("input", "patch", "raw", "diff"):
                val = parsed_args.get(key)
                if isinstance(val, str) and val.strip():
                    raw_patch = val
                    break
            if not raw_patch and isinstance(raw_args, str) and "*** Begin Patch" in raw_args:
                raw_patch = raw_args
            changes = _parse_begin_patch(raw_patch)
            if changes:
                if tool_id:
                    self._emitted_patch_calls.add(tool_id)
                    self._suppressed_tool_results.add(tool_id)
                return self._emit_file_changes(
                    changes, sid=sid, ts=ts, rkey=rkey, tool_id=tool_id
                )

        # 3. spawn_agent -> subagent_update(state="working")
        if name == "spawn_agent":
            task_name = str(
                parsed_args.get("task_name")
                or parsed_args.get("name")
                or parsed_args.get("nickname")
                or ""
            ).strip()
            agent_type = str(
                parsed_args.get("agent_type") or parsed_args.get("role") or ""
            ).strip()
            model_arg = str(parsed_args.get("model") or "").strip()
            message = str(
                parsed_args.get("message")
                or parsed_args.get("prompt")
                or parsed_args.get("description")
                or ""
            ).strip()
            label = _one_line(task_name or agent_type or message or "Subagent", 100)
            desc = message[:240] if message else ""
            meta = self._register_subagent(
                agent_id=tool_id or task_name or "subagent",
                tool_id=tool_id,
                label=label,
                agent_type=agent_type,
                model=model_arg,
                description=desc,
                aliases=(task_name,) if task_name else (),
                track_spawn_tool=True,
            )
            return [
                make_event(
                    "subagent_update",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("codex", rkey, 0, "subagent_update"),
                    ts=ts,
                    provider=self.provider,
                    agent_id=meta["agent_id"],
                    tool_id=tool_id or None,
                    label=meta["label"],
                    agent_type=meta.get("agent_type") or None,
                    model=meta.get("model") or None,
                    state="working",
                    description=meta.get("description") or None,
                )
            ]

        # 4. send_message / send_input -> agent_message(outbound, parent)
        if name in ("send_message", "send_input"):
            if tool_id:
                self._suppressed_tool_results.add(tool_id)
            target = str(
                parsed_args.get("target")
                or parsed_args.get("id")
                or parsed_args.get("agent_id")
                or parsed_args.get("recipient")
                or ""
            ).strip()
            text = str(
                parsed_args.get("message")
                or parsed_args.get("input")
                or parsed_args.get("text")
                or ""
            ).strip()
            if not text:
                text = json.dumps(parsed_args, ensure_ascii=False)
            meta = self._subagent_by_id.get(target) if target else None
            resolved_target = (meta.get("label") if meta else "") or target
            return [
                make_event(
                    "agent_message",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("codex", rkey, 0, "agent_message"),
                    ts=ts,
                    provider=self.provider,
                    sender_label="parent",
                    sender_kind="parent",
                    target=resolved_target or None,
                    direction="outbound",
                    summary=_one_line(text, 120),
                    text=text,
                )
            ]

        # 5. close_agent -> subagent_update(state="stopped")
        if name == "close_agent":
            if tool_id:
                self._suppressed_tool_results.add(tool_id)
            target_id = str(
                parsed_args.get("id")
                or parsed_args.get("agent_id")
                or parsed_args.get("target")
                or ""
            ).strip()
            meta = self._register_subagent(
                agent_id=target_id or tool_id or "subagent",
                tool_id=tool_id,
            )
            return [
                make_event(
                    "subagent_update",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("codex", rkey, 0, "subagent_update"),
                    ts=ts,
                    provider=self.provider,
                    agent_id=meta["agent_id"],
                    tool_id=tool_id or None,
                    label=meta["label"],
                    agent_type=meta.get("agent_type") or None,
                    model=meta.get("model") or None,
                    state="stopped",
                )
            ]

        # 6. wait / wait_agent for subagents -> defer structured subagent_update to output
        if name == "wait_agent" or (
            name == "wait"
            and any(k in parsed_args for k in ("ids", "agent_ids", "targets"))
        ):
            if tool_id:
                self._wait_calls.add(tool_id)
            return []

        # 7. view_image path tracking
        if name == "view_image" and tool_id:
            img_path = str(parsed_args.get("path") or parsed_args.get("file_path") or "").strip()
            if img_path:
                self._view_image_paths[tool_id] = img_path

        # 8. Normalize shell tool args (`cmd` -> `command`, raw `exec` -> `command`)
        if name in _SHELL_TOOL_NAMES:
            if "command" not in parsed_args:
                if "cmd" in parsed_args:
                    parsed_args = dict(parsed_args)
                    parsed_args["command"] = parsed_args["cmd"]
                elif name == "exec" and isinstance(parsed_args.get("raw"), str):
                    parsed_args = dict(parsed_args)
                    parsed_args["command"] = parsed_args["raw"]
            if tool_id:
                self._open_shell_calls.append(tool_id)

        if tool_id:
            self._started_tool_ids.add(tool_id)

        mcp_server = (
            _extract_mcp_server(name, payload)
            or (self._mcp_servers.get(tool_id) if tool_id else "")
            or self._tool_mcp_servers.get(name, "")
        )
        if tool_id and mcp_server:
            self._mcp_servers[tool_id] = mcp_server
            if name:
                self._tool_mcp_servers[name] = mcp_server

        summary = _codex_tool_summary(name, parsed_args)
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
                summary=summary or None,
                mcp_server=mcp_server or None,
            )
        ]

    def _parse_wait_output(
        self,
        raw_output: Any,
        *,
        tool_id: str,
        sid: str,
        ts: Any,
        rkey: str,
    ) -> list[dict[str, Any]]:
        parsed = _parse_codex_args(raw_output)
        status_map: dict[str, Any] = {}
        for key in ("status", "agents_states", "agents", "results"):
            val = parsed.get(key)
            if isinstance(val, dict) and val:
                status_map = val
                break
        if not status_map:
            return []

        events: list[dict[str, Any]] = []
        for idx, (aid, raw_st) in enumerate(status_map.items()):
            agent_id = str(aid).strip()
            if not agent_id:
                continue
            state, detail = _parse_codex_agent_status_value(raw_st, default="completed")
            meta = self._register_subagent(agent_id=agent_id, tool_id=tool_id)
            events.append(
                make_event(
                    "subagent_update",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("codex", rkey, idx, "subagent_update"),
                    ts=ts,
                    provider=self.provider,
                    agent_id=meta["agent_id"],
                    tool_id=tool_id or None,
                    label=meta["label"],
                    agent_type=meta.get("agent_type") or None,
                    model=meta.get("model") or None,
                    state=state,
                    summary=_one_line(detail, 160) if detail else None,
                    result=detail[:4000] if detail and state in ("completed", "failed") else None,
                )
            )
        return events

    def _parse_tool_output(
        self,
        payload: dict[str, Any],
        *,
        sid: str,
        ts: Any,
        rkey: str,
    ) -> list[dict[str, Any]]:
        tool_id = str(payload.get("call_id") or payload.get("id") or "")
        if tool_id and tool_id in self._completed_tool_results:
            return []

        if tool_id and tool_id in self._open_shell_calls:
            self._open_shell_calls.remove(tool_id)

        name = self._tool_names.get(tool_id, "")
        raw_output = payload.get("output")
        is_shell = name in _SHELL_TOOL_NAMES
        output, exit_code, duration_ms, explicit_err = _unwrap_codex_tool_output(
            raw_output, is_shell=is_shell
        )
        is_error = (
            explicit_err
            if explicit_err is not None
            else _detect_codex_output_error(payload, output, exit_code=exit_code)
        )

        # 1. spawn_agent output -> update subagent with returned agent_id / status
        if name == "spawn_agent" or tool_id in self._spawn_calls:
            parsed = _parse_codex_args(raw_output)
            returned_id = str(
                parsed.get("agent_id")
                or parsed.get("thread_id")
                or parsed.get("id")
                or parsed.get("task_name")
                or ""
            ).strip()
            nickname = str(parsed.get("nickname") or parsed.get("name") or "").strip()
            raw_status = parsed.get("status")
            if is_error:
                state, detail = "failed", output
            elif raw_status is not None:
                state, detail = _parse_codex_agent_status_value(raw_status, default="working")
            else:
                state, detail = "working", ""
            meta = self._register_subagent(
                agent_id=returned_id or (self._subagents.get(tool_id, {}).get("agent_id") or tool_id),
                tool_id=tool_id,
                label=nickname,
                aliases=(nickname, returned_id),
            )
            return [
                make_event(
                    "subagent_update",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("codex", rkey, 0, "subagent_update"),
                    ts=ts,
                    provider=self.provider,
                    agent_id=meta["agent_id"],
                    tool_id=tool_id or None,
                    label=meta["label"],
                    agent_type=meta.get("agent_type") or None,
                    model=meta.get("model") or None,
                    state=state,
                    description=meta.get("description") or None,
                    summary=_one_line(detail, 160) if detail else None,
                    result=detail[:4000] if detail and state in ("completed", "failed") else None,
                    has_transcript=True if returned_id else None,
                )
            ]

        # 2. wait / wait_agent output -> subagent_update per reported agent
        if tool_id in self._wait_calls:
            self._wait_calls.discard(tool_id)
            wait_events = self._parse_wait_output(
                raw_output, tool_id=tool_id, sid=sid, ts=ts, rkey=rkey
            )
            if wait_events:
                return wait_events
            if not is_error:
                return []

        # 3. Suppressed trivial acks (update_plan, apply_patch, send_message, close_agent)
        if tool_id in self._suppressed_tool_results:
            if not is_error:
                return []

        # 4. Media attachments (view_image or image blocks in tool output)
        path_hint = self._view_image_paths.get(tool_id, "")
        media = _extract_codex_media(raw_output, path_hint=path_hint)
        if name == "view_image" and not media and path_hint and not is_error:
            fallback_media = _make_media_item(path=path_hint)
            if fallback_media:
                media = [fallback_media]

        # 5. Clickable web results (web_search or search outputs)
        web_results = _extract_web_results(raw_output) if (name == "web_search" or "search" in name.lower()) else []

        mcp_server = self._mcp_servers.get(tool_id) or (self._tool_mcp_servers.get(name) if name else "")
        if tool_id:
            self._completed_tool_results.add(tool_id)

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
                exit_code=exit_code,
                duration_ms=duration_ms,
                media=media or None,
                web_results=web_results or None,
                mcp_server=mcp_server or None,
            )
        ]

    def _parse_mcp_tool_call_begin(
        self,
        payload: dict[str, Any],
        *,
        sid: str,
        ts: Any,
        rkey: str,
    ) -> list[dict[str, Any]]:
        tool_id = str(payload.get("call_id") or payload.get("id") or "")
        inv = payload.get("invocation") if isinstance(payload.get("invocation"), dict) else {}
        server = str(inv.get("server") or payload.get("server") or "").strip()
        tool_name = str(inv.get("tool") or payload.get("tool") or "").strip()
        if tool_id and tool_name:
            self._tool_names[tool_id] = tool_name
        if tool_id and server:
            self._mcp_servers[tool_id] = server
        if tool_name and server:
            self._tool_mcp_servers[tool_name] = server
        if tool_id and tool_id in self._started_tool_ids:
            return []
        if tool_id:
            self._started_tool_ids.add(tool_id)
        args = _parse_codex_args(inv.get("arguments") if "arguments" in inv else payload.get("arguments"))
        return [
            make_event(
                "tool_start",
                session_id=sid,
                seq=self._next_seq(),
                event_id=stable_event_id("codex", rkey, 0, "tool_start"),
                ts=ts,
                provider=self.provider,
                tool_id=tool_id,
                name=tool_name or "mcp_tool",
                input=args,
                summary=_codex_tool_summary(tool_name, args) or None,
                mcp_server=server or None,
            )
        ]

    def _parse_mcp_tool_call_end(
        self,
        payload: dict[str, Any],
        *,
        sid: str,
        ts: Any,
        rkey: str,
    ) -> list[dict[str, Any]]:
        tool_id = str(payload.get("call_id") or payload.get("id") or "")
        inv = payload.get("invocation") if isinstance(payload.get("invocation"), dict) else {}
        server = str(
            inv.get("server")
            or payload.get("server")
            or (self._mcp_servers.get(tool_id) if tool_id else "")
            or ""
        ).strip()
        tool_name = str(
            inv.get("tool")
            or payload.get("tool")
            or (self._tool_names.get(tool_id) if tool_id else "")
            or ""
        ).strip()
        if tool_id and server:
            self._mcp_servers[tool_id] = server
        if tool_name and server:
            self._tool_mcp_servers[tool_name] = server
        if tool_id and tool_name:
            self._tool_names[tool_id] = tool_name

        duration_ms = _duration_obj_to_ms(payload.get("duration"))
        if duration_ms is None:
            duration_ms = _duration_obj_to_ms(payload.get("duration_ms"))

        res = payload.get("result")
        is_error = False
        output = ""
        media: list[dict[str, Any]] = []
        web_results: list[dict[str, Any]] = []

        if isinstance(res, dict) and "Ok" in res:
            ok_val = res["Ok"]
            if isinstance(ok_val, dict):
                is_error = bool(ok_val.get("isError") or ok_val.get("is_error"))
                content = ok_val.get("content")
                media = _extract_codex_media(content)
                output = _extract_codex_text(content).strip()
                structured = ok_val.get("structuredContent")
                if not output and structured is not None:
                    try:
                        output = json.dumps(structured, ensure_ascii=False)
                    except (TypeError, ValueError):
                        output = str(structured)
                if structured is not None:
                    web_results = _extract_web_results(structured)
                elif output:
                    web_results = _extract_web_results(output)
            else:
                output = _extract_codex_text(ok_val).strip()
        elif isinstance(res, dict) and "Err" in res:
            is_error = True
            output = _extract_codex_text(res["Err"]).strip()
        else:
            is_error = bool(payload.get("is_error") or payload.get("error"))
            raw_val = res if res is not None else (payload.get("output") or payload.get("error"))
            output = _extract_codex_text(raw_val).strip()

        if tool_id:
            self._completed_tool_results.add(tool_id)

        return [
            make_event(
                "tool_result",
                session_id=sid,
                seq=self._next_seq(),
                event_id=stable_event_id("codex", rkey, 0, "tool_result"),
                ts=ts,
                provider=self.provider,
                tool_id=tool_id,
                name=tool_name or "mcp_tool",
                output=output,
                is_error=is_error,
                duration_ms=duration_ms,
                media=media or None,
                web_results=web_results or None,
                mcp_server=server or None,
            )
        ]

    def _parse_item_completed(
        self,
        payload: dict[str, Any],
        *,
        sid: str,
        ts: Any,
        rkey: str,
    ) -> list[dict[str, Any]]:
        item = payload.get("item")
        if not isinstance(item, dict):
            return []
        itype = str(item.get("type") or "")
        item_id = str(item.get("id") or "")

        started_ms = _parse_int_opt(payload.get("started_at_ms"))
        completed_ms = _parse_int_opt(payload.get("completed_at_ms"))
        envelope_duration_ms = (
            completed_ms - started_ms
            if (started_ms is not None and completed_ms is not None and completed_ms >= started_ms)
            else None
        )

        # 1. Reasoning
        if itype == "Reasoning":
            raw_summary = (
                item.get("summary_text")
                or item.get("summary")
                or item.get("raw_content")
                or item.get("content")
                or item.get("text")
            )
            text = _extract_codex_text(raw_summary).strip()
            if not text or not self._should_emit_reasoning(text, "ic", item_id=item_id):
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

        # 2. AgentMessage
        if itype == "AgentMessage":
            text = _extract_codex_text(
                item.get("content") or item.get("text") or item.get("message")
            ).strip()
            if not text or not self._should_emit_assistant(text, "ic", msg_id=item_id):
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
                    message_id=item_id or None,
                    model=self._model or None,
                )
            ]

        # 3. UserMessage
        if itype == "UserMessage":
            content = item.get("content")
            raw_text = _extract_codex_text(
                content if content is not None else (item.get("text") or item.get("message"))
            )
            text = _clean_codex_user_text(raw_text)
            media = _extract_codex_media(
                content,
                images=item.get("images"),
                local_images=item.get("local_images"),
            )
            if not text and not media:
                return []
            if not self._should_emit_user(text, "ic", has_media=bool(media)):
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
                    media=media or None,
                )
            ]

        # 4. CommandExecution
        if itype == "CommandExecution":
            if item_id and item_id in self._completed_tool_results:
                return []
            cmd = item.get("command")
            cwd = item.get("cwd")
            exit_code = _parse_int_opt(item.get("exit_code"))
            status = str(item.get("status") or "").strip().lower()
            is_error = (exit_code is not None and exit_code != 0) or status in (
                "failed",
                "error",
                "declined",
            )
            duration_ms = _duration_obj_to_ms(item.get("duration"))
            if duration_ms is None:
                duration_ms = _duration_obj_to_ms(item.get("duration_ms"))
            if duration_ms is None:
                duration_ms = envelope_duration_ms
            output = _extract_codex_text(
                item.get("aggregated_output")
                if item.get("aggregated_output") is not None
                else item.get("output")
            )

            events: list[dict[str, Any]] = []
            # Pair with an open shell tool_start if present to avoid duplicate cards
            if item_id and item_id in self._started_tool_ids:
                resolved_tid = item_id
                if resolved_tid in self._open_shell_calls:
                    self._open_shell_calls.remove(resolved_tid)
                tool_name = self._tool_names.get(resolved_tid, "exec_command")
            elif self._open_shell_calls:
                resolved_tid = self._open_shell_calls.pop(0)
                tool_name = self._tool_names.get(resolved_tid, "exec_command")
            else:
                resolved_tid = item_id or stable_event_id("codex", rkey, 0, "cmd")
                tool_name = "exec_command"
                tool_input: dict[str, Any] = {}
                if cmd is not None:
                    tool_input["command"] = " ".join(str(x) for x in cmd) if isinstance(cmd, list) else cmd
                if isinstance(cwd, str) and cwd:
                    tool_input["cwd"] = cwd
                self._started_tool_ids.add(resolved_tid)
                self._tool_names[resolved_tid] = tool_name
                events.append(
                    make_event(
                        "tool_start",
                        session_id=sid,
                        seq=self._next_seq(),
                        event_id=stable_event_id("codex", rkey, 0, "tool_start"),
                        ts=ts,
                        provider=self.provider,
                        tool_id=resolved_tid,
                        name=tool_name,
                        input=tool_input,
                        summary=_codex_tool_summary(tool_name, tool_input) or None,
                    )
                )

            self._completed_tool_results.add(resolved_tid)
            if item_id:
                self._completed_tool_results.add(item_id)
            events.append(
                make_event(
                    "tool_result",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("codex", rkey, 1, "tool_result"),
                    ts=ts,
                    provider=self.provider,
                    tool_id=resolved_tid,
                    name=tool_name,
                    output=output,
                    is_error=is_error,
                    exit_code=exit_code,
                    duration_ms=duration_ms,
                )
            )
            return events

        # 5. ContextCompaction
        if itype == "ContextCompaction":
            self._reset_turn_dedup()
            return self._emit_compaction_notice(item, sid=sid, ts=ts, rkey=rkey)

        # 6. FileChange
        if itype in ("FileChange", "file_change"):
            patch_key = item_id or str(item.get("call_id") or "")
            if patch_key and patch_key in self._emitted_patch_calls:
                return []
            changes = _parse_patch_changes(item.get("changes"))
            if not changes and (item.get("path") or item.get("file_path")):
                changes = _parse_patch_changes([item])
            if changes:
                if patch_key:
                    self._emitted_patch_calls.add(patch_key)
                return self._emit_file_changes(
                    changes, sid=sid, ts=ts, rkey=rkey, tool_id=patch_key
                )
            return []

        # 7. Plan -> plan_review
        if itype == "Plan":
            plan_text = _extract_codex_text(
                item.get("text") or item.get("content") or item.get("plan")
            ).strip()
            if not plan_text:
                return []
            title = str(item.get("title") or "").strip() or None
            plan_path = str(item.get("plan_path") or item.get("path") or "").strip() or None
            status = str(item.get("status") or "presented").strip() or "presented"
            return [
                make_event(
                    "plan_review",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("codex", rkey, 0, "plan_review"),
                    ts=ts,
                    provider=self.provider,
                    tool_id=item_id or None,
                    title=title,
                    plan_path=plan_path,
                    plan_text=plan_text,
                    status=status,
                )
            ]

        # 8. SubAgentActivity -> subagent_update
        if itype == "SubAgentActivity":
            agent_thread_id = str(
                item.get("agent_thread_id") or item.get("agent_id") or item_id or ""
            ).strip()
            agent_path = str(item.get("agent_path") or item.get("name") or "").strip()
            kind = str(item.get("kind") or item.get("status") or "").strip()
            state, _ = _parse_codex_agent_status_value(kind, default="working")
            model = str(item.get("model") or "").strip()
            label = _agent_label_from_path(agent_path, "")
            meta = self._register_subagent(
                agent_id=agent_thread_id or agent_path or "subagent",
                label=label,
                model=model,
                aliases=(agent_path, label) if agent_path else (),
            )
            dur = envelope_duration_ms if state in ("completed", "failed", "stopped") else None
            summary = str(item.get("summary") or item.get("message") or "").strip() or None
            return [
                make_event(
                    "subagent_update",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("codex", rkey, 0, "subagent_update"),
                    ts=ts,
                    provider=self.provider,
                    agent_id=meta["agent_id"],
                    label=meta["label"],
                    agent_type=meta.get("agent_type") or None,
                    model=meta.get("model") or None,
                    state=state,
                    summary=summary,
                    duration_ms=dur,
                    has_transcript=True if item.get("agent_thread_id") else None,
                )
            ]

        # 9. CollabAgentToolCall -> subagent_update / agent_message
        if itype == "CollabAgentToolCall":
            return self._parse_collab_agent_item(
                item,
                sid=sid,
                ts=ts,
                rkey=rkey,
                duration_ms=envelope_duration_ms,
            )

        # 10. WebSearch item
        if itype == "WebSearch":
            return self._parse_web_search_call(item, sid=sid, ts=ts, rkey=rkey)

        return []

    def _parse_collab_agent_item(
        self,
        item: dict[str, Any],
        *,
        sid: str,
        ts: Any,
        rkey: str,
        duration_ms: int | None = None,
    ) -> list[dict[str, Any]]:
        item_id = str(item.get("id") or "")
        tool = str(item.get("tool") or "").strip().lower()
        status = str(item.get("status") or "").strip().lower()
        agents_states = item.get("agents_states") if isinstance(item.get("agents_states"), dict) else {}
        receiver_agents = item.get("receiver_agents") if isinstance(item.get("receiver_agents"), list) else []
        receiver_ids = item.get("receiver_thread_ids") if isinstance(item.get("receiver_thread_ids"), list) else []

        receiver_info: dict[str, dict[str, str]] = {}
        for ra in receiver_agents:
            if not isinstance(ra, dict):
                continue
            tid = str(ra.get("thread_id") or ra.get("agent_id") or ra.get("id") or "").strip()
            if not tid:
                continue
            receiver_info[tid] = {
                "nickname": str(ra.get("nickname") or ra.get("name") or "").strip(),
                "role": str(ra.get("role") or ra.get("agent_type") or "").strip(),
            }

        events: list[dict[str, Any]] = []

        # Outbound prompt/input message to subagent(s)
        if tool in ("send_input", "send_message"):
            if item_id and item_id in self._suppressed_tool_results:
                return []
            prompt = str(item.get("prompt") or item.get("message") or "").strip()
            if not prompt:
                return []
            target_id = str(receiver_ids[0]) if receiver_ids else next(iter(receiver_info), "")
            info = receiver_info.get(target_id, {})
            meta = self._subagent_by_id.get(target_id) if target_id else None
            target_label = info.get("nickname") or (meta.get("label") if meta else "") or target_id
            return [
                make_event(
                    "agent_message",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("codex", rkey, 0, "agent_message"),
                    ts=ts,
                    provider=self.provider,
                    sender_label="parent",
                    sender_kind="parent",
                    target=target_label or None,
                    direction="outbound",
                    summary=_one_line(prompt, 120),
                    text=prompt,
                )
            ]

        # Explicit agent status map (from wait / spawn / close / interaction)
        if agents_states:
            for idx, (tid, raw_st) in enumerate(agents_states.items()):
                agent_id = str(tid).strip()
                if not agent_id:
                    continue
                state, detail = _parse_codex_agent_status_value(
                    raw_st,
                    default=("stopped" if tool == "close_agent" else "working"),
                )
                info = receiver_info.get(agent_id, {})
                meta = self._register_subagent(
                    agent_id=agent_id,
                    label=info.get("nickname", ""),
                    agent_type=info.get("role", ""),
                    aliases=(info["nickname"],) if info.get("nickname") else (),
                )
                events.append(
                    make_event(
                        "subagent_update",
                        session_id=sid,
                        seq=self._next_seq(),
                        event_id=stable_event_id("codex", rkey, idx, "subagent_update"),
                        ts=ts,
                        provider=self.provider,
                        agent_id=meta["agent_id"],
                        tool_id=item_id or None,
                        label=meta["label"],
                        agent_type=meta.get("agent_type") or None,
                        model=meta.get("model") or None,
                        state=state,
                        summary=_one_line(detail, 160) if detail else None,
                        result=detail[:4000] if detail and state in ("completed", "failed") else None,
                        duration_ms=duration_ms if state in ("completed", "failed", "stopped") else None,
                        has_transcript=True,
                    )
                )
            return events

        # Fallback when receiver_thread_ids / receiver_agents exist without agents_states
        all_receivers = [str(x).strip() for x in receiver_ids if str(x).strip()]
        for tid in receiver_info:
            if tid not in all_receivers:
                all_receivers.append(tid)

        if all_receivers and tool in ("spawn_agent", "close_agent"):
            if item_id and (item_id in self._subagents or item_id in self._suppressed_tool_results):
                return []
            default_state = "stopped" if tool == "close_agent" else (
                "failed" if status in ("failed", "error") else "working"
            )
            prompt = str(item.get("prompt") or "").strip()
            for idx, tid in enumerate(all_receivers):
                info = receiver_info.get(tid, {})
                meta = self._register_subagent(
                    agent_id=tid,
                    label=info.get("nickname", ""),
                    agent_type=info.get("role", ""),
                    description=prompt[:240] if prompt else "",
                    aliases=(info["nickname"],) if info.get("nickname") else (),
                )
                events.append(
                    make_event(
                        "subagent_update",
                        session_id=sid,
                        seq=self._next_seq(),
                        event_id=stable_event_id("codex", rkey, idx, "subagent_update"),
                        ts=ts,
                        provider=self.provider,
                        agent_id=meta["agent_id"],
                        tool_id=item_id or None,
                        label=meta["label"],
                        agent_type=meta.get("agent_type") or None,
                        model=meta.get("model") or None,
                        state=default_state,
                        description=meta.get("description") or None,
                        has_transcript=True,
                    )
                )
        return events

    def _parse_event_msg(
        self,
        payload: dict[str, Any],
        *,
        sid: str,
        ts: Any,
        rkey: str,
    ) -> list[dict[str, Any]]:
        etype = str(payload.get("type") or "")

        if etype in ("task_started", "turn_started"):
            self._reset_turn_dedup()
            return []

        if etype == "user_message":
            raw_text = str(payload.get("message") or payload.get("text") or "")
            text = _clean_codex_user_text(raw_text)
            media = _extract_codex_media(
                payload.get("content"),
                images=payload.get("images"),
                local_images=payload.get("local_images"),
            )
            if not text and not media:
                return []
            if not self._should_emit_user(text, "em", has_media=bool(media)):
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
                    media=media or None,
                )
            ]

        if etype == "agent_message":
            text = str(payload.get("message") or payload.get("text") or "").strip()
            if not text or not self._should_emit_assistant(text, "em"):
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
            if not text or not self._should_emit_reasoning(text, "em"):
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
            last_usage = info.get("last_token_usage") if isinstance(info.get("last_token_usage"), dict) else None
            usage = (
                last_usage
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
            # In OpenAI/Codex format, input_tokens already includes cached_input_tokens
            # (or total_tokens = input_tokens + output_tokens).
            ctx_tokens = int(usage.get("total_tokens") or 0) or (in_tok + out_tok)
            raw_win = (
                info.get("model_context_window")
                or info.get("modelContextWindow")
                or payload.get("model_context_window")
            )
            ctx_window = int(raw_win) if isinstance(raw_win, (int, float)) and raw_win > 0 else 400_000
            ctx_pct = max(0, min(100, round(ctx_tokens * 100 / ctx_window))) if ctx_tokens > 0 else None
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
                    context_tokens=ctx_tokens,
                    context_window=ctx_window,
                    context_pct=ctx_pct,
                    model=self._model or None,
                )
            ]

        if etype == "plan_update":
            tasks = _normalize_codex_plan(payload.get("plan") or payload.get("steps"))
            explanation = str(payload.get("explanation") or "").strip() or None
            if not tasks and not explanation:
                return []
            return [
                make_event(
                    "task_list",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("codex", rkey, 0, "task_list"),
                    ts=ts,
                    provider=self.provider,
                    tasks=tasks,
                    explanation=explanation,
                )
            ]

        if etype == "patch_apply_end":
            call_id = str(payload.get("call_id") or "")
            if call_id and call_id in self._emitted_patch_calls:
                return []
            changes = _parse_patch_changes(payload.get("changes"))
            if changes:
                if call_id:
                    self._emitted_patch_calls.add(call_id)
                return self._emit_file_changes(
                    changes, sid=sid, ts=ts, rkey=rkey, tool_id=call_id
                )
            return []

        if etype == "mcp_tool_call_begin":
            return self._parse_mcp_tool_call_begin(payload, sid=sid, ts=ts, rkey=rkey)

        if etype == "mcp_tool_call_end":
            return self._parse_mcp_tool_call_end(payload, sid=sid, ts=ts, rkey=rkey)

        if etype == "web_search_end":
            call_id = str(payload.get("call_id") or payload.get("id") or "")
            if call_id and call_id in self._completed_tool_results:
                return []
            web_results = _extract_web_results(payload)
            output = _extract_codex_text(payload.get("output") or payload.get("query") or "")
            if not output and web_results:
                output = "\n".join(f"- {r['title']} ({r['url']})" for r in web_results[:10])
            if call_id:
                self._completed_tool_results.add(call_id)
            return [
                make_event(
                    "tool_result",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("codex", rkey, 0, "tool_result"),
                    ts=ts,
                    provider=self.provider,
                    tool_id=call_id,
                    name="web_search",
                    output=output,
                    is_error=bool(payload.get("is_error")),
                    web_results=web_results or None,
                )
            ]

        if etype == "item_completed":
            return self._parse_item_completed(payload, sid=sid, ts=ts, rkey=rkey)

        if etype == "context_compacted":
            self._reset_turn_dedup()
            return self._emit_compaction_notice(payload, sid=sid, ts=ts, rkey=rkey)

        if etype in ("task_complete", "turn_complete"):
            self._reset_turn_dedup()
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

        if etype == "turn_aborted":
            self._reset_turn_dedup()
            reason = str(
                payload.get("reason")
                or payload.get("message")
                or ""
            ).strip() or None
            return [
                make_event(
                    "notice",
                    session_id=sid,
                    seq=self._next_seq(),
                    event_id=stable_event_id("codex", rkey, 0, "notice"),
                    ts=ts,
                    provider=self.provider,
                    kind="interrupted",
                    label="对话已中断",
                    detail=reason,
                    can_continue=True,
                    tone="warn",
                )
            ]

        if etype in ("error", "stream_error"):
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
