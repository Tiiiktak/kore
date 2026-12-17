// The one read/write client against the kore board, ported from the old board's apiGet/kPost.
// Auth: reads send Authorization: Bearer <token> (server also accepts ?token=), writes REQUIRE
// the Bearer header (never ?token=). Token comes from the page URL ?token=, same as before.

import { withBase } from '@/lib/base'

export const TOKEN = new URLSearchParams(location.search).get('token') || ''

// Every board request is root-relative; withBase() keeps it under a reverse-proxy sub-path.
const kfetch = (path: string, init?: RequestInit) => fetch(withBase(path), init)

const authHeaders = (): Record<string, string> =>
  TOKEN ? { Authorization: 'Bearer ' + TOKEN } : {}

export async function apiGet<T = unknown>(path: string): Promise<T> {
  const r = await kfetch(path, { cache: 'no-store', headers: authHeaders() })
  const d = await r.json().catch(() => ({ error: 'HTTP ' + r.status }))
  if (!r.ok) throw new Error((d as any).refused || (d as any).error || 'HTTP ' + r.status)
  return d as T
}

// The live tmux prefix (from the roster). Writes must name their target with a `confirm` that
// equals `<verb>:<node_ip>:<full_name>`, and full_name prefixes the name iff not already
// prefixed (koreops.full_name). Defaults to 'kore-'; set from the roster so it can't drift.
let korePrefix = 'kore-'
export const setKorePrefix = (p?: string) => {
  if (p) korePrefix = p
}
const fullName = (name: string) => (!name ? '' : name.startsWith(korePrefix) ? name : korePrefix + name)

// Writes: POST /api/kore/<verb> with a Bearer header and a `confirm` that names the target.
export async function kPost<T = unknown>(
  verb: string,
  body: Record<string, unknown>,
): Promise<T> {
  const confirm =
    typeof body.node_ip === 'string' && typeof body.name === 'string'
      ? `${verb}:${body.node_ip}:${fullName(body.name)}`
      : undefined
  const r = await kfetch('/api/kore/' + verb, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify(confirm !== undefined ? { ...body, confirm } : body),
  })
  const d = await r.json().catch(() => ({ error: 'HTTP ' + r.status }))
  if (!r.ok) throw new Error((d as any).refused || (d as any).error || 'HTTP ' + r.status)
  return d as T
}

// Promote an ephemeral native-pty scratch terminal into a persistent sidebar session.
export async function kPtyPromote(
  nodeIp: string,
  name: string,
): Promise<{ ok: boolean; node_ip: string; name: string }> {
  const confirm = `pty-promote:${nodeIp}:${fullName(name)}`
  const r = await kfetch('/api/kore/pty/promote', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify({ node_ip: nodeIp, name, confirm }),
  })
  const d = await r.json().catch(() => ({ error: 'HTTP ' + r.status }))
  if (!r.ok) throw new Error((d as any).refused || (d as any).error || 'HTTP ' + r.status)
  return d as { ok: boolean; node_ip: string; name: string }
}

// ---- file-browser writes (Phase 2) -----------------------------------------------------
// A separate door from kPost: the target is a PATH, not a tmux session, so the server keys
// `confirm` and the audit by path. `op` is the URL route (upload is the chunked `put`).
export type FsWriteOp = 'mkdir' | 'rename' | 'delete' | 'upload'

export async function kFsWrite<T = unknown>(
  op: FsWriteOp,
  body: { node_ip: string; path: string } & Record<string, unknown>,
): Promise<T> {
  const confirm = `fs-${op}:${body.node_ip}:${body.path}`
  const r = await kfetch('/api/kore/fs/' + op, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify({ ...body, confirm }),
  })
  const d = await r.json().catch(() => ({ error: 'HTTP ' + r.status }))
  if (!r.ok) throw new Error((d as any).refused || (d as any).error || 'HTTP ' + r.status)
  return d as T
}

// ---- file-browser reads (directory navigation) ----------------------------------------
// Shared read helpers over the node's fs endpoints (path policy enforced node-side after
// realpath): roots = $HOME + each session's live cwd; list returns a dir's entries.
export interface FsEntry {
  name: string
  kind: 'dir' | 'file' | 'link' | 'other'
}
export interface FsRoot {
  label: string
  path: string
}
// cwdPick=true widens the browsable roots to the node's cwd_roots (the range a new session's
// cwd may use), for the new-session directory picker. The file manager omits it, keeping its
// tighter sandbox (session cwds + $HOME).
export const kFsRoots = (nodeIp: string, cwdPick = false) =>
  apiGet<{ ok: boolean; roots?: FsRoot[]; error?: string }>(
    '/api/kore/fs/roots?node_ip=' + encodeURIComponent(nodeIp) + (cwdPick ? '&cwd=1' : ''),
  )
