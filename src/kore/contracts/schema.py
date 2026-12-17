"""Single source of truth for Kore wire contracts, capabilities, commands, and projections.

Pure Python standard library. Both the Python server and the generated TypeScript
client contracts (`src/kore/workbench/web/src/lib/contracts.generated.ts`) are derived
from this module so wire drift is caught at test time (`tests/test_contracts.py`).
"""
from __future__ import annotations

from dataclasses import asdict, dataclass, field
from typing import Any

PROTOCOL_VERSION = 3
SUPPORTED_PROTOCOL_VERSIONS: tuple[int, ...] = (2, 3)
API_REVISION = 43
BINARY_WIRE_VERSION = 1

BINARY_FRAME_TYPES: dict[str, int] = {
    "TERM_DATA": 0x01,
    "TERM_SNAPSHOT": 0x02,
    "TERM_INPUT": 0x03,
    "TERM_RESUME_REQ": 0x04,
    "TERM_RESUME_ACK": 0x05,
    "TERM_SEQ_GAP": 0x06,
    "TERM_APC_EVENT": 0x07,
    "AUDIO_PCM": 0x08,
}

ACTIVITY_STATES: tuple[str, ...] = (
    "blocked",
    "error",
    "done",
    "working",
    "idle",
)

ACTIVITY_BLOCKED_KINDS: tuple[str, ...] = (
    "permission",
    "question",
    "auth",
)

ACTIVITY_PRIORITY_RANK: dict[str, int] = {
    "blocked": 100,
    "error": 80,
    "done": 60,
    "working": 40,
    "idle": 10,
}

UI_PROMPT_MODES: tuple[str, ...] = (
    "input",
    "pick",
    "confirm",
)

TUNNEL_STATES: tuple[str, ...] = (
    "active",
    "away",
    "orphaned",
    "stopped",
)

OWN_BLOCK_ACTIONS: tuple[str, ...] = (
    "take",
    "request",
    "disown",
)

RUNTIME_MODES: tuple[str, ...] = (
    "approval-required",
    "auto-accept-edits",
    "auto",
    "full-access",
)

INTERACTION_MODES: tuple[str, ...] = (
    "default",
    "plan",
)

PERMISSION_DECISIONS: tuple[str, ...] = (
    "accept",
    "acceptForSession",
    "acceptAlways",
    "decline",
    "cancel",
)

RESPONSE_CAPABILITIES: tuple[str, ...] = (
    "live",
    "message",
    "not_resumable",
)

BINDING_CONFIDENCES: tuple[str, ...] = (
    "hook",
    "fd",
    "cmdline",
    "correlated",
    "none",
)

TITLE_SOURCES: tuple[str, ...] = (
    "user",
    "llm",
    "first_prompt",
    "cwd",
)

COMMAND_TYPES: tuple[str, ...] = (
    "chat.send",
    "chat.cancel",
    "chat.permission",
    "chat.handoff",
    "chat.set_mode",
    "chat.set_model",
    "chat.compact",
    "chat.steer",
    "queue.enqueue",
    "queue.update",
    "queue.delete",
    "queue.move",
    "queue.clear",
    "queue.steer_now",
    "session.start",
    "session.stop",
    "session.adopt",
    "session.promote",
)

COMMAND_STATUSES: tuple[str, ...] = (
    "accepted",
    "running",
    "completed",
    "failed",
    "retired",
)

EFFECT_STATUSES: tuple[str, ...] = (
    "pending",
    "running",
    "completed",
    "failed",
    "retired",
)

CONTROL_FRAME_TYPES: tuple[str, ...] = (
    # v2 frames (preserved verbatim for backward compatibility)
    "hello",
    "roster_snapshot",
    "roster_update",
    "projection_update",
    "queue_update",
    "command_receipt",
    "capabilities",
    # v3 frames (REX parity)
    "welcome",
    "pong",
    "session.bootstrap_ok",
    "term_input_ack",
    "seq_gap",
    "own_block_update",
    "undo_close_update",
    "activity_update",
    "ui_prompt",
    "ui_prompt_resolved",
    "layout_sync",
    "open_url",
    # v42 frames (credit/pause flow control without subscription teardown)
    "term_pause",
    "term_resume",
    # v43 frames (remote client action RPC)
    "client_action",
    "client_action_reply",
)


