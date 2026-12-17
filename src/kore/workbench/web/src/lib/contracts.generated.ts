// AUTO-GENERATED from src/kore/contracts/schema.py — DO NOT EDIT MANUALLY.
// Regenerate via: python3 scripts/gen_contracts.py

import type { QueuedMessageItem } from '@/lib/chat/events'
import type { Roster } from '@/lib/types'

export const PROTOCOL_VERSION = 3 as const

export const API_REVISION = 43 as const

export const BINARY_WIRE_VERSION = 1 as const

export const BINARY_FRAME_TYPES = {
  TERM_DATA: 0x01,
  TERM_SNAPSHOT: 0x02,
  TERM_INPUT: 0x03,
  TERM_RESUME_REQ: 0x04,
  TERM_RESUME_ACK: 0x05,
  TERM_SEQ_GAP: 0x06,
  TERM_APC_EVENT: 0x07,
  AUDIO_PCM: 0x08,
} as const

export type ActivityState = 'blocked' | 'error' | 'done' | 'working' | 'idle'

export type ActivityBlockedKind = 'permission' | 'question' | 'auth'

export type UiPromptMode = 'input' | 'pick' | 'confirm'

export type TunnelState = 'active' | 'away' | 'orphaned' | 'stopped'

export type OwnBlockAction = 'take' | 'request' | 'disown'

export type RuntimeMode = 'approval-required' | 'auto-accept-edits' | 'auto' | 'full-access'

export type InteractionMode = 'default' | 'plan'

export type PermissionDecision = 'accept' | 'acceptForSession' | 'acceptAlways' | 'decline' | 'cancel'

export type ResponseCapability = 'live' | 'message' | 'not_resumable'

export type BindingConfidence = 'hook' | 'fd' | 'cmdline' | 'correlated' | 'none'

export type TitleSource = 'user' | 'llm' | 'first_prompt' | 'cwd'

export type CommandType = 'chat.send' | 'chat.cancel' | 'chat.permission' | 'chat.handoff' | 'chat.set_mode' | 'chat.set_model' | 'chat.compact' | 'chat.steer' | 'queue.enqueue' | 'queue.update' | 'queue.delete' | 'queue.move' | 'queue.clear' | 'queue.steer_now' | 'session.start' | 'session.stop' | 'session.adopt' | 'session.promote'

export type CommandStatus = 'accepted' | 'running' | 'completed' | 'failed' | 'retired'

export type EffectStatus = 'pending' | 'running' | 'completed' | 'failed' | 'retired'

export type ControlFrameType = 'hello' | 'roster_snapshot' | 'roster_update' | 'projection_update' | 'queue_update' | 'command_receipt' | 'capabilities' | 'welcome' | 'pong' | 'session.bootstrap_ok' | 'term_input_ack' | 'seq_gap' | 'own_block_update' | 'undo_close_update' | 'activity_update' | 'ui_prompt' | 'ui_prompt_resolved' | 'layout_sync' | 'open_url' | 'term_pause' | 'term_resume' | 'client_action' | 'client_action_reply'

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

export interface SessionMetadata {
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
}

export interface SessionProjection extends SessionMetadata {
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

export interface ServerCapabilities {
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
}

export interface ActivityRecord {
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
}

export interface UndoableEntry {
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
}

export interface WorkspaceLayoutSync {
  profile: string
  revision: number
  payload: Record<string, unknown>
  origin_client_id?: string
  updated_at?: number
}

export interface UiPromptOption {
  value: string
  label: string
  desc?: string
}

export interface TunnelSpec {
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
}

export interface WsHelloFrame {
  t: 'hello'
  protocol_version: number
  broker_seq: number
  version?: string
  reconnect_token?: string
  reconnect_ttl_s?: number
  client_id?: string
  apc_nonce?: string
  server_capabilities?: ServerCapabilities
}

export interface WsWelcomeFrame {
  t: 'welcome'
  protocol_version: number
  resumed: boolean
  client_id: string
  reconnect_token: string
  reconnect_ttl_s: number
  apc_nonce: string
  binary: boolean
}

export interface WsPongFrame {
  t: 'pong'
  ts: number
  server_ts: number
}

export interface WsSessionBootstrapOkFrame {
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
}

export interface WsTermInputAckFrame {
  t: 'term_input_ack'
  id: string
  sub_num?: number
  client_seq: number
  ok: boolean
  error?: string
  dedup?: boolean
}

export interface WsSeqGapFrame {
  t: 'seq_gap'
  id: string
  sub_num?: number
  base_seq: number
  requested_seq: number
  reason?: string
}

export interface WsOwnBlockUpdateFrame {
  t: 'own_block_update'
  seq: number
  session_key: string
  owner_client_id: string
  queue: string[]
  cols: number
  rows: number
}

export interface WsUndoCloseUpdateFrame {
  t: 'undo_close_update'
  seq: number
  entries: UndoableEntry[]
}

export interface WsActivityUpdateFrame {
  t: 'activity_update'
  seq: number
  session_key: string
  records: ActivityRecord[]
}

export interface WsUiPromptFrame {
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
}

export interface WsUiPromptResolvedFrame {
  t: 'ui_prompt_resolved'
  seq: number
  prompt_id: string
  winner_client_id: string
  cancelled: boolean
}

export interface WsLayoutSyncFrame {
  t: 'layout_sync'
  seq: number
  revision: number
  profile: string
  origin_client_id?: string
  payload: Record<string, unknown>
}

export interface WsOpenUrlFrame {
  t: 'open_url'
  seq: number
  url: string
  tunnel_id?: string
  local_port?: number
  node_ip?: string
  session_key?: string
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

export interface WsTermPauseFrame {
  t: 'term_pause'
  id: string
  sub_num?: number
}

export interface WsTermResumeFrame {
  t: 'term_resume'
  id: string
  sub_num?: number
}

export interface WsClientActionFrame {
  t: 'client_action'
  seq: number
  call_id: string
  target_client_id?: string
  action: string
  args: Record<string, unknown>
  session_key?: string
  block_id?: string
}

export interface WsClientActionReplyFrame {
  t: 'client_action_reply'
  call_id: string
  ok: boolean
  result?: unknown
  error?: string
}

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
