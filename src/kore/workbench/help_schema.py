"""Self-describing Kore API catalog (`/api/help`) and LLM reference (`/llms.txt`).

Pure Python standard library. Provides machine-readable endpoint & WebSocket frame
schemas for `kore api [list|describe|call]` and coding agents (Claude Code, Codex,
OpenCode, Pi, Antigravity).
"""
from __future__ import annotations

from typing import Any

from kore.contracts.schema import (
    API_REVISION,
    BINARY_FRAME_TYPES,
    BINARY_WIRE_VERSION,
    CONTROL_FRAME_TYPES,
    PROTOCOL_VERSION,
    SUPPORTED_PROTOCOL_VERSIONS,
)

ENDPOINT_SPECS: tuple[dict[str, Any], ...] = (
    {
        "method": "GET",
        "path": "/api/health",
        "auth": "open",
        "summary": "Server liveness probe.",
        "params": {},
        "returns": {"ok": "boolean"},
    },
    {
        "method": "GET",
        "path": "/api/help",
        "auth": "wb_read",
        "summary": "Machine-readable self-describing REST & WebSocket API catalog.",
        "params": {"endpoint": "optional path/name filter"},
        "returns": {
            "ok": "boolean",
            "protocol_version": "int",
            "api_revision": "int",
            "endpoints": "EndpointSpec[]",
            "ws_frames": "WsFrameSpec[]",
            "binary_frames": "BinaryFrameSpec[]",
        },
    },
    {
        "method": "GET",
        "path": "/llms.txt",
        "auth": "open",
        "summary": "Plain-text LLM-optimized Kore usage, CLI, and API guide.",
        "params": {},
        "returns": "text/plain; charset=utf-8",
    },
    {
        "method": "GET",
        "path": "/ws",
        "auth": "wb_read",
        "summary": "Multiplexed control + binary terminal data WebSocket (PROTOCOL_VERSION=3, v2 backward-compatible).",
        "params": {
            "token": "WB_TOKEN (or Authorization: Bearer)",
            "proto": "optional protocol version (2 or 3)",
            "reconnect_token": "optional 60s reconnect token from previous hello/welcome",
        },
        "returns": "101 Switching Protocols (RFC 6455)",
    },
    {
        "method": "GET",
        "path": "/ws/agent",
        "auth": "agent_bearer",
        "summary": "Outbound reverse-connected client agent WebSocket (Authorization: Bearer KORE_AGENT_TOKEN).",
        "params": {},
        "returns": "101 Switching Protocols (RFC 6455)",
    },
    {
        "method": "GET",
        "path": "/api/state",
        "auth": "wb_read",
        "summary": "Combined policy, roster, streams, prefix, version, and labels snapshot.",
        "params": {"scan": "registry|cluster", "force": "0|1"},
        "returns": {"ok": "boolean", "policy": "object", "roster": "object", "streams": "object"},
    },
    {
        "method": "GET",
        "path": "/api/kore/roster",
        "auth": "wb_read",
        "summary": "List Kore nodes and managed sessions.",
        "params": {"scan": "registry|cluster", "force": "0|1"},
        "returns": {"ok": "boolean", "nodes": "array", "sessions": "array", "labels": "object"},
    },
    {
        "method": "GET",
        "path": "/api/kore/capabilities",
        "auth": "wb_read",
        "summary": "Provider capabilities manifest and agent profiles.",
        "params": {},
        "returns": {"ok": "boolean", "protocol_version": "int", "providers": "object", "profiles": "array"},
    },
    {
        "method": "GET",
        "path": "/api/kore/read",
        "auth": "wb_read",
        "summary": "Capture terminal viewport and scrollback for one session.",
        "params": {
            "node_ip": "target node IP",
            "name": "session name",
            "lines": "1..5000 (default 120)",
            "ansi": "0|1",
            "screen": "0|1",
            "window": "optional window index",
            "pane": "optional pane index",
        },
        "returns": {"ok": "boolean", "output": "string", "cols": "int", "rows": "int", "state": "string"},
    },
    {
        "method": "GET",
        "path": "/api/kore/status",
        "auth": "wb_read",
        "summary": "Query liveness, backend, and exit status for one session.",
        "params": {"node_ip": "target node IP", "name": "session name"},
        "returns": {"ok": "boolean", "tmux": "boolean", "state": "string", "exit_code": "int|null"},
    },
    {
        "method": "POST",
        "path": "/api/kore/start",
        "auth": "wb_bearer",
        "summary": "Start a new Kore session (tmux, native-pty, or structured).",
        "params": {
            "node_ip": "target node IP",
            "name": "session name",
            "confirm": "start:<node_ip>:<full_name>",
            "cwd": "working directory",
            "provider": "claude|codex|agy|acp|shell",
            "runtime": "tmux|native-pty|structured",
            "command": "optional initial command",
        },
        "returns": {"ok": "boolean", "id": "job_id", "state": "queued"},
    },
    {
        "method": "POST",
        "path": "/api/kore/stop",
        "auth": "wb_bearer",
        "summary": "Stop a running session.",
        "params": {"node_ip": "target node IP", "name": "session name", "confirm": "stop:<node_ip>:<full_name>"},
        "returns": {"ok": "boolean", "id": "job_id"},
    },
    {
        "method": "POST",
        "path": "/api/kore/send",
        "auth": "wb_bearer",
        "summary": "Send text message to a session.",
        "params": {
            "node_ip": "target node IP",
            "name": "session name",
            "confirm": "send:<node_ip>:<full_name>",
            "message": "text to send",
            "wait": "boolean",
        },
        "returns": {"ok": "boolean", "id": "job_id"},
    },
    {
        "method": "POST",
        "path": "/api/kore/input",
        "auth": "wb_bearer",
        "summary": "Synchronously send hex-encoded keystrokes (prefer WS term_input / TERM_INPUT for low latency).",
        "params": {
            "node_ip": "target node IP",
            "name": "session name",
            "confirm": "input:<node_ip>:<full_name>",
            "hex": "space-separated lowercase hex codepoints",
            "echo": "boolean (default true)",
            "submit": "optional boolean to append CR atomically",
            "client_seq": "optional monotonic client sequence for dedup",
        },
        "returns": {"ok": "boolean", "sent_bytes": "int"},
    },
    {
        "method": "POST",
        "path": "/api/kore/resize",
        "auth": "wb_bearer",
        "summary": "Resize terminal dimensions.",
        "params": {
            "node_ip": "target node IP",
            "name": "session name",
            "confirm": "resize:<node_ip>:<full_name>",
            "cols": "int",
            "rows": "int",
        },
        "returns": {"ok": "boolean", "cols": "int", "rows": "int"},
    },
    {
        "method": "GET",
        "path": "/api/kore/layout",
        "auth": "wb_read",
        "summary": "Fetch server-persisted workspace layout, theme, and keybindings.",
        "params": {"profile": "layout profile name (default 'default')"},
        "returns": {"ok": "boolean", "profile": "string", "revision": "int", "payload": "object"},
    },
    {
        "method": "POST",
        "path": "/api/kore/layout",
        "auth": "wb_bearer",
        "summary": "Save workspace layout/theme/keybindings and broadcast layout_sync to other connected devices.",
        "params": {
            "profile": "default",
            "revision": "optional client revision",
            "strict": "optional boolean for optimistic locking",
            "payload": "object",
            "client_id": "optional originating client_id",
        },
        "returns": {"ok": "boolean", "profile": "string", "revision": "int", "payload": "object"},
    },
    {
        "method": "POST",
        "path": "/api/kore/upload",
        "auth": "wb_bearer",
        "summary": "Streaming binary or JSON base64 atomic file upload to a session cwd (bypasses 128 KiB MAX_ARG_STRLEN).",
        "params": {
            "node_ip": "target node IP (header X-Kore-Node-Ip or JSON field)",
            "name": "session name (header X-Kore-Session or JSON field)",
            "filename": "target filename (sanitized against BiDi/ZWSP/path traversal)",
            "cwd": "target directory",
            "data_b64": "base64 body when Content-Type is application/json (or raw binary body)",
        },
        "returns": {"ok": "boolean", "remote_path": "string", "escaped_path": "string", "bytes": "int", "sha256": "string"},
    },
    {
        "method": "GET",
        "path": "/api/kore/ports",
        "auth": "wb_read",
        "summary": "Discover listening TCP dev-server ports on self or any remote node.",
        "params": {"node_ip": "optional target node IP (defaults to self)"},
        "returns": {"ok": "boolean", "node_ip": "string", "ports": "PortInfo[]"},
    },
    {
        "method": "GET",
        "path": "/api/kore/tunnels",
        "auth": "wb_read",
        "summary": "List active port tunnels across cluster.",
        "params": {},
        "returns": {"ok": "boolean", "tunnels": "TunnelSpec[]"},
    },
    {
        "method": "POST",
        "path": "/api/kore/tunnels",
        "auth": "wb_bearer",
        "summary": "Create or close a port tunnel block (-L or -R).",
        "params": {
            "action": "create|close",
            "node_ip": "target node IP",
            "direction": "L|R",
            "bind_port": "int (0 for auto)",
            "target_host": "127.0.0.1",
            "target_port": "int",
            "tunnel_id": "for action=close",
        },
        "returns": {"ok": "boolean", "tunnel": "TunnelSpec"},
    },
    {
        "method": "GET",
        "path": "/api/kore/undo-close",
        "auth": "wb_read",
        "summary": "List live PTYs currently held in the undo-close grace window.",
        "params": {},
        "returns": {"ok": "boolean", "entries": "UndoableEntry[]"},
    },
    {
        "method": "POST",
        "path": "/api/kore/undo-close",
        "auth": "wb_bearer",
        "summary": "Soft-close a session into the live grace hold buffer (0..600s) or restore a held session.",
        "params": {
            "action": "close|restore",
            "node_ip": "for close",
            "name": "for close",
            "undoable_for_secs": "0..600 (default 60)",
            "confirm": "undo-close:<node_ip>:<full_name> (required for action=close)",
            "undo_id": "for restore",
        },
        "returns": {"ok": "boolean", "entry": "UndoableEntry", "entries": "UndoableEntry[]"},
    },
    {
        "method": "GET",
        "path": "/api/kore/activity",
        "auth": "wb_read",
        "summary": "Cross-host priority-sorted activity feed merging OSC 7501, hooks, and projections.",
        "params": {"session_key": "optional filter", "include_idle": "0|1"},
        "returns": {"ok": "boolean", "records": "ActivityRecord[]"},
    },
    {
        "method": "POST",
        "path": "/api/kore/activity",
        "auth": "wb_bearer",
        "summary": "Ack, clear, mute, mark_unread, report, or run close_check on session activity.",
        "params": {
            "action": "ack|clear|mute|unmute|mark_unread|close_check|report",
            "session_key": "<node_ip>/<session>",
            "node_ip": "optional",
            "name": "optional",
            "id": "optional record id",
        },
        "returns": {"ok": "boolean"},
    },
    {
        "method": "POST",
        "path": "/api/kore/ui-prompt",
        "auth": "wb_bearer",
        "summary": "Broadcast a cross-client Human-in-the-Loop prompt (input/pick/confirm) and wait for first winner.",
        "params": {
            "mode": "input|pick|confirm",
            "title": "prompt title",
            "placeholder": "optional placeholder",
            "options": "[{value,label,desc?}]",
            "default_value": "optional default",
            "timeout_s": "1..600 (default 120)",
            "session_key": "optional session context",
        },
        "returns": {"ok": "boolean", "prompt_id": "string", "value": "any", "cancelled": "boolean", "winner_client_id": "string"},
    },
    {
        "method": "POST",
        "path": "/api/kore/open-url",
        "auth": "wb_bearer",
        "summary": "Invoked by BROWSER=kore-open to open URLs on user client with automatic OAuth localhost tunneling.",
        "params": {"url": "target URL", "node_ip": "origin node IP", "session": "origin session name"},
        "returns": {"ok": "boolean", "tunnel_id": "string", "open_url": "string", "local_port": "int"},
    },
    {
        "method": "GET",
        "path": "/api/kore/audio",
        "auth": "wb_read",
        "summary": "Query remote audio block state (AUDIO_PCM 0x08 over WS).",
        "params": {},
        "returns": {"ok": "boolean", "enabled": "boolean", "codec": "string", "frames_rx": "int", "bytes_rx": "int"},
    },
    {
        "method": "POST",
        "path": "/api/kore/audio",
        "auth": "wb_bearer",
        "summary": "Enable/disable or configure remote audio block codec.",
        "params": {"enabled": "boolean", "codec": "pcm16k_mono|pcm48k_stereo"},
        "returns": {"ok": "boolean", "enabled": "boolean", "codec": "string"},
    },
    {
        "method": "GET",
        "path": "/api/kore/events",
        "auth": "wb_read",
        "summary": "Read durable SQLite events for a session.",
        "params": {"node_ip": "node IP", "name": "session name", "after_seq": "int", "limit": "1..500"},
        "returns": {"ok": "boolean", "events": "array"},
    },
    {
        "method": "POST",
        "path": "/api/kore/host/pause",
        "auth": "wb_bearer",
        "summary": "Suspend or resume a remote worker node in HostRegistry (REX-26).",
        "params": {"action": "suspend|resume", "node_ip": "target node IP"},
        "returns": {"ok": "boolean", "action": "string", "node_ip": "string", "changed": "boolean"},
    },
    {
        "method": "POST",
        "path": "/api/kore/ssh-agent",
        "auth": "wb_bearer",
        "summary": "Query or live-rebind per-session virtual SSH_AUTH_SOCK (REX-29).",
        "params": {"node_ip": "optional target node IP", "session": "session name or key", "target_sock": "upstream socket path or null to unbind"},
        "returns": {"ok": "boolean", "session_key": "string", "virtual_sock": "string", "target_sock": "string|null"},
    },
    {
        "method": "GET",
        "path": "/api/kore/pty/format",
        "auth": "wb_read",
        "summary": "Format a native-pty EventRing slice as plain, ansi, html, or json (REX-04).",
        "params": {"node_ip": "node IP", "name": "session name", "fmt": "plain|ansi|html|json", "start_seq": "int", "end_seq": "int", "max_bytes": "int"},
        "returns": {"ok": "boolean", "text": "string", "blob_id": "string"},
    },
    {
        "method": "GET",
        "path": "/api/kore/pty/blob",
        "auth": "wb_read",
        "summary": "UTF-8 boundary-safe paginated reader for formatted PTY blobs (REX-04).",
        "params": {"node_ip": "node IP", "blob_id": "blob identifier", "offset": "int", "length": "int"},
        "returns": {"ok": "boolean", "data": "string", "eof": "boolean"},
    },
    {
        "method": "POST",
        "path": "/api/kore/command",
        "auth": "wb_bearer",
        "summary": "Idempotent Orchestrator CommandBus entrypoint.",
        "params": {"command_id": "idempotency key", "command_type": "CommandType", "node_ip": "IP", "name": "session", "payload": "object", "confirm": "command:<type>:<ip>:<name>"},
        "returns": {"ok": "boolean", "receipt": "CommandReceipt"},
    },
)

