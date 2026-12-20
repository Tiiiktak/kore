// Kore v2.1 Native Control Protocol & Object Model Wire Schema
// 1:1 TypeScript mirror of `v2/crates/kore-proto/src/object_model.rs` (M2/M3).

export const CONTROL_PROTOCOL = 'kore.control.v2'
export const API_REVISION = 1
export const API_MIN_REVISION = 1
export const TERMINAL_CREATOR = 'kore.terminal'
export const REX_TERMINAL_CREATOR = 'com.superlogical.terminal'
export const TERMINAL_SHELL_FLAVOR = 'kore.terminal.shell'
export const FILE_CREATOR = 'kore.file'
export const BROWSER_CREATOR = 'kore.browser'
export const CUSTOM_PANEL_CREATOR = 'kore.panel'
export const FILE_FLAVOR = 'file'
export const BROWSER_FLAVOR = 'browser'
export const DATA_REF_TERMINAL = 'terminal'
export const SUBPROTOCOL_TERMINAL_WS = 'kore.data.terminal.v2'
export const INSTANCE_ID_MAX_BYTES = 64

export type Rect = [number, number, number, number]
export const FULL_RECT: Rect = [0, 0, 1, 1]

export type SplitDirection = 'horizontal' | 'vertical'
export type Side = 'before' | 'after'
export type FocusDirection = 'left' | 'right' | 'up' | 'down'
export type LayerKind = 'tiled' | 'floating'
export type LayerState = 'normal' | 'minimized'
export type Placement = 'placed' | 'detached'
export type EventScope = 'session' | 'all'
export type OwnMode = 'take' | 'request'
export type ClientKind = 'app' | 'cli' | 'agent' | 'other'
export type Platform = 'macos' | 'ios' | 'linux' | 'windows' | 'freebsd' | 'web' | 'other'
export type ConnectionState = 'connected' | 'lost'

export type PanelKind = 'terminal' | 'file' | 'browser' | 'custom'
export type PanelFlavorInput = 'terminal' | 'file' | 'browser' | string

export interface PanelConfig extends Record<string, unknown> {
  path?: string
  selected_file?: string
  url?: string
  node_ip?: string
}

export function isTerminalCreator(name: string): boolean {
  return name === TERMINAL_CREATOR || name === REX_TERMINAL_CREATOR
}

export function canonicalPanelFlavor(input?: PanelFlavorInput | null): string {
  const raw = (input || '').trim()
  if (!raw) return TERMINAL_SHELL_FLAVOR
  const lower = raw.toLowerCase()
  if (
    lower === 'terminal' ||
    lower === 'shell' ||
    lower === TERMINAL_SHELL_FLAVOR ||
    lower === 'com.superlogical.terminal.shell'
  ) {
    return TERMINAL_SHELL_FLAVOR
  }
  if (lower === 'file' || lower === 'files' || lower === FILE_CREATOR || lower === 'kore.file.browser') {
    return FILE_FLAVOR
  }
  if (lower === 'browser' || lower === BROWSER_CREATOR || lower === 'kore.browser.view') {
    return BROWSER_FLAVOR
  }
  return raw
}

export function resolvePanelKind(
  block?: { flavor?: string | null; creator_name?: string | null } | null,
): PanelKind {
  if (!block) return 'terminal'
  const flavor = (block.flavor || '').trim().toLowerCase()
  const creator = (block.creator_name || '').trim().toLowerCase()
  if (
    flavor === 'file' ||
    flavor === 'files' ||
    flavor === FILE_CREATOR ||
    flavor === 'kore.file.browser' ||
    creator === FILE_CREATOR
  ) {
    return 'file'
  }
  if (
    flavor === 'browser' ||
    flavor === BROWSER_CREATOR ||
    flavor === 'kore.browser.view' ||
    creator === BROWSER_CREATOR
  ) {
    return 'browser'
  }
  if (
    !flavor ||
    flavor === 'terminal' ||
    flavor === 'shell' ||
    flavor === TERMINAL_SHELL_FLAVOR ||
    flavor === 'com.superlogical.terminal.shell' ||
    isTerminalCreator(creator)
  ) {
    return 'terminal'
  }
  return 'custom'
}

export function isTerminalFlavor(input?: PanelFlavorInput | null): boolean {
  return resolvePanelKind({ flavor: input }) === 'terminal'
}

