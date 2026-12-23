// Shapes returned by the kore v2 daemon backend (/api/v2/roster etc.).

export type SessionState = 'busy' | 'waiting' | 'idle' | 'dead' | 'dormant' | string
export type Provider = 'claude' | 'agy' | 'codex' | 'acp' | 'shell'
export type AgentProvider = Provider
export type SessionRuntime = 'native-pty'
export type SessionView = 'terminal'

export type BindingConfidence = 'hook' | 'fd' | 'cmdline' | 'correlated' | 'none'
export type TitleSource = 'user' | 'llm' | 'first_prompt' | 'cwd'

export interface Session {
  name: string
  node_ip: string
  state: SessionState
  state_since?: number // epoch secs this idle/busy stretch began (from the hook record)
  state_detail?: string
  writable: boolean
  protected?: boolean
  write_block?: string
  is_self?: boolean
  job_name?: string
  gpus?: number
  role?: string
  cwd?: string // create-time value from the registry (often stale); prefer live_cwd
  summary?: string
  // live native-pty introspection facts
  panes?: number // number of panes
  command?: string // current command (e.g. "claude", "vim")
  title?: string // terminal title
  live_cwd?: string // PTY current directory (fresh, unlike cwd)
  detected_provider?: Provider | string // live detected AI agent provider or "shell"
  fg_process?: string // live foreground executable basename (e.g. "claude", "nvim", "zsh")
  fg_pid?: number | null // live foreground PID
  bound_session_id?: string // exact bound agent conversation/session ID
  bound_transcript_path?: string // validated on-node transcript path
  binding_confidence?: BindingConfidence | string
  binding_source?: string
  binding_verified?: boolean
  first_prompt?: string // clean truncated first user utterance sent to the bound agent
  generated_title?: string // LLM or provider-native generated display title
  title_source?: TitleSource | string
  entity_id?: string
  // multi-agent / native-pty metadata
  provider?: Provider | string
  runtime?: 'native-pty' | string
  default_view?: 'terminal'
  provider_session_id?: string
  pane_id?: string
  ephemeral?: boolean
  // immortal dormant session metadata
  dormant?: boolean
  resume_capable?: boolean
  // OSC 7501 structured program status from kore-pty / libghostty-vt
  program_status?: ProgramStatusSnapshot | null
}

export interface ProgramStatusRecord {
  id: string
  state?: 'working' | 'blocked' | 'done' | 'error' | 'idle' | string
  kind?: 'permission' | 'question' | 'auth' | string
  progress?: number | null
  app?: string
  title?: string
  msg?: string
  updated_at?: number
  priority?: number
}

export interface ProgramStatusSnapshot {
  activity?: 'working' | 'blocked' | 'done' | 'error' | 'idle' | string
  focused_record_id?: string
  records?: ProgramStatusRecord[]
}

export interface NodeInfo {
  node_ip: string
  self: boolean
  hostname: string
  agent_started?: number // client agent process start epoch; changes when it restarts
  pid?: number
}

export interface Labels {
  nodes: Record<string, { name?: string; icon?: string }>
  sessions: Record<string, { name?: string; icon?: string }>
}

export interface Roster {
  ok: boolean
  sessions: Session[]
  nodes: NodeInfo[]
  prefix: string
  version?: string
  labels?: Labels
  stale?: boolean
  error?: string
  fetched_at?: number
  session_count?: number
  unreachable_nodes?: string[]
}