@dataclass(frozen=True)
class SlashCommandSpec:
    cmd: str
    desc: str
    instant: bool = False

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


@dataclass(frozen=True)
class ProviderCapabilities:
    id: str
    label: str
    aliases: tuple[str, ...] = ()
    supports_structured: bool = False
    supports_tmux: bool = True
    supports_native_pty: bool = False
    supports_handoff: bool = False
    supports_fork: bool = False
    supports_cancel: bool = True
    supports_permissions: bool = False
    supports_subagents: bool = False
    supports_plan_mode: bool = False
    supports_acp: bool = False
    supports_active_steering: bool = False
    supports_feedback: bool = False
    supports_compact: bool = False
    supports_model_switch: bool = False
    supports_effort: bool = False
    supports_attachments: bool = False
    supports_questions: bool = False
    default_runtime: str = "tmux"
    default_view: str = "chat"
    slash_commands: tuple[SlashCommandSpec, ...] = ()
    permission_modes: tuple[str, ...] = ()
    supported_runtime_modes: tuple[str, ...] = ()
    reasoning_efforts: tuple[str, ...] = ()
    service_tiers: tuple[str, ...] = ()
    default_models: tuple[str, ...] = ()

    def to_dict(self) -> dict[str, Any]:
        return {
            "id": self.id,
            "label": self.label,
            "aliases": list(self.aliases),
            "supports_structured": self.supports_structured,
            "supports_tmux": self.supports_tmux,
            "supports_native_pty": self.supports_native_pty,
            "supports_handoff": self.supports_handoff,
            "supports_fork": self.supports_fork,
            "supports_cancel": self.supports_cancel,
            "supports_permissions": self.supports_permissions,
            "supports_subagents": self.supports_subagents,
            "supports_plan_mode": self.supports_plan_mode,
            "supports_acp": self.supports_acp,
            "supports_active_steering": self.supports_active_steering,
            "supports_feedback": self.supports_feedback,
            "supports_compact": self.supports_compact,
            "supports_model_switch": self.supports_model_switch,
            "supports_effort": self.supports_effort,
            "supports_attachments": self.supports_attachments,
            "supports_questions": self.supports_questions,
            "default_runtime": self.default_runtime,
            "default_view": self.default_view,
            "slash_commands": [c.to_dict() for c in self.slash_commands],
            "permission_modes": list(self.permission_modes),
            "supported_runtime_modes": list(self.supported_runtime_modes),
            "reasoning_efforts": list(self.reasoning_efforts),
            "service_tiers": list(self.service_tiers),
            "default_models": list(self.default_models),
        }


@dataclass(frozen=True)
class ServerCapabilities:
    binary_frames: bool = True
    ws_term_input: bool = True
    since_seq_resume: bool = True
    own_block_queue: bool = True
    undo_close: bool = True
    osc7501: bool = True
    osc7577: bool = True
    layout_sync: bool = True
    ui_prompt: bool = True
    audio_pcm: bool = True
    zlib_snapshot: bool = True
    client_action: bool = True

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


@dataclass
class ActivityRecord:
    session_key: str
    node_ip: str
    name: str
    id: str
    state: str
    kind: str = ""
    progress: int | None = None
    app: str = ""
    title: str = ""
    msg: str = ""
    priority: int = 10
    updated_at: float = 0.0

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


@dataclass
class UndoableEntry:
    undo_id: str
    node_ip: str
    name: str
    entity_id: str = ""
    label: str = ""
    provider: str = ""
    cwd: str = ""
    closed_at: float = 0.0
    expires_at: float = 0.0
    undoable_for_secs: int = 60

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


