"""Pure-stdlib structured runtime for Claude Code ``stream-json`` mode.

Drives::

    claude -p --verbose --input-format stream-json --output-format stream-json \
        [--resume <sid>] [--fork-session] [--permission-mode <mode>]

and translates newline-delimited stdout frames into Kore ``ChatEvent`` v1 dicts.
"""
from __future__ import annotations

import collections
import json
import os
import signal
import subprocess
import threading
from typing import Any, Callable

from ..events import make_event
from ..providers.claude import (
    _make_unified_diff,
    _one_line,
    _tool_summary,
)


class ClaudeStreamError(RuntimeError):
    """Raised on Claude stream-json transport or lifecycle errors."""


_FILE_WRITE_TOOLS = frozenset({"write", "edit", "multiedit", "notebookedit", "create", "str_replace_editor"})


def _extract_tool_result_text(content: Any) -> Any:
    """Convert Claude tool_result content (string or content-block list) into readable output."""
    if content is None:
        return ""
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        text_parts: list[str] = []
        for item in content:
            if isinstance(item, str):
                text_parts.append(item)
            elif isinstance(item, dict):
                if isinstance(item.get("text"), str):
                    text_parts.append(item["text"])
                elif item.get("type") == "image":
                    text_parts.append("[image]")
                else:
                    text_parts.append(json.dumps(item, ensure_ascii=False))
        return "\n".join(text_parts)
    return content


def _usage_fields(usage: dict[str, Any], cost_usd: Any = None) -> dict[str, Any]:
    """Normalize Claude token usage fields into ChatEvent usage kwargs."""
    inp = usage.get("input_tokens")
    out = usage.get("output_tokens")
    cache_read = usage.get("cache_read_input_tokens")
    cache_create = usage.get("cache_creation_input_tokens")
    total: int | None = None
    if isinstance(inp, int) and isinstance(out, int):
        total = inp + out + (cache_read if isinstance(cache_read, int) else 0) + (
            cache_create if isinstance(cache_create, int) else 0
        )
    fields: dict[str, Any] = {
        "input_tokens": inp,
        "output_tokens": out,
        "cache_read_tokens": cache_read,
        "cache_creation_tokens": cache_create,
        "total_tokens": total,
        "cost_usd": cost_usd,
        "usage": dict(usage) if usage else None,
    }
    return fields


