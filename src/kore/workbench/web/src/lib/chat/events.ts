// TypeScript types for Kore's ChatEvent v1 protocol and related session metadata.

export type AgentProvider = 'claude' | 'agy' | 'codex' | 'shell'
export type SessionRuntime = 'tmux' | 'structured' | 'native-pty'
export type SessionView = 'terminal' | 'chat'

export interface ChatEventBase {
  v: 1
  id: string
  seq: number
  ts: number
  session_id: string
  provider?: string
}

export interface UserMessageEvent extends ChatEventBase {
  type: 'user_message'
  text: string
  attachments?: Array<Record<string, unknown>>
}

export interface AssistantDeltaEvent extends ChatEventBase {
  type: 'assistant_delta'
  text: string
  message_id?: string
}

export interface AssistantMessageEvent extends ChatEventBase {
  type: 'assistant_message'
  text: string
  message_id?: string
  model?: string
}

export interface ThinkingEvent extends ChatEventBase {
  type: 'thinking'
  text: string
  delta?: boolean
  message_id?: string
}

export interface ToolStartEvent extends ChatEventBase {
  type: 'tool_start'
  tool_id: string
  name: string
  input: unknown
  summary?: string
}

export interface ToolResultEvent extends ChatEventBase {
  type: 'tool_result'
  tool_id: string
  name?: string
  output: unknown
  is_error?: boolean
  truncated?: boolean
}

export interface PermissionOption {
  id: string
  label: string
  kind?: string
}

export interface PermissionRequestEvent extends ChatEventBase {
  type: 'permission_request'
  request_id: string
  tool_name: string
  description: string
  options: Array<PermissionOption>
  resolved?: boolean
  decision?: string
}

export interface FileChangeEvent extends ChatEventBase {
  type: 'file_change'
  path: string
  diff: string
  kind?: 'create' | 'edit' | 'delete'
}

export interface UsageEvent extends ChatEventBase {
  type: 'usage'
  input_tokens: number
  output_tokens: number
  cache_read_tokens?: number
  cache_write_tokens?: number
  model?: string
  cost_usd?: number
}

export interface StatusEvent extends ChatEventBase {
  type: 'status'
  state: string
  detail?: string
}

export interface TurnEndEvent extends ChatEventBase {
  type: 'turn_end'
  stop_reason?: string
  message_id?: string
}

export interface ErrorEvent extends ChatEventBase {
  type: 'error'
  message: string
  code?: string
  recoverable?: boolean
}

export type ChatEvent =
  | UserMessageEvent
  | AssistantDeltaEvent
  | AssistantMessageEvent
  | ThinkingEvent
  | ToolStartEvent
  | ToolResultEvent
  | PermissionRequestEvent
  | FileChangeEvent
  | UsageEvent
  | StatusEvent
  | TurnEndEvent
  | ErrorEvent

export type ChatEventType = ChatEvent['type']

export interface ChatSpinnerInfo {
  verb: string
  meta?: string
}

export interface ChatPromptOption {
  n: string
  label: string
}

export interface ChatPromptScreen {
  question: string
  opts: ChatPromptOption[]
  detail?: string
  setup?: boolean
}

export interface ChatAwayInfo {
  cmd: string
  shell: boolean
}

export interface ChatHistoryResponse {
  ok: boolean
  provider?: string
  runtime?: string
  transcript_bound?: boolean
  provider_session_id?: string
  status?: string
  status_detail?: string
  spinner?: ChatSpinnerInfo | null
  terminal_draft?: string
  prompt_screen?: ChatPromptScreen | null
  context_pct?: number | null
  permission_mode?: string
  away?: ChatAwayInfo | null
  events: ChatEvent[]
  next_before_offset: number | null
  has_more: boolean
  end_offset: number
  inode: number
  size?: number
  error?: string
}

export interface ChatDeltaResponse {
  ok: boolean
  provider?: string
  runtime?: string
  transcript_bound?: boolean
  provider_session_id?: string
  status?: string
  status_detail?: string
  spinner?: ChatSpinnerInfo | null
  terminal_draft?: string
  prompt_screen?: ChatPromptScreen | null
  context_pct?: number | null
  permission_mode?: string
  away?: ChatAwayInfo | null
  events: ChatEvent[]
  offset: number
  inode: number
  size?: number
  compacted?: boolean
  error?: string
}

export interface ChatActionResponse {
  ok: boolean
  error?: string
  refused?: string
  name?: string
  runtime?: string
  session_id?: string
}