@dataclass
class WorkspaceLayoutSync:
    profile: str = "default"
    revision: int = 0
    payload: dict[str, Any] = field(default_factory=dict)
    origin_client_id: str = ""
    updated_at: float = 0.0

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


@dataclass
class UiPromptOption:
    value: str
    label: str
    desc: str = ""

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


@dataclass
class UiPromptSpec:
    prompt_id: str
    mode: str
    title: str
    placeholder: str = ""
    options: list[UiPromptOption] = field(default_factory=list)
    default_value: str = ""
    timeout_s: float = 120.0
    session_key: str = ""

    def to_dict(self) -> dict[str, Any]:
        return {
            "prompt_id": self.prompt_id,
            "mode": self.mode,
            "title": self.title,
            "placeholder": self.placeholder,
            "options": [o.to_dict() if isinstance(o, UiPromptOption) else dict(o) for o in self.options],
            "default_value": self.default_value,
            "timeout_s": self.timeout_s,
            "session_key": self.session_key,
        }


@dataclass
class TunnelSpec:
    tunnel_id: str
    node_ip: str
    direction: str
    bind_host: str
    bind_port: int
    target_host: str
    target_port: int
    state: str = "active"
    created_at: float = 0.0
    ephemeral_oauth: bool = False

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


@dataclass(frozen=True)
class CapabilitiesManifest:
    protocol_version: int = PROTOCOL_VERSION
    providers: dict[str, ProviderCapabilities] = field(default_factory=dict)
    profiles: tuple[dict[str, Any], ...] = ()

    def to_dict(self) -> dict[str, Any]:
        return {
            "protocol_version": self.protocol_version,
            "providers": {k: v.to_dict() for k, v in self.providers.items()},
            "profiles": list(self.profiles),
        }


@dataclass
class CommandReceipt:
    command_id: str
    command_type: str
    session_key: str
    node_ip: str
    name: str
    status: str
    created_at: float
    updated_at: float
    result: dict[str, Any] = field(default_factory=dict)
    error: str = ""
    idempotent_hit: bool = False

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


@dataclass
class OutboxEffect:
    effect_id: str
    command_id: str
    session_key: str
    effect_type: str
    payload: dict[str, Any]
    status: str
    attempts: int
    created_at: float
    updated_at: float
    last_error: str = ""

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


@dataclass
class SessionProjection:
    session_key: str
    node_ip: str
    name: str
    provider: str = ""
    runtime: str = ""
    provider_session_id: str = ""
    status: str = "idle"
    status_since: float = 0.0
    cwd: str = ""
    title: str = ""
    last_seq: int = 0
    event_count: int = 0
    updated_at: float = 0.0
    meta: dict[str, Any] = field(default_factory=dict)
    # v42 unified live terminal introspection, session binding & title fields
    live_cwd: str = ""
    detected_provider: str = ""
    fg_process: str = ""
    fg_pid: int | None = None
    bound_session_id: str = ""
    bound_transcript_path: str = ""
    binding_confidence: str = "none"
    first_prompt: str = ""
    generated_title: str = ""
    title_source: str = "cwd"

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


