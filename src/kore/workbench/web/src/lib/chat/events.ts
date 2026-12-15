// TypeScript types for Kore's ChatEvent v1 protocol and related session metadata.

import type { InteractionMode, ResponseCapability, RuntimeMode } from '@/lib/contracts.generated'

export type AgentProvider = 'claude' | 'agy' | 'codex' | 'acp' | 'shell'
export type SessionRuntime = 'tmux' | 'structured' | 'native-pty'
export type SessionView = 'terminal' | 'chat'

export interface ChatAttachmentPayload {
  type: 'image' | 'file'
  path: string
  name?: string
  mime_type?: string
  size?: number
}

export interface ChatModelInfo {
  id: string
  label?: string
  description?: string
  efforts?: string[]
}

export interface ChatEventBase {
  v: 1
  id: string
  seq: number
  ts: number
  session_id: string
  provider?: string
}

export interface MediaAttachment {
  mime_type: string
  uri?: string
  data_url?: string
  path?: string
  label?: string
}

export interface WebResultLink {
  title: string
  url: string
  snippet?: string
}

export interface StructuredDiffHunk {
  old_start: number
  old_lines: number
  new_start: number
  new_lines: number
  lines: string[]
}

export interface UserMessageEvent extends ChatEventBase {
  type: 'user_message'
  text: string
  attachments?: Array<Record<string, unknown>>
  media?: MediaAttachment[]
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
  mcp_server?: string
}

export interface ToolResultEvent extends ChatEventBase {
  type: 'tool_result'
  tool_id: string
  name?: string
  output: unknown
  is_error?: boolean
  truncated?: boolean
  duration_ms?: number
  exit_code?: number
  media?: MediaAttachment[]
  web_results?: WebResultLink[]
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
  feedback?: string
  subject?: 'tool' | 'plan'
  plan_path?: string
  plan_text?: string
  response_capability?: ResponseCapability
}

export interface FileChangeEvent extends ChatEventBase {
  type: 'file_change'
  path: string
  diff: string
  kind?: 'create' | 'edit' | 'delete'
  hunks?: StructuredDiffHunk[]
  tool_id?: string
  is_artifact?: boolean
  artifact_summary?: string
}

export interface UsageEvent extends ChatEventBase {
  type: 'usage'
  input_tokens: number
  output_tokens: number
  cache_read_tokens?: number
  cache_write_tokens?: number
  cache_creation_tokens?: number
  context_tokens?: number
  context_window?: number
  context_pct?: number | null
  model?: string
  cost_usd?: number
}

export interface StatusEvent extends ChatEventBase {
  type: 'status'
  state: string
  detail?: string
  runtime_mode?: RuntimeMode | string
  interaction_mode?: InteractionMode | string
  permission_mode?: string
  model?: string
  effort?: string
  service_tier?: string
  context_pct?: number | null
  available_modes?: string[]
}

export interface TurnEndEvent extends ChatEventBase {
  type: 'turn_end'
  stop_reason?: string
  message_id?: string
  duration_ms?: number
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
  parent_agent_id?: string
  tool_id?: string
  label: string
  agent_type?: string
  model?: string
  state: SubagentState | string
  description?: string
  summary?: string
  result?: string
  tokens?: number
  tool_uses?: number
  duration_ms?: number
  current_tool?: string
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
  | 'command_output'
  | 'scheduled_run'
  | 'usage_limit'
  | 'plan_mode'
  | 'system'

export interface NoticeEvent extends ChatEventBase {
  type: 'notice'
  kind: NoticeKind | string
  label: string
  detail?: string
  command?: string
  tokens_before?: number
  tokens_after?: number
  reset_at?: string
  retry_after_s?: number
  can_continue?: boolean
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
  request_id?: string
  questions: QuestionSpec[]
  answered?: boolean
  answer_text?: string
  response_capability?: ResponseCapability
}

export type AgentMessageSenderKind = 'subagent' | 'teammate' | 'parent' | 'system'

export interface AgentMessageEvent extends ChatEventBase {
  type: 'agent_message'
  sender_id?: string
  sender_label: string
  sender_kind: AgentMessageSenderKind | string
  target?: string
  direction?: 'inbound' | 'outbound'
  color?: string
  summary?: string
  text: string
  priority?: string
  has_transcript?: boolean
}

export interface PlanReviewEvent extends ChatEventBase {
  type: 'plan_review'
  tool_id?: string
  request_id?: string
  title?: string
  plan_path?: string
  plan_text: string
  status?: 'pending' | 'approved' | 'rejected' | 'presented' | string
  feedback?: string
  options?: PermissionOption[]
  response_capability?: ResponseCapability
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
  | AgentMessageEvent
  | PlanReviewEvent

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

export interface QueuedMessageItem {
  id: string
  session_key: string
  node_ip: string
  name: string
  pane?: string
  text: string
  mode: 'queue' | 'steer'
  position: number
  status: 'pending' | 'dispatching' | 'dispatched' | 'failed' | 'cancelled'
  error?: string
  created_at: number
  updated_at: number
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
  runtime_mode?: RuntimeMode | string
  interaction_mode?: InteractionMode | string
  model?: string
  effort?: string
  service_tier?: string
  available_modes?: string[]
  away?: ChatAwayInfo | null
  events: ChatEvent[]
  next_before_offset: number | null
  has_more: boolean
  end_offset: number
  inode: number
  size?: number
  store_seq?: number
  queue?: QueuedMessageItem[]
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
  runtime_mode?: RuntimeMode | string
  interaction_mode?: InteractionMode | string
  model?: string
  effort?: string
  service_tier?: string
  available_modes?: string[]
  away?: ChatAwayInfo | null
  events: ChatEvent[]
  offset: number
  inode: number
  size?: number
  compacted?: boolean
  store_seq?: number
  queue?: QueuedMessageItem[]
  error?: string
}

export interface ChatModelsResponse {
  ok: boolean
  models?: Array<string | ChatModelInfo>
  current_model?: string
  current_effort?: string
  service_tier?: string
  runtime_mode?: RuntimeMode | string
  interaction_mode?: InteractionMode | string
  available_modes?: string[]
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
