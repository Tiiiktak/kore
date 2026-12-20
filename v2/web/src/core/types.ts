export interface HostNode {
  node_ip: string
  self?: boolean
  hostname?: string
  agent_started?: number
  pid?: number
}

export type SessionState = 'idle' | 'busy' | 'waiting' | 'done' | 'dormant' | 'exited'

export interface SessionBlock {
  name: string
  node_ip: string
  entity_id: string
  state: SessionState
  state_since?: number
  writable: boolean
  cwd: string
  live_cwd?: string
  summary?: string
  title?: string
  command?: string
  provider?: string
  detected_provider?: string
  fg_process?: string
  fg_pid?: number
  first_prompt?: string
  generated_title?: string
  title_source?: string
  ephemeral?: boolean
  dormant?: boolean
}

export interface LabelEntry {
  name: string
  icon?: string
}

export interface LabelsMap {
  nodes: Record<string, LabelEntry>
  sessions: Record<string, LabelEntry>
}

export interface RosterData {
  ok: boolean
  sessions: SessionBlock[]
  nodes: HostNode[]
  prefix: string
  version: string
  labels: LabelsMap
  stale?: boolean
  fetched_at?: number
  unreachable_nodes?: string[]
}

export interface GpuMetric {
  util: number
  mem_used: number
  mem_total: number
}

export interface NodeMetrics {
  load1?: number
  load5?: number
  load15?: number
  cpus?: number
  mem_total_kb?: number
  mem_avail_kb?: number
  disk_used_kb?: number
  disk_total_kb?: number
  gpus?: GpuMetric[]
  kore_version?: string
}

export type ServerSplitNode =
  | { type: 'leaf'; block_id: string }
  | {
      type: 'split'
      id: string
      dir: 'row' | 'col'
      ratio: number
      a: ServerSplitNode
      b: ServerSplitNode
    }

export interface ServerLayoutTree {
  revision: number
  root: ServerSplitNode | null
  focused_block: string | null
  zoomed_block: string | null
}

export type PaneTab =
  | {
      id: string
      kind: 'terminal'
      node_ip: string
      name: string
      entity_id?: string
      cwd?: string
      label?: string
      provider?: string
      ephemeral?: boolean
    }
  | {
      id: string
      kind: 'files'
      node_ip: string
      root: string
      path: string
      selectedFile?: string
    }
  | {
      id: string
      kind: 'browser'
      node_ip?: string
      url: string
    }
  | {
      id: string
      kind: 'overview'
    }

export type UiSplitNode =
  | { type: 'pane'; paneId: string }
  | {
      type: 'split'
      id: string
      dir: 'row' | 'col'
      ratio: number
      a: UiSplitNode
      b: UiSplitNode
    }

export interface Workspace {
  id: string
  title?: string
  node_ip: string
  cwd: string
  pinned?: boolean
  root: UiSplitNode
  panes: Record<string, PaneTab>
  focusedPaneId: string
  zoomedPaneId: string | null
  updatedAt: number
}

export interface ServerProfile {
  id: string
  name: string
  baseUrl: string
  token: string
  relayUrl?: string
  hostId?: string
  tlsFingerprint?: string
  lastUsedAt: number
}

export type DensityMode = 'comfortable' | 'compact'
export type CursorStyle = 'block' | 'bar' | 'underline'

export interface AppPrefs {
  theme: 'dark' | 'light'
  density: DensityMode
  fontSize: number
  fontFamily: string
  scrollback: number
  cursorStyle: CursorStyle
  mobileReflow: boolean
  soundEnabled: boolean
  defaultNodeIp: string
  defaultCwd: string
  sidebarGroupBy: 'workspace' | 'activity' | 'project' | 'node'
}

export interface SavedProject {
  key: string
  node_ip: string
  cwd: string
  alias?: string
  pinned?: boolean
}

export interface SyncedAppState {
  version: 2
  workspaces: Workspace[]
  activeWorkspaceId: string | null
  savedProjects: SavedProject[]
  prefs: AppPrefs
  seenSeqs: Record<string, number>
  recentDirs: Record<string, string[]>
}

export interface TermCacheEntry {
  key: string
  cols: number
  rows: number
  cx: number
  cy: number
  modeBits: number
  viewportAnsi: string
  scrollbackLines: number
  updatedAt: number
}

export interface TunnelInfo {
  id: string
  listen_port: number
  target_host: string
  target_port: number
  node_ip: string
  active: boolean
  bytes_tx: number
  bytes_rx: number
  created_at: number
}

export interface PortInfo {
  port: number
  bind: string
  pid?: number
  process?: string
}

export interface FsEntry {
  name: string
  kind: 'dir' | 'file' | 'link' | 'other'
  size?: number
  mtime?: number
  target?: string
  broken?: boolean
}

export interface ActivityRecord {
  session_key: string
  node_ip: string
  name: string
  id: string
  state: 'blocked' | 'error' | 'done' | 'working' | 'idle'
  kind?: string
  progress?: number | null
  app?: string
  title?: string
  msg?: string
  priority: number
  updated_at: number
}

export interface ShareInfo {
  id: string
  node_ip: string
  name: string
  url: string
  created_at: number
  expires_at?: number
  revoked?: boolean
}

export type WsConnState = 'idle' | 'connecting' | 'open' | 'reconnecting' | 'offline'