def validate_command_payload(command_type: str, payload: Any) -> dict[str, Any]:
    """Validate and normalize a command payload against the contract."""
    if command_type not in COMMAND_TYPES:
        raise ValueError(f"unsupported command_type: {command_type!r}")
    if not isinstance(payload, dict):
        raise ValueError("payload must be a JSON object")

    out: dict[str, Any] = {}
    if command_type == "chat.send":
        text = str(payload.get("text") or "")
        attachments = payload.get("attachments")
        clean_att: list[dict[str, Any]] = []
        if isinstance(attachments, list):
            for item in attachments:
                if isinstance(item, dict):
                    clean_att.append(dict(item))
        if not text.strip() and not clean_att:
            raise ValueError("text or attachments is required for chat.send")
        out["text"] = text
        if clean_att:
            out["attachments"] = clean_att
        if payload.get("pane"):
            out["pane"] = str(payload["pane"])
        if payload.get("model"):
            out["model"] = str(payload["model"])
        if payload.get("effort"):
            out["effort"] = str(payload["effort"])
        if payload.get("runtime_mode"):
            out["runtime_mode"] = str(payload["runtime_mode"])
        if payload.get("interaction_mode"):
            out["interaction_mode"] = str(payload["interaction_mode"])
        if payload.get("service_tier"):
            out["service_tier"] = str(payload["service_tier"])
        return out

    if command_type == "chat.cancel":
        if payload.get("force"):
            out["force"] = True
        return out

    if command_type == "chat.permission":
        out["request_id"] = str(payload.get("request_id") or "")
        out["decision"] = str(payload.get("decision") or "decline")
        if payload.get("option_id"):
            out["option_id"] = str(payload["option_id"])
        if payload.get("feedback"):
            out["feedback"] = str(payload["feedback"])
        if isinstance(payload.get("answers"), dict):
            out["answers"] = dict(payload["answers"])
        if payload.get("pane"):
            out["pane"] = str(payload["pane"])
        if payload.get("interrupt") is not None:
            out["interrupt"] = bool(payload["interrupt"])
        return out

    if command_type == "chat.handoff":
        out["target_runtime"] = str(payload.get("target_runtime") or "structured")
        out["mode"] = str(payload.get("mode") or "resume")
        if payload.get("new_name"):
            out["new_name"] = str(payload["new_name"])
        return out

    if command_type == "chat.set_mode":
        if payload.get("runtime_mode"):
            out["runtime_mode"] = str(payload["runtime_mode"])
        if payload.get("permission_mode") and not out.get("runtime_mode"):
            out["runtime_mode"] = str(payload["permission_mode"])
        if payload.get("interaction_mode"):
            out["interaction_mode"] = str(payload["interaction_mode"])
        if not out:
            raise ValueError("runtime_mode or interaction_mode is required for chat.set_mode")
        return out

    if command_type == "chat.set_model":
        if payload.get("model"):
            out["model"] = str(payload["model"])
        if payload.get("effort"):
            out["effort"] = str(payload["effort"])
        if payload.get("service_tier"):
            out["service_tier"] = str(payload["service_tier"])
        if not out:
            raise ValueError("model, effort, or service_tier is required for chat.set_model")
        return out

    if command_type == "chat.compact":
        if payload.get("instructions"):
            out["instructions"] = str(payload["instructions"])
        return out

    if command_type == "chat.steer":
        text = str(payload.get("text") or "").strip()
        if not text:
            raise ValueError("text is required for chat.steer")
        out["text"] = text
        out["interrupt"] = bool(payload.get("interrupt", False))
        if payload.get("pane"):
            out["pane"] = str(payload["pane"])
        return out

    if command_type == "session.start":
        for k in (
            "cwd", "provider", "runtime", "binary", "permission_mode", "runtime_mode",
            "interaction_mode", "model", "effort", "sandbox", "command", "prompt",
            "resume", "profile_id",
        ):
            if payload.get(k) is not None and payload.get(k) != "":
                out[k] = str(payload[k])
        if isinstance(payload.get("extra_args"), list):
            out["extra_args"] = [str(x) for x in payload["extra_args"]]
        if isinstance(payload.get("env"), dict):
            out["env"] = {str(k): str(v) for k, v in payload["env"].items()}
        return out

    if command_type == "session.stop":
        if payload.get("force"):
            out["force"] = True
        return out

    if command_type == "session.adopt":
        if payload.get("tmux_name"):
            out["tmux_name"] = str(payload["tmux_name"])
        if payload.get("provider"):
            out["provider"] = str(payload["provider"])
        return out

    if command_type == "session.promote":
        if payload.get("provider"):
            out["provider"] = str(payload["provider"])
        return out

    if command_type == "queue.enqueue":
        text = str(payload.get("text") or "").strip()
        if not text:
            raise ValueError("text is required for queue.enqueue")
        out["text"] = text
        out["mode"] = "steer" if payload.get("mode") == "steer" else "queue"
        if payload.get("pane"):
            out["pane"] = str(payload["pane"])
        return out

    if command_type == "queue.update":
        item_id = str(payload.get("item_id") or "").strip()
        if not item_id:
            raise ValueError("item_id is required for queue.update")
        out["item_id"] = item_id
        if "text" in payload:
            out["text"] = str(payload["text"] or "")
        if "mode" in payload:
            out["mode"] = str(payload["mode"] or "queue")
        return out

    if command_type == "queue.delete":
        item_id = str(payload.get("item_id") or "").strip()
        if not item_id:
            raise ValueError("item_id is required for queue.delete")
        out["item_id"] = item_id
        return out

    if command_type == "queue.move":
        item_id = str(payload.get("item_id") or "").strip()
        if not item_id:
            raise ValueError("item_id is required for queue.move")
        out["item_id"] = item_id
        out["direction"] = "down" if str(payload.get("direction") or "up") == "down" else "up"
        return out

    if command_type == "queue.clear":
        return out

    if command_type == "queue.steer_now":
        if payload.get("item_id"):
            out["item_id"] = str(payload["item_id"]).strip()
        if payload.get("text") is not None:
            out["text"] = str(payload["text"])
        if payload.get("pane"):
            out["pane"] = str(payload["pane"])
        out["interrupt"] = bool(payload.get("interrupt", False))
        return out

    return out