WS_CONTROL_FRAME_SPECS: tuple[dict[str, Any], ...] = (
    {"t": "hello", "dir": "S->C", "summary": "Immediate WS handshake carrying protocol_version, reconnect_token, client_id, apc_nonce, server_capabilities."},
    {"t": "client_hello", "dir": "C->S", "summary": "Optional v3 capability negotiation / 60s reconnect_token resume."},
    {"t": "welcome", "dir": "S->C", "summary": "Negotiation result with rotated reconnect_token and apc_nonce."},
    {"t": "ping", "dir": "C->S", "summary": "Decoupled app-level heartbeat probe."},
    {"t": "pong", "dir": "S->C", "summary": "App-level heartbeat reply with server_ts."},
    {"t": "session.bootstrap", "dir": "C->S", "summary": "1-RTT atomic subscribe-before-snapshot bootstrap + pre-issued data tickets."},
    {"t": "session.bootstrap_ok", "dir": "S->C", "summary": "Bootstrap snapshot with monotonic seq, roster, capabilities, activities, undoable, layout, tunnels, data_tickets."},
    {"t": "sub", "dir": "C->S", "summary": "Subscribe to terminal stream with optional sub_num, since_seq, binary=true."},
    {"t": "unsub", "dir": "C->S", "summary": "Unsubscribe terminal stream."},
    {"t": "term_input", "dir": "C->S", "summary": "Pipelined terminal input with client_seq dedup and atomic submit."},
    {"t": "term_input_ack", "dir": "S->C", "summary": "Acknowledgement for term_input / TERM_INPUT."},
    {"t": "own_block", "dir": "C->S", "summary": "Per-block size ownership queue action (take|request|disown)."},
    {"t": "own_block_update", "dir": "S->C", "summary": "Broadcast updated block size owner and queue."},
    {"t": "undo_close", "dir": "C->S", "summary": "Soft-close with grace window or restore held PTY."},
    {"t": "undo_close_update", "dir": "S->C", "summary": "Broadcast active undo-close grace entries."},
    {"t": "activity_update", "dir": "S->C", "summary": "Broadcast cross-host OSC 7501 / hook activity updates."},
    {"t": "ui_prompt", "dir": "S->C", "summary": "Broadcast cross-client interactive modal prompt."},
    {"t": "ui_prompt_reply", "dir": "C->S", "summary": "Submit user response to ui_prompt (first responder wins)."},
    {"t": "ui_prompt_resolved", "dir": "S->C", "summary": "Dismiss ui_prompt on all clients once winner responds or prompt times out."},
    {"t": "layout_sync", "dir": "C<->S", "summary": "Synchronize workspace layout, theme, and keybindings across devices."},
    {"t": "open_url", "dir": "S->C", "summary": "Notify client browser to open a remote/OAuth URL."},
)

