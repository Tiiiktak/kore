import { normalizeBaseUrl, uid } from './utils'

export class ApiError extends Error {
  readonly status: number
  constructor(status: number, message: string) {
    super(message)
    this.name = 'ApiError'
    this.status = status
  }
}

let activeBaseUrl = ''
let activeToken = ''
let activeRelayUrl = ''
let activeHostId = ''

export function setActiveConnection(
  baseUrl: string,
  token: string,
  relay?: { relayUrl?: string; hostId?: string },
): void {
  activeBaseUrl = normalizeBaseUrl(baseUrl)
  activeToken = (token || '').trim()
  activeRelayUrl = (relay?.relayUrl || '').trim().replace(/\/+$/, '')
  activeHostId = (relay?.hostId || '').trim()
}

export function getActiveConnection(): {
  baseUrl: string
  token: string
  relayUrl?: string
  hostId?: string
} {
  return {
    baseUrl: activeBaseUrl,
    token: activeToken,
    relayUrl: activeRelayUrl || undefined,
    hostId: activeHostId || undefined,
  }
}

export function apiUrl(path: string, withTokenQuery = false): string {
  const cleanPath = path.startsWith('/') ? path : `/${path}`
  let full: string
  if (/^https?:\/\//i.test(path)) {
    full = path
  } else if (activeRelayUrl && activeHostId) {
    const relayHttpBase = activeRelayUrl
      .replace(/^wss:/i, 'https:')
      .replace(/^ws:/i, 'http:')
      .replace(/\/ws(?:\/.*)?$/i, '')
      .replace(/\/+$/, '')
    full = `${relayHttpBase}/api/relay/${encodeURIComponent(activeHostId)}${cleanPath}`
  } else {
    const base = activeBaseUrl || (typeof window !== 'undefined' ? window.location.origin : '')
    full = `${base}${cleanPath}`
  }
  if (!withTokenQuery || !activeToken) return full
  const sep = full.includes('?') ? '&' : '?'
  return `${full}${sep}token=${encodeURIComponent(activeToken)}`
}

function authHeaders(extra?: Record<string, string>): Record<string, string> {
  const headers: Record<string, string> = { ...(extra ?? {}) }
  if (activeToken) headers['Authorization'] = `Bearer ${activeToken}`
  return headers
}

async function parseResponse<T>(res: Response): Promise<T> {
  const ct = res.headers.get('content-type') || ''
  const isJson = ct.includes('application/json')
  const data = isJson ? await res.json().catch(() => null) : await res.text().catch(() => '')
  if (!res.ok) {
    const errMsg =
      (data && typeof data === 'object' && 'error' in data && typeof data.error === 'string'
        ? data.error
        : typeof data === 'string' && data.trim()
          ? data.trim()
          : `HTTP ${res.status}`)
    throw new ApiError(res.status, errMsg)
  }
  if (data && typeof data === 'object' && 'ok' in data && (data as { ok?: unknown }).ok === false) {
    const msg =
      'error' in data && typeof (data as { error?: unknown }).error === 'string'
        ? (data as { error: string }).error
        : 'Request failed'
    throw new ApiError(res.status, msg)
  }
  return data as T
}

export async function apiGet<T>(path: string): Promise<T> {
  const res = await fetch(apiUrl(path), {
    method: 'GET',
    headers: authHeaders({ Accept: 'application/json' }),
    credentials: 'same-origin',
  })
  return parseResponse<T>(res)
}

export async function apiPost<T>(path: string, body?: unknown): Promise<T> {
  const res = await fetch(apiUrl(path), {
    method: 'POST',
    headers: authHeaders({
      Accept: 'application/json',
      'Content-Type': 'application/json',
    }),
    body: body === undefined ? '{}' : JSON.stringify(body),
    credentials: 'same-origin',
  })
  return parseResponse<T>(res)
}

export async function apiDelete<T>(path: string): Promise<T> {
  const res = await fetch(apiUrl(path), {
    method: 'DELETE',
    headers: authHeaders({ Accept: 'application/json' }),
    credentials: 'same-origin',
  })
  return parseResponse<T>(res)
}

export interface CreateBlockResult {
  ok: boolean
  name: string
  node_ip: string
  cwd: string
  entity_id: string
  ephemeral?: boolean
  error?: string
}

const LAUNCH_DEDUP_MS = 650
let launchMutex: Promise<unknown> = Promise.resolve()
let lastLaunchSig = ''
let lastLaunchAt = 0
let lastLaunchPromise: Promise<CreateBlockResult> | null = null

export function createBlock(opts: {
  node_ip?: string
  name?: string
  cwd?: string
  provider?: string
  command?: string[]
  ephemeral?: boolean
}): Promise<CreateBlockResult> {
  const sig = JSON.stringify([
    opts.node_ip || '',
    opts.name || '',
    opts.cwd || '',
    opts.provider || 'shell',
    opts.command || [],
    Boolean(opts.ephemeral),
  ])
  const now = Date.now()
  if (lastLaunchPromise && lastLaunchSig === sig && now - lastLaunchAt < LAUNCH_DEDUP_MS) {
    return lastLaunchPromise
  }

  const clientRequestId = uid('req')
  const run = launchMutex.then(
    async (): Promise<CreateBlockResult> => {
      try {
        const res = await apiPost<CreateBlockResult>('/api/v2/blocks', {
          ...opts,
          client_request_id: clientRequestId,
        })
        return res
      } catch (err) {
        return {
          ok: false,
          name: opts.name || '',
          node_ip: opts.node_ip || '',
          cwd: opts.cwd || '',
          entity_id: '',
          error: err instanceof Error ? err.message : String(err),
        }
      }
    },
  )

  launchMutex = run.then(
    () => undefined,
    () => undefined,
  )
  lastLaunchSig = sig
  lastLaunchAt = now
  lastLaunchPromise = run
  return run
}

export async function killBlock(node_ip: string, name: string): Promise<{ ok: boolean }> {
  return apiPost<{ ok: boolean }>('/api/v2/blocks/kill', { node_ip, name })
}

export async function wakeBlock(node_ip: string, name: string): Promise<{ ok: boolean }> {
  return apiPost<{ ok: boolean }>('/api/v2/blocks/wake', { node_ip, name })
}

export async function promoteBlock(node_ip: string, name: string): Promise<{ ok: boolean }> {
  return apiPost<{ ok: boolean }>('/api/v2/blocks/promote', { node_ip, name })
}

export async function uploadFileToSession(
  file: File,
  node_ip: string,
  name: string,
  cwd?: string,
): Promise<{ remote_path: string; escaped_path: string }> {
  const qs = new URLSearchParams()
  if (node_ip) qs.set('node_ip', node_ip)
  if (name) qs.set('name', name)
  qs.set('filename', file.name || `upload-${Date.now()}.bin`)
  if (cwd) qs.set('cwd', cwd)
  const buf = await file.arrayBuffer()
  const res = await fetch(apiUrl(`/api/v2/upload?${qs.toString()}`), {
    method: 'POST',
    headers: authHeaders({
      Accept: 'application/json',
      'Content-Type': file.type || 'application/octet-stream',
    }),
    body: buf,
    credentials: 'same-origin',
  })
  const parsed = await parseResponse<{
    ok: boolean
    remote_path: string
    escaped_path: string
  }>(res)
  return {
    remote_path: parsed.remote_path,
    escaped_path: parsed.escaped_path,
  }
}
