// AUTO-GENERATED from src/kore/contracts/schema.py — DO NOT EDIT MANUALLY.
// Regenerate via: python3 scripts/gen_contracts.py

import type { QueuedMessageItem } from '@/lib/chat/events'
import type { Roster } from '@/lib/types'

export const PROTOCOL_VERSION = 2 as const

export type RuntimeMode = 'approval-required' | 'auto-accept-edits' | 'auto' | 'full-access'

export type InteractionMode = 'default' | 'plan'

export type PermissionDecision = 'accept' | 'acceptForSession' | 'acceptAlways' | 'decline' | 'cancel'

export type ResponseCapability = 'live' | 'message' | 'not_resumable'

export type CommandType = 'chat.send' | 'chat.cancel' | 'chat.permission' | 'chat.handoff' | 'chat.set_mode' | 'chat.set_model' | 'chat.compact' | 'chat.steer' | 'queue.enqueue' | 'queue.update' | 'queue.delete' | 'queue.move' | 'queue.clear' | 'queue.steer_now' | 'session.start' | 'session.stop' | 'session.adopt' | 'session.promote'

export type CommandStatus = 'accepted' | 'running' | 'completed' | 'failed' | 'retired'

export type EffectStatus = 'pending' | 'running' | 'completed' | 'failed' | 'retired'

export type ControlFrameType = 'hello' | 'roster_snapshot' | 'roster_update' | 'projection_update' | 'queue_update' | 'command_receipt' | 'capabilities'

export interface SlashCommandSpec {
  cmd: string
  desc: string
  instant?: boolean
}

export interface ProviderCapabilities {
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
}

export interface CapabilitiesManifest {
  protocol_version: number
  providers: Record<string, ProviderCapabilities>
  profiles: Array<Record<string, unknown>>
}

export interface CommandReceipt {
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
}

export interface SessionProjection {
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
}

export interface WsHelloFrame {
  t: 'hello'
  protocol_version: number
  broker_seq: number
  version?: string
}

export interface WsRosterFrame {
  t: 'roster_snapshot' | 'roster_update'
  seq: number
  roster: Roster
}

export interface WsProjectionUpdateFrame {
  t: 'projection_update'
  seq: number
  session_key: string
  projection: SessionProjection
}

export interface WsQueueUpdateFrame {
  t: 'queue_update'
  seq: number
  session_key: string
  node_ip: string
  name: string
  items: QueuedMessageItem[]
}

export interface WsCommandReceiptFrame {
  t: 'command_receipt'
  seq: number
  receipt: CommandReceipt
}

export interface WsCapabilitiesFrame {
  t: 'capabilities'
  seq: number
  manifest: CapabilitiesManifest
}

export type ControlServerFrame =
  | WsHelloFrame
  | WsRosterFrame
  | WsProjectionUpdateFrame
  | WsQueueUpdateFrame
  | WsCommandReceiptFrame
  | WsCapabilitiesFrame
