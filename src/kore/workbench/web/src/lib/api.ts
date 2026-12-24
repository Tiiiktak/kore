// Native Kore v2 REST client (/api/v2/*) per PROTOCOL_V2.md.
// Auth: Bearer token via Authorization header (reads/downloads/WS also accept ?token=).

import { withBase } from '@/lib/base'
import type { AgentProfile } from '@/lib/agents'
import { normalizeRemoteStatus } from '@/lib/remote-status'

const TOKEN_STORAGE_KEY = 'kore.v082.token'

function readInitialToken(): string {
  if (typeof window === 'undefined') return ''
  try {
    const urlTok = new URLSearchParams(window.location.search).get('token')?.trim() || ''
    if (urlTok) {
      try {
        window.localStorage.setItem(TOKEN_STORAGE_KEY, urlTok)
      } catch {
        /* ignore storage restrictions */
      }
      return urlTok
    }
    return (window.localStorage.getItem(TOKEN_STORAGE_KEY) || '').trim()
  } catch {
    return ''
  }
}

export let TOKEN = readInitialToken()
let authRequired = false

export function isAuthRequired(): boolean {
  return authRequired
}

export function getToken(): string {
  return TOKEN
}

export function setToken(next: string): void {
  const cleaned = next.trim()
  TOKEN = cleaned
  if (cleaned) authRequired = false
  if (typeof window !== 'undefined') {
    try {
      if (cleaned) window.localStorage.setItem(TOKEN_STORAGE_KEY, cleaned)
      else window.localStorage.removeItem(TOKEN_STORAGE_KEY)
    } catch {
      /* ignore */
    }
    window.dispatchEvent(new CustomEvent('kore:auth-updated', { detail: { hasToken: Boolean(cleaned) } }))
  }
}

export function clearToken(): void {
  setToken('')
}

function notifyAuthRequired(status: number): void {
  if (status === 401) {
    authRequired = true
    if (typeof window !== 'undefined') {
      window.dispatchEvent(new CustomEvent('kore:auth-required'))
    }
  } else if (status >= 200 && status < 300) {
    authRequired = false
  }
}

const kfetch = (path: string, init?: RequestInit) => fetch(withBase(path), init)

const authHeaders = (): Record<string, string> =>
  TOKEN ? { Authorization: 'Bearer ' + TOKEN } : {}

export async function apiGet<T = unknown>(path: string): Promise<T> {
  const r = await kfetch(path, { cache: 'no-store', headers: authHeaders() })
  notifyAuthRequired(r.status)
  const d = await r.json().catch(() => ({ error: 'HTTP ' + r.status }))
  if (!r.ok) throw new Error((d as any).refused || (d as any).error || 'HTTP ' + r.status)
  return d as T
}

async function v2Post<T = unknown>(path: string, body: unknown = {}): Promise<T> {
  const r = await kfetch(path, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify(body),
  })
  notifyAuthRequired(r.status)
  const d = await r.json().catch(() => ({ error: 'HTTP ' + r.status }))
  if (!r.ok) throw new Error((d as any).refused || (d as any).error || 'HTTP ' + r.status)
  return d as T
}

export async function kV21Call<T = Record<string, unknown>>(
  method: string,
  params: Record<string, unknown> = {},
): Promise<T> {
  return v2Post<T>(`/api/v2/call/${encodeURIComponent(method)}`, params)
}

let korePrefix = 'kore-'
export const setKorePrefix = (p?: string) => {
  if (p) korePrefix = p
}
const fullName = (name: string) => (!name ? '' : name.startsWith(korePrefix) ? name : korePrefix + name)

// ---- Blocks (Terminals): /api/v2/blocks* -----------------------------------------------

export const kBlockCreate = <T = Record<string, unknown>>(body: Record<string, unknown>) =>
  v2Post<T>('/api/v2/blocks', body)

export const kBlockKill = (nodeIp: string, name: string) =>
  v2Post<{ ok: boolean; error?: string }>('/api/v2/blocks/kill', {
    node_ip: nodeIp,
    name,
  })

export const kBlockWake = (nodeIp: string, name: string) =>
  v2Post<{ ok: boolean; error?: string }>('/api/v2/blocks/wake', {
    node_ip: nodeIp,
    name,
  })

export const kBlockPromote = (nodeIp: string, name: string) =>
  v2Post<{ ok: boolean; node_ip?: string; name?: string; error?: string }>('/api/v2/blocks/promote', {
    node_ip: nodeIp,
    name,
  })