def _ts_union(values: tuple[str, ...]) -> str:
    return " | ".join(f"'{v}'" for v in values)


def render_typescript_contracts() -> str:
    """Deterministically generate TypeScript wire contracts from Python schema."""
    return f"""// AUTO-GENERATED from src/kore/contracts/schema.py — DO NOT EDIT MANUALLY.
// Regenerate via: python3 scripts/gen_contracts.py

import type {{ QueuedMessageItem }} from '@/lib/chat/events'
import type {{ Roster }} from '@/lib/types'

export const PROTOCOL_VERSION = {PROTOCOL_VERSION} as const

export const API_REVISION = {API_REVISION} as const

export const BINARY_WIRE_VERSION = {BINARY_WIRE_VERSION} as const

export const BINARY_FRAME_TYPES = {{
  TERM_DATA: 0x01,
  TERM_SNAPSHOT: 0x02,
  TERM_INPUT: 0x03,
  TERM_RESUME_REQ: 0x04,
  TERM_RESUME_ACK: 0x05,
  TERM_SEQ_GAP: 0x06,
  TERM_APC_EVENT: 0x07,
  AUDIO_PCM: 0x08,
}} as const

export type ActivityState = {_ts_union(ACTIVITY_STATES)}

export type ActivityBlockedKind = {_ts_union(ACTIVITY_BLOCKED_KINDS)}

export type UiPromptMode = {_ts_union(UI_PROMPT_MODES)}

export type TunnelState = {_ts_union(TUNNEL_STATES)}

export type OwnBlockAction = {_ts_union(OWN_BLOCK_ACTIONS)}

export type RuntimeMode = {_ts_union(RUNTIME_MODES)}

export type InteractionMode = {_ts_union(INTERACTION_MODES)}

export type PermissionDecision = {_ts_union(PERMISSION_DECISIONS)}

export type ResponseCapability = {_ts_union(RESPONSE_CAPABILITIES)}

export type BindingConfidence = {_ts_union(BINDING_CONFIDENCES)}

export type TitleSource = {_ts_union(TITLE_SOURCES)}

export type CommandType = {_ts_union(COMMAND_TYPES)}

export type CommandStatus = {_ts_union(COMMAND_STATUSES)}

export type EffectStatus = {_ts_union(EFFECT_STATUSES)}

export type ControlFrameType = {_ts_union(CONTROL_FRAME_TYPES)}

export interface SlashCommandSpec {{
  cmd: string
  desc: string
  instant?: boolean
}}

export interface ProviderCapabilities {{
  id: string
  label: string
  aliases: string[]
  supports_structured: boolean
  supports_tmux: boolean
  supports_native_pty: boolean
  supports_handoff: boolean
  supports_fork: boolean
  supports_cancel: boolean
  supports_permissions: boolean
  supports_subagents: boolean
  supports_plan_mode: boolean
  supports_acp: boolean
  supports_active_steering: boolean
  supports_feedback: boolean
  supports_compact: boolean
  supports_model_switch: boolean
  supports_effort: boolean
  supports_attachments: boolean
  supports_questions: boolean
  default_runtime: 'tmux' | 'structured' | 'native-pty' | string
  default_view: 'chat' | 'terminal' | string
  slash_commands: SlashCommandSpec[]
  permission_modes: string[]
  supported_runtime_modes: RuntimeMode[]
  reasoning_efforts: string[]
  service_tiers: string[]
  default_models: string[]
}}

export interface CapabilitiesManifest {{
  protocol_version: number
  providers: Record<string, ProviderCapabilities>
  profiles: Array<Record<string, unknown>>
}}

export interface CommandReceipt {{
  command_id: string
  command_type: CommandType
  session_key: string
  node_ip: string
  name: string
  status: CommandStatus
  created_at: number
  updated_at: number
  result: Record<string, unknown>
  error: string
  idempotent_hit?: boolean
}}

export interface SessionMetadata {{
  live_cwd?: string
  detected_provider?: string
  fg_process?: string
  fg_pid?: number | null
  bound_session_id?: string
  bound_transcript_path?: string
  binding_confidence?: BindingConfidence
  first_prompt?: string
  generated_title?: string
  title_source?: TitleSource
}}

export interface SessionProjection extends SessionMetadata {{
  session_key: string
  node_ip: string
  name: string
  provider: string
  runtime: string
  provider_session_id: string
  status: string
  status_since: number
  cwd: string
  title: string
  last_seq: number
  event_count: number
  updated_at: number
  meta: Record<string, unknown>
}}

export interface ServerCapabilities {{
  binary_frames: boolean
  ws_term_input: boolean
  since_seq_resume: boolean
  own_block_queue: boolean
  undo_close: boolean
  osc7501: boolean
  osc7577: boolean
  layout_sync: boolean
  ui_prompt: boolean
  audio_pcm: boolean
  zlib_snapshot: boolean
  client_action: boolean
}}

export interface ActivityRecord {{
  session_key: string
  node_ip: string
  name: string
  id: string
  state: ActivityState
  kind?: ActivityBlockedKind | ''
  progress?: number | null
  app?: string
  title?: string
  msg?: string
  priority: number
  updated_at: number
}}

export interface UndoableEntry {{
  undo_id: string
  node_ip: string
  name: string
  entity_id?: string
  label?: string
  provider?: string
  cwd?: string
  closed_at: number
  expires_at: number
  undoable_for_secs: number
}}

export interface WorkspaceLayoutSync {{
  profile: string
  revision: number
  payload: Record<string, unknown>
  origin_client_id?: string
  updated_at?: number
}}

export interface UiPromptOption {{
  value: string
  label: string
  desc?: string
}}

export interface TunnelSpec {{
  tunnel_id: string
  node_ip: string
  direction: 'L' | 'R' | string
  bind_host: string
  bind_port: number
  target_host: string
  target_port: number
  state: TunnelState
  created_at: number
  ephemeral_oauth?: boolean
}}

export interface WsHelloFrame {{
  t: 'hello'
  protocol_version: number
  broker_seq: number
  version?: string
  reconnect_token?: string
  reconnect_ttl_s?: number
  client_id?: string
  apc_nonce?: string
  server_capabilities?: ServerCapabilities
}}

export interface WsWelcomeFrame {{
  t: 'welcome'
  protocol_version: number
  resumed: boolean
  client_id: string
  reconnect_token: string
  reconnect_ttl_s: number
  apc_nonce: string
  binary: boolean
}}

export interface WsPongFrame {{
  t: 'pong'
  ts: number
  server_ts: number
}}

export interface WsSessionBootstrapOkFrame {{
  t: 'session.bootstrap_ok'
  req_id: string
  seq: number
  capabilities: CapabilitiesManifest
  roster: Roster
  activities: ActivityRecord[]
  undoable: UndoableEntry[]
  layout: WorkspaceLayoutSync | null
  tunnels: TunnelSpec[]
  data_tickets?: Record<string, string>
}}

export interface WsTermInputAckFrame {{
  t: 'term_input_ack'
  id: string
  sub_num?: number
  client_seq: number
  ok: boolean
  error?: string
  dedup?: boolean
}}

export interface WsSeqGapFrame {{
  t: 'seq_gap'
  id: string
  sub_num?: number
  base_seq: number
  requested_seq: number
  reason?: string
}}

export interface WsOwnBlockUpdateFrame {{
  t: 'own_block_update'
  seq: number
  session_key: string
  owner_client_id: string
  queue: string[]
  cols: number
  rows: number
}}

export interface WsUndoCloseUpdateFrame {{
  t: 'undo_close_update'
  seq: number
  entries: UndoableEntry[]
}}

export interface WsActivityUpdateFrame {{
  t: 'activity_update'
  seq: number
  session_key: string
  records: ActivityRecord[]
}}

export interface WsUiPromptFrame {{
  t: 'ui_prompt'
  seq: number
  prompt_id: string
  mode: UiPromptMode
  title: string
  placeholder?: string
  options?: UiPromptOption[]
  default_value?: string
  timeout_s: number
  session_key?: string
}}

export interface WsUiPromptResolvedFrame {{
  t: 'ui_prompt_resolved'
  seq: number
  prompt_id: string
  winner_client_id: string
  cancelled: boolean
}}

export interface WsLayoutSyncFrame {{
  t: 'layout_sync'
  seq: number
  revision: number
  profile: string
  origin_client_id?: string
  payload: Record<string, unknown>
}}

export interface WsOpenUrlFrame {{
  t: 'open_url'
  seq: number
  url: string
  tunnel_id?: string
  local_port?: number
  node_ip?: string
  session_key?: string
}}

export interface WsRosterFrame {{
  t: 'roster_snapshot' | 'roster_update'
  seq: number
  roster: Roster
}}

export interface WsProjectionUpdateFrame {{
  t: 'projection_update'
  seq: number
  session_key: string
  projection: SessionProjection
}}

export interface WsQueueUpdateFrame {{
  t: 'queue_update'
  seq: number
  session_key: string
  node_ip: string
  name: string
  items: QueuedMessageItem[]
}}

export interface WsCommandReceiptFrame {{
  t: 'command_receipt'
  seq: number
  receipt: CommandReceipt
}}

export interface WsCapabilitiesFrame {{
  t: 'capabilities'
  seq: number
  manifest: CapabilitiesManifest
}}

export interface WsTermPauseFrame {{
  t: 'term_pause'
  id: string
  sub_num?: number
}}

export interface WsTermResumeFrame {{
  t: 'term_resume'
  id: string
  sub_num?: number
}}

export interface WsClientActionFrame {{
  t: 'client_action'
  seq: number
  call_id: string
  target_client_id?: string
  action: string
  args: Record<string, unknown>
  session_key?: string
  block_id?: string
}}

export interface WsClientActionReplyFrame {{
  t: 'client_action_reply'
  call_id: string
  ok: boolean
  result?: unknown
  error?: string
}}

export type ControlServerFrame =
  | WsHelloFrame
  | WsWelcomeFrame
  | WsPongFrame
  | WsSessionBootstrapOkFrame
  | WsTermInputAckFrame
  | WsSeqGapFrame
  | WsOwnBlockUpdateFrame
  | WsUndoCloseUpdateFrame
  | WsActivityUpdateFrame
  | WsUiPromptFrame
  | WsUiPromptResolvedFrame
  | WsLayoutSyncFrame
  | WsOpenUrlFrame
  | WsClientActionFrame
  | WsRosterFrame
  | WsProjectionUpdateFrame
  | WsQueueUpdateFrame
  | WsCommandReceiptFrame
  | WsCapabilitiesFrame
"""