export function validateInstanceId(value: string): boolean {
  if (!value) return false
  const bytes = new TextEncoder().encode(value)
  if (bytes.byteLength === 0 || bytes.byteLength > INSTANCE_ID_MAX_BYTES) return false
  for (let i = 0; i < value.length; i++) {
    const code = value.charCodeAt(i)
    if (code <= 0x1f || code === 0x7f || (code >= 0x80 && code <= 0x9f)) return false
  }
  return true
}

// ---------------------------------------------------------------------------
// Control Handshake (hello / welcome)
// ---------------------------------------------------------------------------

export interface ClientSelfInfo {
  kind: ClientKind
  platform?: Platform
  name?: string
  version?: string
  label?: string
  instance_id: string
}

export interface ControlHello {
  t: 'hello'
  api_revision: number
  api_min_revision: number
  reconnect_token?: string
  last_seq?: number
  client: ClientSelfInfo
  features?: string[]
  vt_abi?: string
}

export interface WelcomeLimits {
  max_message_bytes?: number
  max_in_flight_requests?: number
  event_backlog_bytes?: number
  reconnect_grace_ms?: number
}

export interface WelcomeClientInfo {
  id: string
  reconnect_token: string
  resumed: boolean
  replayed?: boolean
  next_seq: number
}

export interface CarrierInfo {
  carrier: string
  port?: number
  subprotocols?: string[]
}

export interface ControlWelcome {
  t: 'welcome'
  protocol: string
  api_revision: number
  api_server_revision?: number
  api_min_revision: number
  limits?: WelcomeLimits
  client: WelcomeClientInfo
  host_id: string
  node_id?: string
  boot_id: string
  features?: string[]
  carriers?: CarrierInfo[]
}

// ---------------------------------------------------------------------------
// Request / Response / Event Frames
// ---------------------------------------------------------------------------

export interface RpcError {
  code: string
  message: string
  status?: number
  details?: unknown
}

export interface RequestFrame {
  t: 'request'
  id: string
  method: string
  payload?: unknown
}

export interface ResponseFrame<T = unknown> {
  t: 'response'
  id: string
  seq: number
  payload?: T
  error?: RpcError
}

export interface EventFrame {
  t: 'event'
  seq: number
  payload: ControlEvent
}

export interface TermInputAckFrame {
  t: 'term_input_ack'
  id: string
  sub_id: number
  client_seq: number
  ok: boolean
  deduped?: boolean
  error?: string
}

// ---------------------------------------------------------------------------
// Object Model Layout Specs & Views (session.view)
// ---------------------------------------------------------------------------

export interface BlockSpec {
  flavor: string
  label?: string
  options?: Record<string, unknown>
  panel_config?: PanelConfig
  host?: string
}

export interface SplitSpec {
  direction: SplitDirection
  ratio?: number
  before: LayoutSpec
  after: LayoutSpec
}

export type LayoutSpec = { block: BlockSpec } | { split: SplitSpec }

export interface BlockView {
  block_id: string
  label: string
  creator_name?: string
  flavor?: string
  panel_config?: PanelConfig | null
  host_id?: string
  owner?: string | null
  reachable?: boolean
  node_id?: string
}

export interface ViewSplit {
  split_id: string
  direction: SplitDirection
  ratio: number
  before: ViewLayoutNode
  after: ViewLayoutNode
}

export interface ViewLayoutNode {
  rect: Rect
  block_id?: string | null
  split?: ViewSplit | null
}

export interface LayerView {
  layer_id: string
  kind: LayerKind
  bounds: Rect
  layout: ViewLayoutNode | null
  blocks: BlockView[]
  state?: LayerState | null
}

export interface WindowView {
  window_id: string
  label: string
  focused_block_id?: string | null
  layers: LayerView[]
  tiled_zoomed_block_id?: string | null
  zoomed_block_id?: string | null
}

export interface SessionView {
  revision: number
  session_id: string
  label: string
  active_window_id?: string | null
  windows: WindowView[]
}

export interface SessionSummary {
  session_id: string
  label: string
}

export interface BlockListing {
  block_id: string
  label: string
  creator_name?: string
  flavor?: string
  panel_config?: PanelConfig | null
  host_id?: string
  placement: Placement
  window_id?: string | null
  owner?: string | null
  reachable?: boolean
  node_id?: string
}

export interface HostEntry {
  id?: string
  label: string
  endpoints: string[]
  host_id?: string
  icon?: string
  added_from?: string
  source?: string
  updated_at?: string
  online?: boolean
  node_id?: string
}

export interface ServerStatus {
  host_id?: string
  node_id?: string
  boot_id?: string
  version?: string
  foreign_blocks?: number
  listeners?: Array<{
    endpoint: string
    transport: string
    addresses?: string[]
    admission?: string
    primary?: boolean
  }>
}