export const kPtyPromote = kBlockPromote

export const kBlockInput = <T = { ok: boolean; error?: string }>(body: {
  node_ip?: string
  name: string
  data?: string
  text?: string
  data_b64?: string
  hex?: string
  enter?: boolean
  window?: number
  pane?: number
}) => v2Post<T>('/api/v2/blocks/input', body)

export const kBlockResize = <
  T = { ok: boolean; cols?: number; rows?: number; size?: { cols: number; rows: number }; error?: string },
>(body: {
  node_ip?: string
  name: string
  cols: number
  rows: number
  pixel_w?: number
  pixel_h?: number
  auto?: boolean
  window?: number
  pane?: number
}) => v2Post<T>('/api/v2/blocks/resize', body)

export const kBlockCapture = (params: {
  node_ip?: string
  name: string
  lines?: number
  ansi?: boolean
  screen?: boolean
}) => {
  const qs = new URLSearchParams()
  if (params.node_ip) qs.set('node_ip', params.node_ip)
  qs.set('name', params.name)
  if (typeof params.lines === 'number') qs.set('lines', String(params.lines))
  if (params.ansi) qs.set('ansi', '1')
  if (params.screen) qs.set('screen', '1')
  return apiGet<{
    ok: boolean
    output?: string
    text?: string
    lines?: number
    cols?: number
    rows?: number
    cursor_x?: number
    cursor_y?: number
    error?: string
  }>('/api/v2/blocks/capture?' + qs.toString())
}

const V2_VERB_ROUTES: Record<string, string> = {
  start: '/api/v2/blocks',
  stop: '/api/v2/blocks/kill',
  kill: '/api/v2/blocks/kill',
  wake: '/api/v2/blocks/wake',
  promote: '/api/v2/blocks/promote',
  input: '/api/v2/blocks/input',
  resize: '/api/v2/blocks/resize',
}

export async function kPost<T = unknown>(
  verb: string,
  body: Record<string, unknown>,
): Promise<T> {
  const path = V2_VERB_ROUTES[verb] || '/api/v2/' + verb
  return v2Post<T>(path, body)
}

// ---- Filesystem: /api/v2/fs/* ----------------------------------------------------------

export type FsWriteOp = 'mkdir' | 'rename' | 'delete' | 'upload'

export async function kFsWrite<T = unknown>(
  op: FsWriteOp,
  body: { node_ip: string; path: string } & Record<string, unknown>,
): Promise<T> {
  if (op === 'upload') {
    const dataB64 =
      typeof body.data_b64 === 'string'
        ? body.data_b64
        : typeof body.data === 'string'
          ? body.data
          : ''
    const payload: Record<string, unknown> = {
      node_ip: body.node_ip,
      path: body.path,
      data_b64: dataB64,
      ...(typeof body.offset === 'number' ? { offset: body.offset } : {}),
      ...(typeof body.append === 'boolean' ? { append: body.append } : {}),
    }
    return v2Post<T>('/api/v2/fs/upload', payload)
  }
  return v2Post<T>('/api/v2/fs/' + op, body)
}

export interface FsEntry {
  name: string
  kind: 'dir' | 'file' | 'link' | 'other'
  size?: number
  mtime?: number
  target?: string
  broken?: boolean
}
export interface FsRoot {
  label: string
  path: string
}

export const kFsRoots = (nodeIp: string, cwdPick = false) =>
  apiGet<{ ok: boolean; roots?: FsRoot[]; error?: string }>(
    '/api/v2/fs/roots?node_ip=' + encodeURIComponent(nodeIp) + (cwdPick ? '&cwd=1' : ''),
  )

export interface FsSearchItem {
  path: string
  rel: string
  name: string
  kind: 'dir' | 'file' | 'link' | 'other'
}

export const kFsSearch = (nodeIp: string, root: string, query: string, limit = 30) =>
  apiGet<{ ok: boolean; items?: FsSearchItem[]; error?: string }>(
    '/api/v2/fs/search?node_ip=' +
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
    '/api/v2/fs/list?node_ip=' +
      encodeURIComponent(nodeIp) +
      '&path=' +
      encodeURIComponent(path) +
      (hidden ? '&hidden=1' : '') +
      (cwdPick ? '&cwd=1' : ''),
  )