BINARY_FRAME_SPECS: tuple[dict[str, Any], ...] = (
    {"ftype": 0x01, "name": "TERM_DATA", "dir": "S->C", "summary": "Raw UTF-8/VT terminal output bytes with monotonic EventRing seq."},
    {"ftype": 0x02, "name": "TERM_SNAPSHOT", "dir": "S->C", "summary": "Viewport-first TLV snapshot with optional zlib compression."},
    {"ftype": 0x03, "name": "TERM_INPUT", "dir": "C->S", "summary": "Raw UTF-8/VT input bytes with monotonic client_seq."},
    {"ftype": 0x04, "name": "TERM_RESUME_REQ", "dir": "C->S", "summary": "60s byte/seq resume request carrying last consumed since_seq."},
    {"ftype": 0x05, "name": "TERM_RESUME_ACK", "dir": "S->C", "summary": "Resume accepted; missing bytes follow without terminal reset."},
    {"ftype": 0x06, "name": "TERM_SEQ_GAP", "dir": "S->C", "summary": "Requested offset evicted; client resets and applies upcoming TERM_SNAPSHOT."},
    {"ftype": 0x07, "name": "TERM_APC_EVENT", "dir": "S->C", "summary": "64-bit nonce-authenticated in-band APC control event (resize/exit/theme/osc7501)."},
    {"ftype": 0x08, "name": "AUDIO_PCM", "dir": "C<->S", "summary": "Raw int16 LE PCM audio frame (pcm16k_mono or pcm48k_stereo)."},
)