export interface AttachedSession {
  session: SessionSummary
  view: SessionView
}

export interface BootstrapResponse {
  client_id: string
  server_status: ServerStatus
  attach_all: { sessions: SessionSummary[] }
  selected_session: AttachedSession | null
  attached_sessions?: AttachedSession[] | null
  data_tickets?: Array<{
    session_id: string
    block_id: string
    data_ref_id: string
    ticket: string
    expires_in_ms: number
    subprotocol?: string
  }>
}

export interface UndoCloseResponse {
  block_id?: string | null
  session_id?: string | null
  window_id?: string | null
}

export interface FocusHistoryReverseResponse {
  reversed: boolean
  block_id?: string | null
  cursor?: number | null
  session_id?: string | null
  window_id?: string | null
}

// ---------------------------------------------------------------------------
// Terminal Metadata & Block Events (OSC 7501 / 133 / 9;4 / Notifications)
// ---------------------------------------------------------------------------

export type ProgramStatusStateKind = 'blocked' | 'error' | 'done' | 'working' | 'idle'

export interface ProgramOwner {
  pid: number
  name: string
}

export interface ProgramStatusRecord {
  id?: string
  state: string
  kind?: string
  progress?: number | null
  app?: string
  effective_app?: string
  title?: string
  msg?: string
  message?: string
  updated_at?: string | number
  owner?: ProgramOwner | null
}

export interface ProgramStatusChangedPayload {
  id: string
  record: ProgramStatusRecord
  reason: string
}

export interface ProgramStatusRemovedPayload {
  ids: string[]
  reason: string
}

export interface ProgressReportPayload {
  state: string
  progress?: number | null
}

export interface SemanticPromptPayload {
  kind: 'prompt_start' | 'input_start' | 'output_start' | 'command_end' | string
  prompt_kind?: 'primary' | 'right' | 'continuation' | 'secondary' | string
  exit_code?: number
  aid?: string
  command?: string
}

export interface DesktopNotificationPayload {
  title: string
  body: string
}

export interface LastExitPayload {
  exit_code: number
  error?: string
}

export interface BlockEventPayload {
  block_id: string
  creator_name: string
  name: string
  payload?: Record<string, unknown>
}

// ---------------------------------------------------------------------------
// Ordered Control Events
// ---------------------------------------------------------------------------

export type SessionEvent =
  | { type: 'session_view_changed'; payload: { revision: number } }
  | { type: 'session_label_changed'; payload: { label: string } }
  | { type: 'window_created'; payload: { window_id: string; label: string } }
  | { type: 'window_closed'; payload: { window_id: string } }
  | { type: 'window_label_changed'; payload: { window_id: string; label: string } }
  | { type: 'active_window_changed'; payload: { window_id?: string | null } }
  | { type: 'block_created'; payload: { block_id: string } }
  | { type: 'block_closed'; payload: { block_id: string } }
  | { type: 'block_owner_changed'; payload: { block_id: string; owner?: string | null } }
  | { type: 'block_config_changed'; payload: { block_id: string; panel_config?: PanelConfig | null } }
  | { type: 'block_event'; payload: BlockEventPayload }
  | { type: 'client_connected'; payload: { client_id: string } }
  | { type: 'client_disconnected'; payload: { client_id: string } }
  | { type: 'client_connection_changed'; payload: { client_id: string; connection_state: ConnectionState } }
  | { type: 'creator_changed'; payload: { creator_name: string } }
  | { type: string; payload?: Record<string, unknown> }

export type ControlEvent =
  | { type: 'session_event'; payload: { session_id: string; event: SessionEvent } }
  | { type: 'session_created'; payload: { session: SessionSummary } }
  | { type: 'session_destroyed'; payload: { session_id: string } }
  | { type: 'session_moved'; payload: { session_id: string; before_session_id?: string | null } }
  | { type: 'hosts_changed'; payload: { hash?: string; hosts?: HostEntry[] } }
  | { type: 'host_reachability_changed'; payload: { node_id: string; host_id?: string; online: boolean; label?: string } }
  | { type: 'keymap_changed'; payload: Record<string, unknown> }
  | { type: 'event_dropped'; payload: { event_type: string; session_id?: string } }
  | { type: 'client_prompt_requested'; payload: { call_id: string; prompt: Record<string, unknown> } }
  | { type: 'client_prompt_ended'; payload: { call_id: string; reason?: string } }
  | { type: 'client_perform_requested'; payload: { call_id: string; action: string; args?: unknown } }
  | { type: string; payload?: Record<string, unknown> }