export const kFsRead = (nodeIp: string, path: string) =>
  apiGet<{ ok: boolean; path?: string; content?: string; size?: number; truncated?: boolean; error?: string }>(
    '/api/v2/fs/read?node_ip=' + encodeURIComponent(nodeIp) + '&path=' + encodeURIComponent(path),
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
  return apiGet<ReadBResp>('/api/v2/fs/readb?' + qs)
}

// ---- Cluster, Peers, Version, Sysinfo --------------------------------------------------

export interface ProgramResumeRecord {
  id?: string
  app?: string
  program?: string
  session_id?: string
  cwd?: string
  command?: string[]
  trusted?: boolean
  reason?: string
  updated_at?: number
}

export const kBlockProgramStatus = (nodeIp: string, blockIdOrName: string) =>
  apiGet<{
    ok: boolean
    block_id?: string
    activity?: string
    records?: Array<Record<string, unknown>>
    program_status?: Record<string, unknown>
    error?: string
  }>(
    `/api/v2/blocks/${encodeURIComponent(blockIdOrName)}/program-status` +
      (nodeIp ? `?node_ip=${encodeURIComponent(nodeIp)}` : ''),
  )

export const kBlockProgramResume = (nodeIp: string, blockIdOrName: string) =>
  apiGet<{
    ok: boolean
    block_id?: string
    records?: ProgramResumeRecord[]
    error?: string
  }>(
    `/api/v2/blocks/${encodeURIComponent(blockIdOrName)}/program-resume` +
      (nodeIp ? `?node_ip=${encodeURIComponent(nodeIp)}` : ''),
  )

export interface HostStatusResp {
  ok: boolean
  version?: string
  host_id?: string
  hostname?: string
  label?: string
  online?: boolean
  uptime_s?: number
  blocks?: number
  node_id?: string
  foreign_ptys?: number
  vt_engine?: string
}

export const kHostInfo = (): Promise<HostStatusResp> => apiGet<HostStatusResp>('/api/v2/host')

export const kJoin = <T = Record<string, unknown>>() => apiGet<T>('/api/v2/join')

export const kPeersList = <T = { ok: boolean; peers: Array<Record<string, unknown>> }>() =>
  apiGet<T>('/api/v2/peers')

export const kPeerAction = (body: {
  action: 'add' | 'remove'
  url: string
  node_ip?: string
  label?: string
  token?: string
}) => v2Post<{ ok: boolean; error?: string }>('/api/v2/peers', body)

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
  apiGet<SysinfoResp>('/api/v2/sysinfo' + (force ? '?force=1' : ''))

// ---- Platform Config, Notifications, Remote Relay --------------------------------------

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
  relay_url?: string
  relay_token?: string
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
  running?: boolean
  connected?: boolean
  relay_url?: string
  host_id?: string
  label?: string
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
  sysinfo_gpu: string
  agent_profiles?: AgentProfile[]
  notifications?: NotificationConfig
  remote_access?: RemoteAccessConfig
}

export const kConfigGet = (): Promise<{ ok: boolean; config: KoreConfig }> =>
  apiGet('/api/v2/config')

export async function kConfigSet(updates: Partial<KoreConfig>): Promise<KoreConfig> {
  const d = await v2Post<{ ok: boolean; config?: KoreConfig }>('/api/v2/config', updates)
  return (d.config ?? (d as unknown as KoreConfig))
}

export const kNotifyHistory = (): Promise<{
  ok: boolean
  history: NotificationReceipt[]
  enabled?: boolean
  config: NotificationConfig
}> => apiGet('/api/v2/notify/history')

export async function kNotifyTest(opts: {
  channel_id?: string
  title?: string
  body?: string
  config?: NotificationConfig
} = {}): Promise<{ ok: boolean; results: NotificationReceipt[]; history: NotificationReceipt[]; error?: string }> {
  return v2Post('/api/v2/notify/test', opts)
}

export const kRemoteStatus = async (): Promise<RemoteStatusResp> =>
  normalizeRemoteStatus(await apiGet<Record<string, unknown>>('/api/v2/remote/status'))

export const kRemoteConfig = async (cfg: Partial<RemoteAccessConfig>): Promise<RemoteStatusResp> =>
  normalizeRemoteStatus(await v2Post<Record<string, unknown>>('/api/v2/remote/config', cfg))

