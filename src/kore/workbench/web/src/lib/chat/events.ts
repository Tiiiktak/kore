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
  cache_creation_tokens?: number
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

export type SubagentState = 'working' | 'completed' | 'failed' | 'stopped' | 'idle'

export interface SubagentUpdateEvent extends ChatEventBase {
  type: 'subagent_update'
  agent_id: string
  tool_id?: string
  label: string
  agent_type?: string
  model?: string
  state: SubagentState | string
  description?: string
  summary?: string
  result?: string
  tokens?: number
  duration_ms?: number
  has_transcript?: boolean
  color?: string
}

export type BackgroundTaskKind = 'shell' | 'agent' | 'monitor' | 'workflow'
export type BackgroundTaskState = 'working' | 'completed' | 'failed' | 'stopped'

export interface BackgroundTaskEvent extends ChatEventBase {
  type: 'background_task'
  task_id: string
  tool_id?: string
  kind: BackgroundTaskKind | string
  label: string
  state: BackgroundTaskState | string
  command?: string
  summary?: string
  output?: string
  output_file?: string
  exit_code?: number
  duration_ms?: number
}

export interface TaskListItem {
  id?: string
  content: string
  active_form?: string
  status: 'pending' | 'in_progress' | 'completed'
}

export interface TaskListEvent extends ChatEventBase {
  type: 'task_list'
  tasks: TaskListItem[]
  explanation?: string
}

export type NoticeKind =
  | 'compaction'
  | 'context_clear'
  | 'api_retry'
  | 'interrupted'
  | 'stop_hook'
  | 'system'

export interface NoticeEvent extends ChatEventBase {
  type: 'notice'
  kind: NoticeKind | string
  label: string
  detail?: string
  tokens_before?: number
  tokens_after?: number
  tone?: 'info' | 'warn' | 'error'
}

export interface QuestionOption {
  label: string
  description?: string
}

export interface QuestionSpec {
  header?: string
  question: string
  multi_select?: boolean
  options: QuestionOption[]
}

export interface QuestionEvent extends ChatEventBase {
  type: 'question'
  tool_id: string
  questions: QuestionSpec[]
  answered?: boolean
  answer_text?: string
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
  | SubagentUpdateEvent
  | BackgroundTaskEvent
  | TaskListEvent
  | NoticeEvent
  | QuestionEvent

export type ChatEventType = ChatEvent['type']

export interface SubagentSummary {
  agent_id: string
  name?: string
  label: string
  agent_type?: string
  description?: string
  model?: string
  color?: string
  team_name?: string
  state: SubagentState | string
  has_transcript: boolean
  updated_at?: number
  summary?: string
  tokens?: number
}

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
  binding_source?: string
  binding_verified?: boolean
  pane_id?: string
  session_title?: string
  context_tokens?: number
  subagents?: SubagentSummary[]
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
  binding_source?: string
  binding_verified?: boolean
  pane_id?: string
  session_title?: string
  context_tokens?: number
  subagents?: SubagentSummary[]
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

export interface SubagentHistoryResponse {
  ok: boolean
  provider?: string
  agent_id?: string
  session_id?: string
  events: ChatEvent[]
  next_before_offset: number | null
  has_more: boolean
  end_offset: number
  inode: number
  size?: number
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