export interface FsSearchItem {
  path: string
  rel: string
  name: string
  kind: 'dir' | 'file' | 'link' | 'other'
}

export const kFsSearch = (nodeIp: string, root: string, query: string, limit = 30) =>
  apiGet<{ ok: boolean; items?: FsSearchItem[]; error?: string }>(
    '/api/kore/fs/search?node_ip=' +
      encodeURIComponent(nodeIp) +
      '&root=' +
      encodeURIComponent(root) +
      '&q=' +
      encodeURIComponent(query) +
      '&limit=' +
      limit,
  )

export const kFsList = (nodeIp: string, path: string, hidden = false, cwdPick = false) =>
  apiGet<{ ok: boolean; entries?: FsEntry[]; error?: string }>(
    '/api/kore/fs/list?node_ip=' +
      encodeURIComponent(nodeIp) +
      '&path=' +
      encodeURIComponent(path) +
      (hidden ? '&hidden=1' : '') +
      (cwdPick ? '&cwd=1' : ''),
  )

export interface ReadBResp {
  ok: boolean
  data: string // base64 of this range
  len: number
  size: number
  offset: number
  eof: boolean
  error?: string
}

// One byte range of a file as base64. The caller loops on offset to pull any size.
export async function kFsReadB(
  nodeIp: string,
  path: string,
  offset: number,
  len: number,
): Promise<ReadBResp> {
  const qs =
    'node_ip=' +
    encodeURIComponent(nodeIp) +
    '&path=' +
    encodeURIComponent(path) +
    '&offset=' +
    offset +
    '&len=' +
    len
  return apiGet<ReadBResp>('/api/kore/fs/readb?' + qs)
}

// ---- version + node lifecycle (production ops) -----------------------------------------
export interface LatestResp {
  ok: boolean
  current: string
  latest: string
  outdated: boolean
  source?: string
  error?: string
}

// Installed build vs. newest release on the remote. `force` re-checks past the server cache.
export const kLatest = (force = false): Promise<LatestResp> =>
  apiGet<LatestResp>('/api/kore/latest' + (force ? '?force=1' : ''))

// A node lifecycle action. target 'server' acts on this board (confirm `server-<action>`);
// target 'node' acts on a client (confirm `node-<action>:<node_ip>`, node_ip required). The
// command is built server-side; we only name the target. May return 'dispatched' as the agent
// is replaced mid-call — the caller then polls the roster for the node to come back.
export async function kNode<T = unknown>(
  target: 'server' | 'node',
  action: 'restart' | 'upgrade',
  opts: { node_ip?: string; version?: string } = {},
): Promise<T> {
  const confirm = target === 'server' ? `server-${action}` : `node-${action}:${opts.node_ip ?? ''}`
  const r = await kfetch(`/api/kore/${target}/${action}`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify({ ...opts, confirm }),
  })
  const d = await r.json().catch(() => ({ error: 'HTTP ' + r.status }))
  if (!r.ok) throw new Error((d as any).refused || (d as any).error || 'HTTP ' + r.status)
  return d as T
}

// ---- per-node system metrics (overview monitoring) -------------------------------------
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
export interface SysinfoResp {
  ok: boolean
  at: number
  nodes: Record<string, NodeMetrics>
}

export const kSysinfo = (force = false): Promise<SysinfoResp> =>
  apiGet<SysinfoResp>('/api/kore/sysinfo' + (force ? '?force=1' : ''))

// ---- platform config (the upgrade proxy + Agent profiles + notifications + remote) -----
import type { AgentProfile } from '@/lib/agents'

export type NotificationChannelKind =
  | 'infoflow'
  | 'feishu'
  | 'dingtalk'
  | 'bark'
  | 'ntfy'
  | 'webhook'

export interface NotificationChannel {
  id: string
  name: string
  kind: NotificationChannelKind
  enabled: boolean
  url: string
  secret?: string
  group_id?: string
}

export interface NotificationConfig {
  enabled: boolean
  events: { waiting: boolean; done: boolean; error: boolean }
  cooldown_s: number
  quiet_hours: string
  external_url: string
  channels: NotificationChannel[]
}

export interface NotificationReceipt {
  id: string
  name: string
  kind: string
  ok: boolean
  status: number
  error: string
  latency_ms: number
  ts: number
  event?: string
  title?: string
  session?: string
}