export const kRemoteStart = async (cfg?: Partial<RemoteAccessConfig>): Promise<RemoteStatusResp> =>
  normalizeRemoteStatus(await v2Post<Record<string, unknown>>('/api/v2/remote/start', cfg ?? {}))

export const kRemoteStop = async (): Promise<RemoteStatusResp> =>
  normalizeRemoteStatus(await v2Post<Record<string, unknown>>('/api/v2/remote/stop', {}))

export interface PairedDevice {
  token_id: string
  device_name: string
  platform?: string
  scope?: string
  created_at: number
  last_used_at?: number | null
}

export const kRemotePair = async (ttl_s = 300): Promise<RemotePairResp> => {
  const raw = await v2Post<Record<string, unknown>>('/api/v2/pair', { ttl_s })
  const code = String(raw.code ?? '')
  const pairUrl = String(raw.pair_url ?? raw.uri ?? '')
  const addrs = Array.isArray(raw.addrs) ? raw.addrs.map(String) : []
  const baseUrl = String(raw.base_url ?? addrs[0] ?? (typeof window !== 'undefined' ? window.location.origin : ''))
  return {
    ok: raw.ok !== false,
    code,
    expires_at: Number(raw.expires_at ?? Math.floor(Date.now() / 1000) + ttl_s),
    ttl_s: Number(raw.ttl_s ?? ttl_s),
    pair_url: pairUrl || (code ? `${baseUrl}/?pair=${encodeURIComponent(code)}` : baseUrl),
    lan_pair_url: String(raw.lan_pair_url ?? pairUrl ?? baseUrl),
    base_url: baseUrl,
  }
}

export const kPairDevices = (): Promise<{ ok: boolean; devices: PairedDevice[] }> =>
  apiGet('/api/v2/pair/devices')

export const kPairRevoke = (tokenId: string): Promise<{ ok: boolean; revoked?: string; error?: string }> =>
  v2Post('/api/v2/pair/revoke', { token_id: tokenId })

// Token appended for transports that cannot set a header (WebSocket / download / img).
export const withToken = (path: string): string => {
  const tok = getToken()
  return tok ? path + (path.includes('?') ? '&' : '?') + 'token=' + encodeURIComponent(tok) : path
}

// ---- Labels & Session Title: POST /api/v2/labels ---------------------------------------

export async function setLabel(
  kind: 'node' | 'session',
  key: string,
  name: string,
  icon = '',
): Promise<void> {
  await v2Post<{ ok?: boolean }>('/api/v2/labels', { kind, key, name, icon })
}

export async function kUpdateSessionTitle(
  nodeIp: string,
  name: string,
  title: string,
  _source: 'user' | 'llm' = 'user',
): Promise<{ ok: boolean; node_ip?: string; name?: string; title?: string; title_source?: string }> {
  const targetName = fullName(name)
  await setLabel('session', `${nodeIp}/${targetName}`, title)
  return { ok: true, node_ip: nodeIp, name: targetName, title }
}

// ---- Share Links: /api/v2/shares* ------------------------------------------------------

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
  token?: string
}

export const kSharesList = (nodeIp: string, name: string): Promise<{ ok: boolean; shares: Share[] }> =>
  apiGet(`/api/v2/shares?node_ip=${encodeURIComponent(nodeIp)}&name=${encodeURIComponent(name)}`)

export const kShareCreate = (b: {
  node_ip: string
  name: string
  scope: ShareScope
  ttl_s: number
  label?: string
  mode?: ShareMode
  default_view?: ShareView
}) => v2Post<{ ok: boolean; share: Share }>('/api/v2/shares', b).then((d) => d.share)

export const kShareRevoke = (id: string) => v2Post<{ ok: boolean }>('/api/v2/shares/revoke', { id })

// ---- State, Tunnels, Ports, Activity, Undo, Broadcast, Audio ---------------------------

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
  bind?: string
  process: string
  pid?: number
}

export interface TunnelRecord {
  id?: string
  tunnel_id: string
  node_ip: string
  direction: 'L' | 'R'
  bind_host: string
  bind_port: number
  listen_port?: number
  target_host: string
  target_port: number
  state: 'active' | 'away' | 'orphaned' | 'stopped'
  active?: boolean
  bytes_tx?: number
  bytes_rx?: number
  created_at: number
  ephemeral_oauth?: boolean
}

