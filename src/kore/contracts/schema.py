"""Single source of truth for Kore wire contracts, capabilities, commands, and projections.

Pure Python standard library. Both the Python server and the generated TypeScript
client contracts (`src/kore/workbench/web/src/lib/contracts.generated.ts`) are derived
from this module so wire drift is caught at test time (`tests/test_contracts.py`).
"""
from __future__ import annotations

from dataclasses import asdict, dataclass, field
from typing import Any

PROTOCOL_VERSION = 2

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
    "hello",
    "roster_snapshot",
    "roster_update",
    "projection_update",
    "queue_update",
    "command_receipt",
    "capabilities",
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

export type RuntimeMode = {_ts_union(RUNTIME_MODES)}

export type InteractionMode = {_ts_union(INTERACTION_MODES)}

export type PermissionDecision = {_ts_union(PERMISSION_DECISIONS)}

export type ResponseCapability = {_ts_union(RESPONSE_CAPABILITIES)}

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

export interface SessionProjection {{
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

export interface WsHelloFrame {{
  t: 'hello'
  protocol_version: number
  broker_seq: number
  version?: string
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

export type ControlServerFrame =
  | WsHelloFrame
  | WsRosterFrame
  | WsProjectionUpdateFrame
  | WsQueueUpdateFrame
  | WsCommandReceiptFrame
  | WsCapabilitiesFrame
"""