export type RemoteTunnelMode = 'custom_url' | 'ssh_reverse' | 'cloudflared' | 'tailscale'

export interface RemoteAccessConfig {
  mode: RemoteTunnelMode
  custom_url: string
  ssh_target: string
  ssh_port: number
  ssh_remote_bind: string
  ssh_remote_port: number
  ssh_identity_file: string
  ssh_public_url: string
  auto_start: boolean
}

export interface RemoteStatusResp {
  ok: boolean
  local_port: number
  lan_url: string
  effective_url: string
  mode: RemoteTunnelMode
  state: 'stopped' | 'starting' | 'running' | 'configured' | 'error'
  public_url: string
  pid: number | null
  started_at: number
  error: string
  logs: string[]
  tools: { ssh: boolean; cloudflared: boolean; tailscale: boolean; frpc: boolean }
  config: RemoteAccessConfig
}

export interface RemotePairResp {
  ok: boolean
  code: string
  expires_at: number
  ttl_s: number
  pair_url: string
  lan_pair_url: string
  base_url: string
}

export interface KoreConfig {
  upgrade_proxy: string
  no_proxy: string
  sysinfo_gpu: string // "1" = overview metrics also query nvidia-smi
  agent_profiles?: AgentProfile[]
  notifications?: NotificationConfig
  remote_access?: RemoteAccessConfig
}

export const kConfigGet = (): Promise<{ ok: boolean; config: KoreConfig }> =>
  apiGet('/api/kore/config')

export async function kConfigSet(updates: Partial<KoreConfig>): Promise<KoreConfig> {
  const r = await kfetch('/api/kore/config', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify(updates),
  })
  const d = await r.json().catch(() => ({ error: 'HTTP ' + r.status }))
  if (!r.ok) throw new Error((d as any).refused || (d as any).error || 'HTTP ' + r.status)
  return (d as any).config as KoreConfig
}

export const kNotifyHistory = (): Promise<{
  ok: boolean
  history: NotificationReceipt[]
  config: NotificationConfig
}> => apiGet('/api/kore/notify/history')

export async function kNotifyTest(opts: {
  channel_id?: string
  config?: NotificationConfig
} = {}): Promise<{ ok: boolean; results: NotificationReceipt[]; history: NotificationReceipt[]; error?: string }> {
  const r = await kfetch('/api/kore/notify/test', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify(opts),
  })
  const d = await r.json().catch(() => ({ error: 'HTTP ' + r.status }))
  if (!r.ok) throw new Error((d as any).refused || (d as any).error || 'HTTP ' + r.status)
  return d as { ok: boolean; results: NotificationReceipt[]; history: NotificationReceipt[]; error?: string }
}

export const kRemoteStatus = (): Promise<RemoteStatusResp> => apiGet('/api/kore/remote/status')

async function remotePost<T>(path: string, body: unknown = {}): Promise<T> {
  const r = await kfetch(path, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify(body),
  })
  const d = await r.json().catch(() => ({ error: 'HTTP ' + r.status }))
  if (!r.ok) throw new Error((d as any).refused || (d as any).error || 'HTTP ' + r.status)
  return d as T
}

export const kRemoteConfig = (cfg: Partial<RemoteAccessConfig>) =>
  remotePost<RemoteStatusResp>('/api/kore/remote/config', cfg)

export const kRemoteStart = (cfg?: Partial<RemoteAccessConfig>) =>
  remotePost<RemoteStatusResp>('/api/kore/remote/start', cfg ?? {})

export const kRemoteStop = () => remotePost<RemoteStatusResp>('/api/kore/remote/stop', {})

export const kRemotePair = (ttl_s = 300) =>
  remotePost<RemotePairResp>('/api/kore/remote/pair', { ttl_s })

// Token appended for transports that cannot set a header (EventSource / WebSocket).
export const withToken = (path: string): string =>
  TOKEN ? path + (path.includes('?') ? '&' : '?') + 'token=' + encodeURIComponent(TOKEN) : path

// Update custom or generated session title — POST /api/kore/session/title.
export async function kUpdateSessionTitle(
  nodeIp: string,
  name: string,
  title: string,
  source: 'user' | 'llm' = 'user',
): Promise<{ ok: boolean; node_ip?: string; name?: string; title?: string; title_source?: string }> {
  const targetName = fullName(name)
  const confirm = `session-title:${nodeIp}:${targetName}`
  const r = await kfetch('/api/kore/session/title', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify({ node_ip: nodeIp, name: targetName, title, source, confirm }),
  })
  const d = await r.json().catch(() => ({ error: 'HTTP ' + r.status }))
  if (!r.ok) throw new Error((d as any).refused || (d as any).error || 'HTTP ' + r.status)
  return d as { ok: boolean; node_ip?: string; name?: string; title?: string; title_source?: string }
}