def build_api_help_schema(
    *,
    version: str = "?",
    protocol_version: int = PROTOCOL_VERSION,
    endpoint_filter: str = "",
) -> dict[str, Any]:
    """Return the self-describing `/api/help` JSON schema document."""
    filt = (endpoint_filter or "").strip().lower()
    eps = [
        dict(spec)
        for spec in ENDPOINT_SPECS
        if not filt or filt in spec["path"].lower() or filt in spec["summary"].lower()
    ]
    return {
        "ok": True,
        "schema_version": "kore.help.v1",
        "protocol_version": int(protocol_version),
        "supported_protocol_versions": list(SUPPORTED_PROTOCOL_VERSIONS),
        "api_revision": API_REVISION,
        "binary_wire_version": BINARY_WIRE_VERSION,
        "version": str(version),
        "auth": {
            "browser_read": "Authorization: Bearer <WB_TOKEN> or ?token=<WB_TOKEN>",
            "browser_write": "Authorization: Bearer <WB_TOKEN> (header only)",
            "agent": "Authorization: Bearer <KORE_AGENT_TOKEN> (separate trust domain)",
        },
        "control_frame_types": list(CONTROL_FRAME_TYPES),
        "binary_frame_types": dict(BINARY_FRAME_TYPES),
        "endpoints": eps,
        "ws_frames": [dict(s) for s in WS_CONTROL_FRAME_SPECS],
        "binary_frames": [dict(s) for s in BINARY_FRAME_SPECS],
    }


