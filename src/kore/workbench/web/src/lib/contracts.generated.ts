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

export interface KeybindingSpec {
  id: string
  label: string
  category: string
  category_id: string
  default_binding: string
  non_mac_default_binding: string
  mode: string
  allow_in_input: boolean
}

export interface KeyModeSpec {
  id: string
  label: string
  exclusive: boolean
  once: boolean
  bindings: Record<string, string>
}

export const KEYBINDING_SPECS: readonly KeybindingSpec[] = [
  { id: 'palette.open', label: '命令面板', category: '命令与检索', category_id: 'palette', default_binding: 'mod+k', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'palette.commands', label: '命令面板（全部命令）', category: '命令与检索', category_id: 'palette', default_binding: 'mod+shift+p', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'palette.go_to_anything', label: 'Go to Anything 快速跳转', category: '命令与检索', category_id: 'palette', default_binding: 'mod+p', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'activity.toggle', label: 'Activity Mode 跨机注意力面板', category: '命令与检索', category_id: 'palette', default_binding: 'mod+.', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'shortcuts.toggle', label: '快捷键说明', category: '命令与检索', category_id: 'palette', default_binding: 'mod+/', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'path.insert', label: 'Path Browser 插入路径', category: '命令与检索', category_id: 'palette', default_binding: 'ctrl+mod+i', non_mac_default_binding: 'ctrl+alt+i', mode: 'normal', allow_in_input: true },
  { id: 'path.goto', label: 'Path Browser 跳转目录', category: '命令与检索', category_id: 'palette', default_binding: 'mod+shift+g', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'quicklook.open', label: 'Quick Look 预览文件/链接', category: '命令与检索', category_id: 'palette', default_binding: 'mod+y', non_mac_default_binding: '', mode: 'normal', allow_in_input: false },
  { id: 'chrome.toggle_sidebar', label: '展开 / 折叠工作区栏', category: '界面与布局', category_id: 'layout', default_binding: 'mod+b', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'chrome.cycle_dock', label: '切换工具栏 4 方位停靠', category: '界面与布局', category_id: 'layout', default_binding: 'mod+shift+s', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'chrome.peek', label: '临时偷瞄隐藏的侧栏', category: '界面与布局', category_id: 'layout', default_binding: 'alt+mod+t', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'chrome.peek_header', label: '临时偷瞄隐藏的窗格顶栏', category: '界面与布局', category_id: 'layout', default_binding: 'alt+mod+shift+t', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'quick_terminal.toggle', label: 'Global Quick Terminal', category: '界面与布局', category_id: 'layout', default_binding: 'mod+`', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'hosts.open', label: '主机与隧道管理器', category: '界面与布局', category_id: 'layout', default_binding: 'ctrl+b>h', non_mac_default_binding: 'ctrl+shift+b>h', mode: 'normal', allow_in_input: true },
  { id: 'pane.split.right', label: '向右分屏', category: '窗格与分屏', category_id: 'panes', default_binding: 'mod+d', non_mac_default_binding: 'ctrl+shift+d', mode: 'normal', allow_in_input: false },
  { id: 'pane.split.down', label: '向下分屏', category: '窗格与分屏', category_id: 'panes', default_binding: 'mod+shift+d', non_mac_default_binding: 'ctrl+alt+d', mode: 'normal', allow_in_input: false },
  { id: 'pane.split.auto', label: '智能 Best-Fit 分屏', category: '窗格与分屏', category_id: 'panes', default_binding: 'mod+enter', non_mac_default_binding: '', mode: 'normal', allow_in_input: false },
  { id: 'pane.zoom', label: '放大 / 还原当前窗格', category: '窗格与分屏', category_id: 'panes', default_binding: 'mod+shift+enter', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'pane.focus.left', label: '向左切换焦点窗格', category: '窗格与分屏', category_id: 'panes', default_binding: 'alt+mod+arrowleft', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'pane.focus.right', label: '向右切换焦点窗格', category: '窗格与分屏', category_id: 'panes', default_binding: 'alt+mod+arrowright', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'pane.focus.up', label: '向上切换焦点窗格', category: '窗格与分屏', category_id: 'panes', default_binding: 'alt+mod+arrowup', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'pane.focus.down', label: '向下切换焦点窗格', category: '窗格与分屏', category_id: 'panes', default_binding: 'alt+mod+arrowdown', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'pane.balance', label: '自动均分所有分屏', category: '窗格与分屏', category_id: 'panes', default_binding: 'ctrl+b>=', non_mac_default_binding: 'ctrl+shift+b>=', mode: 'normal', allow_in_input: true },
  { id: 'pane.float', label: '将当前窗格切换为悬浮窗', category: '窗格与分屏', category_id: 'panes', default_binding: 'alt+mod+enter', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'pane.float.minimize', label: '最小化当前悬浮窗为角落胶囊', category: '窗格与分屏', category_id: 'panes', default_binding: 'alt+mod+m', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'pane.close', label: '关闭当前窗格', category: '窗格与分屏', category_id: 'panes', default_binding: 'alt+w', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'pane.undo_close', label: '撤销关闭（恢复活进程）', category: '窗格与分屏', category_id: 'panes', default_binding: 'mod+shift+t', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'mode.resize', label: '进入分屏比例调整模式 (Resize Mode)', category: '窗格与分屏', category_id: 'panes', default_binding: 'ctrl+b>r', non_mac_default_binding: 'ctrl+shift+b>r', mode: 'normal', allow_in_input: true },
  { id: 'nav.back', label: '焦点历史后退', category: '导航与会话', category_id: 'navigation', default_binding: 'alt+mod+[', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'nav.forward', label: '焦点历史前进', category: '导航与会话', category_id: 'navigation', default_binding: 'alt+mod+]', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'workspace.prev', label: '上一个工作区', category: '导航与会话', category_id: 'navigation', default_binding: 'mod+shift+[', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'workspace.next', label: '下一个工作区', category: '导航与会话', category_id: 'navigation', default_binding: 'mod+shift+]', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'session.toggle_mode', label: '切换对话 / 终端视图', category: '导航与会话', category_id: 'navigation', default_binding: 'mod+shift+m', non_mac_default_binding: '', mode: 'normal', allow_in_input: false },
  { id: 'session.mark_unread', label: '标记当前会话为未读', category: '导航与会话', category_id: 'navigation', default_binding: 'alt+mod+u', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'term.find', label: '在终端中搜索', category: '终端操作', category_id: 'terminal', default_binding: 'mod+f', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'term.copy_mode', label: '切换 Vim Copy Mode', category: '终端操作', category_id: 'terminal', default_binding: 'mod+shift+c', non_mac_default_binding: '', mode: 'normal', allow_in_input: true },
  { id: 'leader.new_split_right', label: '和弦：右侧分屏', category: '多键和弦 (Leader)', category_id: 'leader', default_binding: 'ctrl+b>v', non_mac_default_binding: 'ctrl+shift+b>v', mode: 'normal', allow_in_input: true },
  { id: 'leader.new_split_down', label: '和弦：下方分屏', category: '多键和弦 (Leader)', category_id: 'leader', default_binding: 'ctrl+b>s', non_mac_default_binding: 'ctrl+shift+b>s', mode: 'normal', allow_in_input: true },
  { id: 'leader.new_session', label: '和弦：新建会话', category: '多键和弦 (Leader)', category_id: 'leader', default_binding: 'ctrl+b>c', non_mac_default_binding: 'ctrl+shift+b>c', mode: 'normal', allow_in_input: true },
  { id: 'leader.zoom', label: '和弦：缩放窗格', category: '多键和弦 (Leader)', category_id: 'leader', default_binding: 'ctrl+b>z', non_mac_default_binding: 'ctrl+shift+b>z', mode: 'normal', allow_in_input: true },
  { id: 'leader.close', label: '和弦：关闭窗格', category: '多键和弦 (Leader)', category_id: 'leader', default_binding: 'ctrl+b>x', non_mac_default_binding: 'ctrl+shift+b>x', mode: 'normal', allow_in_input: true },
  { id: 'leader.activity', label: '和弦：Activity Mode', category: '多键和弦 (Leader)', category_id: 'leader', default_binding: 'ctrl+b>a', non_mac_default_binding: 'ctrl+shift+b>a', mode: 'normal', allow_in_input: true },
  { id: 'leader.float', label: '和弦：悬浮窗格', category: '多键和弦 (Leader)', category_id: 'leader', default_binding: 'ctrl+b>f', non_mac_default_binding: 'ctrl+shift+b>f', mode: 'normal', allow_in_input: true },
] as const

export const KEY_MODE_SPECS: readonly KeyModeSpec[] = [
  { id: 'resize', label: 'RESIZE MODE', exclusive: true, once: false, bindings: { 'h': 'pane.resize.left', 'arrowleft': 'pane.resize.left', 'l': 'pane.resize.right', 'arrowright': 'pane.resize.right', 'k': 'pane.resize.up', 'arrowup': 'pane.resize.up', 'j': 'pane.resize.down', 'arrowdown': 'pane.resize.down', '=': 'pane.balance' } },
] as const