def translate_claude_message(
    msg: dict[str, Any],
    *,
    provider: str = "claude",
    session_id: str = "",
    seq_fn: Callable[[], int] | None = None,
) -> list[dict[str, Any]]:
    """Translate a single Claude Code stream-json frame into ChatEvent v1 dicts."""
    if not isinstance(msg, dict):
        return []

    msg_type = str(msg.get("type") or "")
    sid = session_id or str(msg.get("session_id") or "")

    def _seq() -> int:
        return seq_fn() if seq_fn is not None else 0

    events: list[dict[str, Any]] = []

    if msg_type == "system":
        subtype = str(msg.get("subtype") or "system")
        if subtype in ("hook_started", "hook_response"):
            return events
        if subtype == "api_retry":
            attempt = msg.get("attempt", "?")
            max_retries = msg.get("max_retries", "?")
            error_status = msg.get("error_status")
            if error_status is None or error_status == "":
                error_status = msg.get("error") or ""
            detail = (
                f"API 重试 {attempt}/{max_retries} ({error_status})"
                if error_status != ""
                else f"API 重试 {attempt}/{max_retries}"
            )
            events.append(
                make_event(
                    "status",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    state="busy",
                    detail=detail,
                )
            )
            return events
        state = "ready" if subtype == "init" else subtype
        events.append(
            make_event(
                "status",
                session_id=sid,
                seq=_seq(),
                provider=provider,
                state=state,
                detail=subtype,
                model=msg.get("model"),
                tools=msg.get("tools") if isinstance(msg.get("tools"), list) else None,
                permission_mode=msg.get("permissionMode"),
                provider_session_id=msg.get("session_id"),
            )
        )
        return events

    if msg_type == "stream_event":
        inner = msg.get("event") if isinstance(msg.get("event"), dict) else msg
        inner_type = str(inner.get("type") or "")
        if inner_type == "content_block_delta":
            delta = inner.get("delta") if isinstance(inner.get("delta"), dict) else {}
            delta_type = str(delta.get("type") or "")
            if delta_type == "text_delta":
                events.append(
                    make_event(
                        "assistant_delta",
                        session_id=sid,
                        seq=_seq(),
                        provider=provider,
                        text=str(delta.get("text") or ""),
                        delta=True,
                        index=inner.get("index"),
                    )
                )
            elif delta_type == "thinking_delta":
                events.append(
                    make_event(
                        "thinking",
                        session_id=sid,
                        seq=_seq(),
                        provider=provider,
                        text=str(delta.get("thinking") or delta.get("text") or ""),
                        delta=True,
                        index=inner.get("index"),
                    )
                )
        elif inner_type == "content_block_start":
            block = inner.get("content_block") if isinstance(inner.get("content_block"), dict) else {}
            if block.get("type") == "tool_use":
                tool_call_id = str(block.get("id") or "")
                tool_name = str(block.get("name") or "tool")
                tool_input = block.get("input")
                summary = _tool_summary(tool_name, tool_input) if isinstance(tool_input, dict) else ""
                events.append(
                    make_event(
                        "tool_start",
                        session_id=sid,
                        seq=_seq(),
                        provider=provider,
                        tool_id=tool_call_id,
                        tool_call_id=tool_call_id,
                        name=tool_name,
                        tool=tool_name,
                        summary=summary or None,
                        input=tool_input,
                        status="running",
                    )
                )
        return events

    if msg_type == "assistant":
        message = msg.get("message") if isinstance(msg.get("message"), dict) else {}
        message_id = str(message.get("id") or msg.get("uuid") or "")
        content = message.get("content")
        if isinstance(content, str) and content:
            events.append(
                make_event(
                    "assistant_message",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    text=content,
                    message_id=message_id or None,
                )
            )
        elif isinstance(content, list):
            for block in content:
                if not isinstance(block, dict):
                    continue
                btype = str(block.get("type") or "")
                if btype == "thinking":
                    text = str(block.get("thinking") or block.get("text") or "")
                    if text:
                        events.append(
                            make_event(
                                "thinking",
                                session_id=sid,
                                seq=_seq(),
                                provider=provider,
                                text=text,
                                delta=False,
                            )
                        )
                elif btype == "text":
                    text = str(block.get("text") or "")
                    if text:
                        events.append(
                            make_event(
                                "assistant_message",
                                session_id=sid,
                                seq=_seq(),
                                provider=provider,
                                text=text,
                                message_id=message_id or None,
                            )
                        )
                elif btype == "tool_use":
                    tool_call_id = str(block.get("id") or "")
                    tool_name = str(block.get("name") or "tool")
                    tool_input = block.get("input")
                    summary = _tool_summary(tool_name, tool_input) if isinstance(tool_input, dict) else ""
                    events.append(
                        make_event(
                            "tool_start",
                            session_id=sid,
                            seq=_seq(),
                            provider=provider,
                            tool_id=tool_call_id,
                            tool_call_id=tool_call_id,
                            name=tool_name,
                            tool=tool_name,
                            summary=summary or None,
                            input=tool_input,
                            status="running",
                        )
                    )
                    if tool_name.lower() in _FILE_WRITE_TOOLS and isinstance(tool_input, dict):
                        file_path = tool_input.get("file_path") or tool_input.get("path") or tool_input.get("notebook_path")
                        if file_path:
                            fpath = str(file_path)
                            action = "write" if tool_name.lower() in ("write", "create") else "edit"
                            fc_kind = "create" if action == "write" else "edit"
                            diff_str = ""
                            if tool_name.lower() == "edit" or (
                                "old_string" in tool_input or "new_string" in tool_input
                            ):
                                diff_str = _make_unified_diff(
                                    fpath,
                                    str(tool_input.get("old_string") or ""),
                                    str(tool_input.get("new_string") or ""),
                                )
                            elif tool_name.lower() == "multiedit" and isinstance(tool_input.get("edits"), list):
                                parts = [
                                    _make_unified_diff(
                                        fpath,
                                        str(ed.get("old_string") or ""),
                                        str(ed.get("new_string") or ""),
                                    )
                                    for ed in tool_input["edits"]
                                    if isinstance(ed, dict)
                                ]
                                diff_str = "\n".join(p for p in parts if p)
                            events.append(
                                make_event(
                                    "file_change",
                                    session_id=sid,
                                    seq=_seq(),
                                    provider=provider,
                                    path=fpath,
                                    tool=tool_name,
                                    tool_id=tool_call_id,
                                    tool_call_id=tool_call_id,
                                    kind=fc_kind,
                                    diff=diff_str,
                                    action=action,
                                )
                            )
        usage = message.get("usage")
        if isinstance(usage, dict) and usage:
            events.append(
                make_event(
                    "usage",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    **_usage_fields(usage),
                )
            )
        return events

    if msg_type == "user":
        message = msg.get("message") if isinstance(msg.get("message"), dict) else {}
        content = message.get("content")
        if isinstance(content, list):
            for block in content:
                if isinstance(block, dict) and block.get("type") == "tool_result":
                    tool_use_id = str(block.get("tool_use_id") or "")
                    events.append(
                        make_event(
                            "tool_result",
                            session_id=sid,
                            seq=_seq(),
                            provider=provider,
                            tool_id=tool_use_id,
                            tool_call_id=tool_use_id,
                            output=_extract_tool_result_text(block.get("content")),
                            is_error=bool(block.get("is_error", False)),
                            status="failed" if block.get("is_error") else "completed",
                        )
                    )
        return events

    if msg_type == "result":
        usage = msg.get("usage") if isinstance(msg.get("usage"), dict) else {}
        cost_usd = msg.get("total_cost_usd", msg.get("cost_usd"))
        if usage or cost_usd is not None:
            events.append(
                make_event(
                    "usage",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    **_usage_fields(usage, cost_usd=cost_usd),
                )
            )
        is_error = bool(msg.get("is_error", False))
        if is_error:
            events.append(
                make_event(
                    "error",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    message=str(msg.get("result") or msg.get("error") or msg.get("subtype") or "turn failed"),
                    subtype=msg.get("subtype"),
                    is_error=True,
                )
            )
        else:
            events.append(
                make_event(
                    "turn_end",
                    session_id=sid,
                    seq=_seq(),
                    provider=provider,
                    stop_reason=str(msg.get("subtype") or "success"),
                    result=msg.get("result"),
                    duration_ms=msg.get("duration_ms"),
                    num_turns=msg.get("num_turns"),
                    cost_usd=cost_usd,
                )
            )
        return events

    if msg_type == "control_request":
        request_id = str(msg.get("request_id") or "")
        req = msg.get("request") if isinstance(msg.get("request"), dict) else {}
        tool_name = str(req.get("tool_name") or req.get("tool") or req.get("subtype") or "tool")
        tool_input = req.get("input") if "input" in req else req.get("tool_input")
        description = ""
        if isinstance(tool_input, dict):
            description = _tool_summary(tool_name, tool_input)
            if not description and tool_input:
                try:
                    description = _one_line(json.dumps(tool_input, ensure_ascii=False), 240)
                except (TypeError, ValueError):
                    description = ""
        elif isinstance(tool_input, str) and tool_input.strip():
            description = _one_line(tool_input, 240)
        if not description:
            description = _one_line(str(req.get("description") or req.get("subtype") or tool_name), 240)
        options = [
            {"id": "allow", "label": "Allow", "optionId": "allow", "name": "Allow", "kind": "allow_once"},
            {"id": "deny", "label": "Deny", "optionId": "deny", "name": "Deny", "kind": "reject_once"},
        ]
        events.append(
            make_event(
                "permission_request",
                session_id=sid,
                seq=_seq(),
                provider=provider,
                request_id=request_id,
                tool_name=tool_name,
                tool=tool_name,
                description=description,
                input=tool_input,
                subtype=req.get("subtype"),
                options=options,
            )
        )
        return events

    return events