// Display label (rename) for a node or session — POST /api/labels. Empty name clears it.
export async function setLabel(kind: 'node' | 'session', key: string, name: string): Promise<void> {
  const r = await kfetch('/api/labels', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify({ kind, key, name, icon: '' }),
  })
  if (!r.ok) {
    const d = await r.json().catch(() => ({}))
    throw new Error((d as any).error || 'HTTP ' + r.status)
  }
}

// ---- share links (owner side: board token) ---------------------------------------------
export type ShareScope = 'read' | 'chat'
export type ShareMode = 'both' | 'chat' | 'terminal'
export type ShareView = 'chat' | 'terminal'
export interface Share {
  id: string
  node_ip: string
  name: string
  scope: ShareScope
  mode?: ShareMode
  default_view?: ShareView
  label: string
  created_at: number
  expires_at: number
  token?: string // only in the create response, shown once
}

export const kSharesList = (nodeIp: string, name: string): Promise<{ ok: boolean; shares: Share[] }> =>
  apiGet(`/api/kore/shares?node_ip=${encodeURIComponent(nodeIp)}&name=${encodeURIComponent(name)}`)

async function sharePost<T>(path: string, body: unknown): Promise<T> {
  const r = await kfetch(path, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify(body),
  })
  const d = await r.json().catch(() => ({ error: 'HTTP ' + r.status }))
  if (!r.ok) throw new Error((d as any).refused || (d as any).error || 'HTTP ' + r.status)
  return d as T
}

export const kShareCreate = (b: {
  node_ip: string
  name: string
  scope: ShareScope
  ttl_s: number
  label?: string
  mode?: ShareMode
  default_view?: ShareView
}) => sharePost<{ ok: boolean; share: Share }>('/api/kore/shares', b).then((d) => d.share)

export const kShareRevoke = (id: string) => sharePost<{ ok: boolean }>('/api/kore/shares/revoke', { id })

// ---- REX Parity v3 REST endpoints (§5 of docs/rex-wire-contract.md) --------------------

export type ActivityState = 'blocked' | 'error' | 'done' | 'working' | 'idle'
export type ActivityBlockedKind = 'permission' | 'question' | 'auth'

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

export interface PortInfo {
  port: number
  host: string
  process: string
  pid?: number
}

export interface TunnelRecord {
  tunnel_id: string
  node_ip: string
  direction: 'L' | 'R'
  bind_host: string
  bind_port: number
  target_host: string
  target_port: number
  state: 'active' | 'away' | 'orphaned' | 'stopped'
  created_at: number
  ephemeral_oauth?: boolean
}

export interface UiPromptOption {
  value: string
  label: string
  desc?: string
}

export interface UiPromptFrame {
  prompt_id: string
  mode: 'input' | 'pick' | 'confirm'
  title: string
  placeholder?: string
  options?: UiPromptOption[]
  default_value?: string
  timeout_s?: number
  session_key?: string
  received_at?: number
}

export interface LayoutSyncPayload {
  workspaces?: Record<string, unknown>
  workspaceOrder?: string[]
  activeWorkspaceId?: string
  dockPosition?: 'left' | 'right' | 'top' | 'bottom'
  chromeVisibility?: 'always' | 'hover' | 'hidden'
  paneHeaderVisibility?: 'always' | 'hover' | 'hidden'
  density?: 'comfortable' | 'compact'
  fillProgramColors?: 'off' | 'auto' | 'always'
  fillIncludeHeader?: boolean
  themeId?: string
  keybindings?: Record<string, string>
  terminalSettings?: Record<string, unknown>
  pausedHosts?: string[]
}

async function rexPost<T>(path: string, body: unknown = {}): Promise<T> {
  const r = await kfetch(path, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify(body),
  })
  const d = await r.json().catch(() => ({ error: 'HTTP ' + r.status }))
  if (!r.ok) throw new Error((d as any).refused || (d as any).error || 'HTTP ' + r.status)
  return d as T
}

export const kLayoutGet = (profile = 'default') =>
  apiGet<{ ok: boolean; revision: number; payload: LayoutSyncPayload | null }>(
    `/api/kore/layout?profile=${encodeURIComponent(profile)}`,
  )