function normalizeTunnel(raw: Record<string, unknown>): TunnelRecord {
  const id = String(raw.id ?? raw.tunnel_id ?? '')
  const listenPort = Number(raw.listen_port ?? raw.bind_port ?? 0)
  const active = typeof raw.active === 'boolean' ? raw.active : raw.state === 'active'
  const state =
    typeof raw.state === 'string' && raw.state
      ? (raw.state as TunnelRecord['state'])
      : active
        ? 'active'
        : 'stopped'
  return {
    id,
    tunnel_id: id,
    node_ip: String(raw.node_ip ?? ''),
    direction: raw.direction === 'R' ? 'R' : 'L',
    bind_host: String(raw.bind_host ?? '127.0.0.1'),
    bind_port: listenPort,
    listen_port: listenPort,
    target_host: String(raw.target_host ?? '127.0.0.1'),
    target_port: Number(raw.target_port ?? 0),
    state,
    active,
    bytes_tx: typeof raw.bytes_tx === 'number' ? raw.bytes_tx : undefined,
    bytes_rx: typeof raw.bytes_rx === 'number' ? raw.bytes_rx : undefined,
    created_at: Number(raw.created_at ?? 0),
    ephemeral_oauth: raw.ephemeral_oauth === true ? true : undefined,
  }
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
  message?: string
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

export const kLayoutGet = (_profile = 'default') =>
  Promise.resolve<{ ok: boolean; revision: number; payload: LayoutSyncPayload | null }>({
    ok: true,
    revision: 0,
    payload: null,
  })

export const kLayoutSave = (
  _payload: LayoutSyncPayload,
  revision: number,
  _profile = 'default',
  _clientId?: string,
) => Promise.resolve<{ ok: boolean; revision: number }>({ ok: true, revision })

export const kPortsList = async (nodeIp?: string) => {
  const res = await apiGet<{
    ok: boolean
    node_ip?: string
    ports?: Array<{ port: number; bind?: string; host?: string; pid?: number; process: string }>
    error?: string
  }>('/api/v2/ports' + (nodeIp ? `?node_ip=${encodeURIComponent(nodeIp)}` : ''))
  return {
    ...res,
    ports: Array.isArray(res.ports)
      ? res.ports.map((p) => ({
          port: p.port,
          host: p.host || p.bind || '127.0.0.1',
          bind: p.bind,
          process: p.process || '',
          pid: p.pid,
        }))
      : [],
  }
}

export const kTunnelsList = async () => {
  const res = await apiGet<{ ok: boolean; tunnels?: Array<Record<string, unknown>>; error?: string }>(
    '/api/v2/tunnels',
  )
  return {
    ...res,
    tunnels: Array.isArray(res.tunnels) ? res.tunnels.map(normalizeTunnel) : [],
  }
}

export const kTunnelCreate = async (spec: {
  node_ip: string
  direction?: 'L' | 'R'
  bind_port?: number
  listen_port?: number
  target_host: string
  target_port: number
}) => {
  const res = await v2Post<{ ok: boolean; tunnel?: Record<string, unknown>; error?: string }>(
    '/api/v2/tunnels',
    {
      action: 'create',
      node_ip: spec.node_ip,
      listen_port: spec.listen_port ?? spec.bind_port ?? 0,
      target_host: spec.target_host,
      target_port: spec.target_port,
      ...(spec.direction ? { direction: spec.direction } : {}),
    },
  )
  return {
    ...res,
    tunnel: res.tunnel ? normalizeTunnel(res.tunnel) : undefined,
  }
}

export const kTunnelClose = (tunnelId: string) =>
  v2Post<{ ok: boolean; error?: string }>('/api/v2/tunnels', {
    action: 'delete',
    id: tunnelId,
  })

export const kActivityList = () =>
  apiGet<{ ok: boolean; records?: ActivityRecord[] }>('/api/v2/activity')

export const kActivityAction = (
  action: 'ack' | 'clear' | 'mute' | 'unmute' | 'mark_unread',
  sessionKey: string,
  extra?: string | { id?: string; muted?: boolean; unread?: boolean },
) => {
  const fields = typeof extra === 'string' ? (extra ? { id: extra } : {}) : (extra ?? {})
  return v2Post<{ ok: boolean }>('/api/v2/activity', {
    action,
    session_key: sessionKey,
    ...fields,
  })
}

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
    protocol_version?: number
    version?: string
    runtime?: string
    methods?: Record<string, unknown>
  }>('/api/v2/help')