class ClaudeStreamSession:
    """Structured runtime driving Claude Code via stdin/stdout ``stream-json``."""

    def __init__(
        self,
        cwd: str,
        *,
        binary: str = "claude",
        command: list[str] | None = None,
        resume_id: str = "",
        fork_session: bool = False,
        permission_mode: str = "",
        include_partial_messages: bool = True,
        env: dict[str, str] | None = None,
        provider: str = "claude",
        on_event: Callable[[dict[str, Any]], None] | None = None,
        on_stderr: Callable[[str], None] | None = None,
    ) -> None:
        self.cwd = cwd
        self.binary = binary
        self.resume_id = resume_id
        self.fork_session = fork_session
        self.permission_mode = permission_mode
        self.include_partial_messages = include_partial_messages
        self.env = dict(env) if env is not None else None
        self.provider = provider
        self._on_event = on_event
        self._on_stderr = on_stderr

        if command is not None:
            self.command = list(command)
        else:
            cmd = [
                binary,
                "-p",
                "--verbose",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
            ]
            if include_partial_messages:
                cmd.append("--include-partial-messages")
            if resume_id:
                cmd.extend(["--resume", resume_id])
                if fork_session:
                    cmd.append("--fork-session")
            if permission_mode:
                cmd.extend(["--permission-mode", permission_mode])
            self.command = cmd

        self._proc: subprocess.Popen[str] | None = None
        self._write_lock = threading.Lock()
        self._state_lock = threading.Lock()
        self._seq = 0
        self._closed = False
        self._busy = False
        self._turn_done = threading.Event()
        self._turn_done.set()
        self._last_result: dict[str, Any] | None = None

        self.provider_session_id: str = resume_id or ""
        self.model: str = ""
        self.tools: list[str] = []
        self._pending_permissions: dict[str, dict[str, Any]] = {}
        self._stderr_lines: collections.deque[str] = collections.deque(maxlen=200)

        self._stdout_thread: threading.Thread | None = None
        self._stderr_thread: threading.Thread | None = None

    @property
    def alive(self) -> bool:
        proc = self._proc
        return proc is not None and proc.poll() is None and not self._closed

    @property
    def busy(self) -> bool:
        return self._busy

    @property
    def pid(self) -> int | None:
        return self._proc.pid if self._proc is not None else None

    @property
    def capabilities(self) -> dict[str, Any]:
        return {
            "streaming": True,
            "resume": True,
            "fork": True,
            "permissions": True,
            "model": self.model,
            "tools": list(self.tools),
        }

    @property
    def stderr_tail(self) -> list[str]:
        return list(self._stderr_lines)

    def _next_seq(self) -> int:
        with self._state_lock:
            self._seq += 1
            return self._seq

    def _emit_event(self, ev: dict[str, Any]) -> None:
        cb = self._on_event
        if cb is not None:
            try:
                cb(ev)
            except Exception:
                pass

    def start(self) -> "ClaudeStreamSession":
        """Spawn the Claude Code stream-json child process and start reader threads."""
        with self._state_lock:
            if self._proc is not None:
                return self
            if self._closed:
                raise ClaudeStreamError("cannot start a closed ClaudeStreamSession")
            proc_env = os.environ.copy()
            for _k in ("TMUX", "TMUX_PANE", "KORE_SESSION"):
                proc_env.pop(_k, None)
            if not proc_env.get("http_proxy") and proc_env.get("KORE_ORIG_HTTP_PROXY"):
                proc_env["http_proxy"] = proc_env["KORE_ORIG_HTTP_PROXY"]
                proc_env["HTTP_PROXY"] = proc_env["KORE_ORIG_HTTP_PROXY"]
            if not proc_env.get("https_proxy") and proc_env.get("KORE_ORIG_HTTPS_PROXY"):
                proc_env["https_proxy"] = proc_env["KORE_ORIG_HTTPS_PROXY"]
                proc_env["HTTPS_PROXY"] = proc_env["KORE_ORIG_HTTPS_PROXY"]
            if self.env:
                proc_env.update(self.env)
            self._proc = subprocess.Popen(
                self.command,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                cwd=self.cwd,
                env=proc_env,
                text=True,
                encoding="utf-8",
                errors="replace",
                bufsize=1,
                start_new_session=True,
            )
            self._stdout_thread = threading.Thread(
                target=self._stdout_loop,
                name=f"claude-stdout-{self._proc.pid}",
                daemon=True,
            )
            self._stderr_thread = threading.Thread(
                target=self._stderr_loop,
                name=f"claude-stderr-{self._proc.pid}",
                daemon=True,
            )
            self._stdout_thread.start()
            self._stderr_thread.start()
        return self

    def _write_json(self, payload: dict[str, Any]) -> None:
        proc = self._proc
        if proc is None or proc.stdin is None or self._closed:
            raise ClaudeStreamError("Claude stream transport is not open")
        line = json.dumps(payload, separators=(",", ":"), ensure_ascii=False) + "\n"
        with self._write_lock:
            try:
                proc.stdin.write(line)
                proc.stdin.flush()
            except (BrokenPipeError, OSError, ValueError) as exc:
                raise ClaudeStreamError(f"failed writing to Claude stdin: {exc}") from exc

    def send_prompt(
        self,
        text: str,
        *,
        attachments: list[dict[str, Any]] | None = None,
        wait: bool = False,
        timeout: float = 600.0,
    ) -> dict[str, Any]:
        """Write a user turn frame to stdin (optionally waiting for the ``result`` frame)."""
        if self._proc is None:
            self.start()
        if not self.alive:
            raise ClaudeStreamError("Claude process is not running")

        content: Any
        if attachments:
            blocks: list[dict[str, Any]] = []
            if text:
                blocks.append({"type": "text", "text": text})
            for att in attachments:
                if isinstance(att, dict):
                    blocks.append(dict(att))
            content = blocks
        else:
            content = text

        with self._state_lock:
            self._busy = True
            self._last_result = None
            self._turn_done.clear()

        self._write_json(
            {
                "type": "user",
                "message": {"role": "user", "content": content},
            }
        )

        if not wait:
            return {"ok": True, "busy": True}

        finished = self._turn_done.wait(timeout=timeout)
        if not finished:
            raise ClaudeStreamError(f"Claude turn timed out after {timeout}s")
        return dict(self._last_result or {"ok": True})

    def wait_turn(self, timeout: float = 60.0) -> bool:
        """Wait until the current turn finishes (or returns True immediately if idle)."""
        return self._turn_done.wait(timeout=timeout)

    def pending_permissions(self) -> list[dict[str, Any]]:
        with self._state_lock:
            return [dict(v) for v in self._pending_permissions.values()]

    def respond_permission(
        self,
        request_id: str,
        decision: str = "",
        *,
        option_id: str = "",
        message: str = "",
    ) -> bool:
        """Send a ``control_response`` answering a pending ``control_request``."""
        with self._state_lock:
            pending = self._pending_permissions.pop(request_id, None)
        if pending is None:
            return False

        choice = (option_id or decision or "").strip().lower()
        allow = choice in ("allow", "approve", "approved", "allow_once", "allow_always", "yes", "ok")
        if allow:
            inner_resp: dict[str, Any] = {
                "behavior": "allow",
                "updatedInput": pending.get("input") if isinstance(pending.get("input"), dict) else {},
            }
        else:
            inner_resp = {
                "behavior": "deny",
                "message": message or "Denied by user",
            }

        self._write_json(
            {
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": request_id,
                    "response": inner_resp,
                },
            }
        )
        return True

    def cancel(self) -> bool:
        """Interrupt the current turn via ``SIGINT`` and emit ``status('idle', 'cancelled')``."""
        proc = self._proc
        sent = False
        if proc is not None and proc.poll() is None:
            try:
                proc.send_signal(signal.SIGINT)
                sent = True
            except (ProcessLookupError, OSError):
                pass
        with self._state_lock:
            self._busy = False
            self._pending_permissions.clear()
            self._turn_done.set()
        self._emit_event(
            make_event(
                "status",
                session_id=self.provider_session_id,
                seq=self._next_seq(),
                provider=self.provider,
                state="idle",
                detail="cancelled",
            )
        )
        return sent

    def _stderr_loop(self) -> None:
        proc = self._proc
        if proc is None or proc.stderr is None:
            return
        try:
            for raw in proc.stderr:
                line = raw.rstrip("\r\n")
                self._stderr_lines.append(line)
                if self._on_stderr is not None:
                    try:
                        self._on_stderr(line)
                    except Exception:
                        pass
        except Exception:
            pass

    def _stdout_loop(self) -> None:
        proc = self._proc
        if proc is None or proc.stdout is None:
            return
        try:
            for raw in proc.stdout:
                line = raw.strip()
                if not line:
                    continue
                try:
                    msg = json.loads(line)
                except json.JSONDecodeError:
                    self._stderr_lines.append(f"[non-json stdout] {line[:200]}")
                    continue
                if not isinstance(msg, dict):
                    continue
                self._handle_frame(msg)
        except Exception:
            pass
        finally:
            with self._state_lock:
                self._busy = False
                self._pending_permissions.clear()
                self._turn_done.set()

    def _handle_frame(self, msg: dict[str, Any]) -> None:
        msg_type = str(msg.get("type") or "")
        if isinstance(msg.get("session_id"), str) and msg["session_id"]:
            self.provider_session_id = msg["session_id"]

        if msg_type == "system" and msg.get("subtype") == "init":
            if isinstance(msg.get("model"), str):
                self.model = msg["model"]
            if isinstance(msg.get("tools"), list):
                self.tools = [str(t) for t in msg["tools"]]

        if msg_type == "control_request":
            req_id = str(msg.get("request_id") or "")
            req = msg.get("request") if isinstance(msg.get("request"), dict) else {}
            if req_id:
                with self._state_lock:
                    self._pending_permissions[req_id] = {
                        "request_id": req_id,
                        "tool": str(req.get("tool_name") or req.get("tool") or ""),
                        "input": req.get("input") if "input" in req else req.get("tool_input"),
                        "subtype": req.get("subtype"),
                    }

        events = translate_claude_message(
            msg,
            provider=self.provider,
            session_id=self.provider_session_id,
            seq_fn=self._next_seq,
        )
        for ev in events:
            self._emit_event(ev)

        if msg_type == "result":
            with self._state_lock:
                self._busy = False
                self._last_result = dict(msg)
                self._turn_done.set()

    def close(self) -> None:
        """Terminate the Claude child process cleanly."""
        with self._state_lock:
            if self._closed:
                return
            self._closed = True
            proc = self._proc
            self._busy = False
            self._pending_permissions.clear()
            self._turn_done.set()

        if proc is None:
            return

        try:
            if proc.stdin is not None:
                proc.stdin.close()
        except Exception:
            pass

        if proc.poll() is None:
            try:
                pgid = os.getpgid(proc.pid)
                os.killpg(pgid, signal.SIGTERM)
            except (ProcessLookupError, PermissionError, OSError):
                try:
                    proc.terminate()
                except Exception:
                    pass
            try:
                proc.wait(timeout=2.0)
            except subprocess.TimeoutExpired:
                try:
                    pgid = os.getpgid(proc.pid)
                    os.killpg(pgid, signal.SIGKILL)
                except (ProcessLookupError, PermissionError, OSError):
                    try:
                        proc.kill()
                    except Exception:
                        pass
                try:
                    proc.wait(timeout=2.0)
                except subprocess.TimeoutExpired:
                    pass

        for stream in (proc.stdout, proc.stderr):
            try:
                if stream is not None:
                    stream.close()
            except Exception:
                pass