export const kLayoutSave = (
  payload: LayoutSyncPayload,
  revision: number,
  profile = 'default',
  clientId?: string,
) =>
  rexPost<{ ok: boolean; revision: number }>('/api/kore/layout', {
    profile,
    revision,
    payload,
    ...(clientId ? { client_id: clientId } : {}),
  })

export const kPortsList = (nodeIp?: string) =>
  apiGet<{ ok: boolean; node_ip?: string; ports?: PortInfo[]; error?: string }>(
    '/api/kore/ports' + (nodeIp ? `?node_ip=${encodeURIComponent(nodeIp)}` : ''),
  )

export const kTunnelsList = () =>
  apiGet<{ ok: boolean; tunnels?: TunnelRecord[]; error?: string }>('/api/kore/tunnels')

export const kTunnelCreate = (spec: {
  node_ip: string
  direction: 'L' | 'R'
  bind_port: number
  target_host: string
  target_port: number
}) =>
  rexPost<{ ok: boolean; tunnel?: TunnelRecord; error?: string }>('/api/kore/tunnels', {
    action: 'create',
    ...spec,
  })

export const kTunnelClose = (tunnelId: string) =>
  rexPost<{ ok: boolean; error?: string }>('/api/kore/tunnels', {
    action: 'close',
    tunnel_id: tunnelId,
  })

export const kUndoCloseList = () =>
  apiGet<{ ok: boolean; entries?: UndoableEntry[] }>('/api/kore/undo-close')

export const kUndoCloseSoftClose = (nodeIp: string, name: string, undoableForSecs = 60) =>
  rexPost<{ ok: boolean; entry?: UndoableEntry; error?: string }>('/api/kore/undo-close', {
    action: 'close',
    node_ip: nodeIp,
    name: fullName(name),
    undoable_for_secs: undoableForSecs,
    confirm: `undo-close:${nodeIp}:${fullName(name)}`,
  })

export const kUndoCloseRestore = (undoId: string) =>
  rexPost<{ ok: boolean; session?: Record<string, unknown>; error?: string }>(
    '/api/kore/undo-close',
    { action: 'restore', undo_id: undoId },
  )

export const kActivityList = () =>
  apiGet<{ ok: boolean; records?: ActivityRecord[] }>('/api/kore/activity')

export const kActivityAction = (
  action: 'ack' | 'clear' | 'mute' | 'unmute' | 'mark_unread',
  sessionKey: string,
  extra?: string | { id?: string; muted?: boolean; unread?: boolean },
) => {
  const fields = typeof extra === 'string' ? (extra ? { id: extra } : {}) : (extra ?? {})
  return rexPost<{ ok: boolean }>('/api/kore/activity', {
    action,
    session_key: sessionKey,
    ...fields,
  })
}

export const kUiPromptReply = (promptId: string, value: string, cancelled = false) =>
  rexPost<{ ok: boolean }>('/api/kore/ui-prompt', {
    action: 'reply',
    prompt_id: promptId,
    value,
    cancelled,
  })

export const kOpenUrl = (nodeIp: string, session: string, url: string) =>
  rexPost<{ ok: boolean; tunnel_id?: string; open_url?: string }>('/api/kore/open-url', {
    node_ip: nodeIp,
    session,
    url,
  })

export const kAudioGet = () =>
  apiGet<{ ok: boolean; enabled: boolean; codec?: string }>('/api/kore/audio')

export const kAudioSet = (enabled: boolean, codec = 'pcm16k_mono') =>
  rexPost<{ ok: boolean; enabled: boolean; codec?: string }>('/api/kore/audio', {
    enabled,
    codec,
  })

export const kHostPause = (nodeIp: string, action: 'suspend' | 'resume') =>
  rexPost<{ ok: boolean; node_ip?: string; suspended?: boolean; error?: string }>(
    '/api/kore/host/pause',
    { node_ip: nodeIp, action },
  )

/** Validate that a URL uses strictly http: or https: scheme (rejects javascript:, data:, file:). */
export function safeHttpUrl(raw: string | null | undefined): string | null {
  if (!raw || typeof raw !== 'string') return null
  const trimmed = raw.trim()
  if (!trimmed) return null
  try {
    const parsed = new URL(trimmed)
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return null
    return parsed.href
  } catch {
    return null
  }
}

export const kApiHelp = () =>
  apiGet<{
    ok: boolean
    protocol_version: number
    version: string
    endpoints?: Array<{ method: string; path: string; summary: string }>
  }>('/api/help')
