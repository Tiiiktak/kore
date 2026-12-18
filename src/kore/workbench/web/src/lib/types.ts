// Shapes returned by the kore v2 daemon backend (/api/v2/roster etc.).

export type SessionState = 'busy' | 'waiting' | 'idle' | 'tmux_only' | 'dead' | 'dormant' | string
export type Provider = 'claude' | 'agy' | 'codex' | 'acp' | 'shell'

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
  // live tmux / native-pty introspection facts (Contract v42)
  windows?: number // number of tmux windows in the session
  panes?: number // number of panes in the active window
  command?: string // active pane's current command (e.g. "claude", "vim")
  title?: string // active pane title
  live_cwd?: string // active pane/PTY current directory (fresh, unlike cwd)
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
  // multi-agent / structured chat metadata
  provider?: Provider | string
  runtime?: 'tmux' | 'structured' | 'native-pty' | string
  default_view?: 'terminal' | 'chat'
  provider_session_id?: string
  has_transcript?: boolean
  chat_capable?: boolean
  pane_id?: string
  ephemeral?: boolean
  // immortal dormant session metadata
  dormant?: boolean
  resume_capable?: boolean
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