def match_endpoint(query: str) -> list[dict[str, Any]]:
    q = (query or "").strip().lower()
    if not q:
        return [dict(s) for s in ENDPOINT_SPECS]
    exact = [dict(s) for s in ENDPOINT_SPECS if s["path"].lower() == q]
    if exact:
        return exact
    return [
        dict(s)
        for s in ENDPOINT_SPECS
        if q in s["path"].lower() or q in f"{s['method']} {s['path']}".lower() or q in s["summary"].lower()
    ]


def render_llms_txt(*, version: str = "?", protocol_version: int = PROTOCOL_VERSION) -> str:
    """Render concise plain-text Markdown reference served at `GET /llms.txt`."""
    lines = [
        f"# Kore Workbench & Multiplexer (v{version}, protocol v{protocol_version}, api_revision {API_REVISION})",
        "",
        "Kore is a zero-dependency Python stdlib terminal & AI-agent multiplexer with a single-file Web SPA,",
        "binary WebSocket v3 transport, multi-host orchestration, and native OSC 7501/7577 support.",
        "",
        "## Authentication (Two Separate Token Domains)",
        "- Browser / CLI API reads: `Authorization: Bearer <WB_TOKEN>` or `?token=<WB_TOKEN>`",
        "- Browser / CLI API writes: `Authorization: Bearer <WB_TOKEN>` (header only)",
        "- Client agent registration & `/ws/agent`: `Authorization: Bearer <KORE_AGENT_TOKEN>`",
        "",
        "## Environment Variables Injected Into Kore Terminals",
        "- `KORE_SERVER_URL` / `KORE_SERVER`: HTTP URL of the Kore server",
        "- `KORE_WB_TOKEN`: Workbench bearer token for CLI automation",
        "- `KORE_SESSION` / `KORE_BLOCK`: Immutable entity IDs for the current session/block",
        "- `BROWSER=kore-open`: Opens remote URLs on user browser with automatic OAuth localhost tunneling",
        "",
        "## JSON-First Agent CLI Primitives (`--json` supported on every subcommand)",
        "- `kore run [--node IP] [--cwd DIR] [--name NAME] -- <cmd...>` — start command in a session",
        "- `kore wait <session> [--timeout S]` — wait until exit and forward exit code verbatim",
        "- `kore capture <session> [--lines N] [--ansi]` — capture viewport + scrollback",
        "- `kore send <session> <text> [--submit]` — atomic paste + optional Enter",
        "- `kore events [--follow] [--after-seq N]` — stream NDJSON control & OSC 7501 events",
        "- `kore cp <src> <dst>` — atomic file copy (`local -> node:/path` or `node:/path -> local`)",
        "- `kore api list | describe <endpoint> | call <METHOD> <PATH> [JSON]` — self-describing API client",
        "- `kore skill setup [--agent claude|codex|opencode|pi|agy|all] [--session-naming]` — configure agent integrations",
        "- `kore node add ssh://<host> [--reverse] [--dry-run] [--tarball FILE]` — bootstrap remote node",
        "- `kore open <url>` — open URL on user client (OAuth auto-tunneling)",
        "",
        "## HTTP & WebSocket Endpoints",
    ]
    for ep in ENDPOINT_SPECS:
        lines.append(f"- `{ep['method']} {ep['path']}` ({ep['auth']}): {ep['summary']}")
    lines.extend([
        "",
        "## Binary WebSocket Framing (`GET /ws`, RFC 6455 Opcode 0x02)",
        "12-byte big-endian header `!BBHQ`: `[u8 ver=1][u8 ftype][u16 sub_id][u64 seq][payload]`",
    ])
    for bf in BINARY_FRAME_SPECS:
        lines.append(f"- `0x{bf['ftype']:02x}` `{bf['name']}` ({bf['dir']}): {bf['summary']}")
    lines.append("")
    lines.append("Fetch full JSON schema at `GET /api/help`.")
    return "\n".join(lines) + "\n"
