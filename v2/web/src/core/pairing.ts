// Kore Pairing URI (`kore://pair`) Parser, Builder & Claim Exchange Client.
// Pure module (zero DOM dependencies) supporting real daemon pairing URIs,
// multi-address fallback, TLS fingerprint pins, relay profiles, and legacy aliases.

export interface ParsedPairingUri {
  ok: true
  baseUrl: string
  addrs: string[]
  httpAddrs: string[]
  token?: string
  code?: string
  label?: string
  relayUrl?: string
  hostId?: string
  fingerprint?: string
  transport?: string
  expiresAt?: number
}

export interface PairingUriError {
  ok: false
  error: string
}

export type PairingParseResult = ParsedPairingUri | PairingUriError

export interface PairClaimSuccess {
  ok: true
  token: string
  tokenId: string
  baseUrl: string
  hostId?: string
  label?: string
  endpoints: string[]
  scope: string[]
  tlsFingerprint?: string
}

export interface PairClaimFailure {
  ok: false
  error: string
  code?: 'invalid_pairing_code' | 'rate_limited' | 'expired' | 'network' | 'unknown'
  retryAfterSecs?: number
}

export type PairClaimResult = PairClaimSuccess | PairClaimFailure

function decodeBase64UrlJson(segment: string): Record<string, unknown> | null {
  try {
    const padded = segment.replace(/-/g, '+').replace(/_/g, '/')
    const padLen = (4 - (padded.length % 4)) % 4
    const b64 = padded + '='.repeat(padLen)
    const bin = atob(b64)
    const bytes = new Uint8Array(bin.length)
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i)
    const raw = new TextDecoder('utf-8').decode(bytes)
    const parsed = JSON.parse(raw)
    return parsed && typeof parsed === 'object' ? (parsed as Record<string, unknown>) : null
  } catch {
    return null
  }
}

export function cleanHttpBase(raw: string, defaultScheme: 'http' | 'https' = 'http'): string | null {
  const s = raw.trim().replace(/\/+$/, '')
  if (!s) return null
  // Reject non-HTTP(S)/WS(S) explicit schemes such as ssh:// or quic://
  const explicitScheme = /^([a-z][a-z0-9+.-]*):\/\//i.exec(s)?.[1]?.toLowerCase()
  if (explicitScheme && !['http', 'https', 'ws', 'wss'].includes(explicitScheme)) {
    return null
  }
  const normalized = explicitScheme
    ? s.replace(/^wss:/i, 'https:').replace(/^ws:/i, 'http:')
    : `${defaultScheme}://${s}`
  try {
    const u = new URL(normalized)
    if (u.protocol !== 'http:' && u.protocol !== 'https:') return null
    if (!u.hostname) return null
    const path = u.pathname === '/' ? '' : u.pathname.replace(/\/+$/, '')
    return `${u.protocol}//${u.host}${path}`
  } catch {
    return null
  }
}

function parseAddrsList(rawValues: string[], defaultScheme: 'http' | 'https'): {
  addrs: string[]
  httpAddrs: string[]
} {
  const addrs: string[] = []
  const httpAddrs: string[] = []
  const seenRaw = new Set<string>()
  const seenHttp = new Set<string>()

  for (const raw of rawValues) {
    for (const part of raw.split(',')) {
      const ep = part.trim()
      if (!ep) continue
      if (!seenRaw.has(ep)) {
        seenRaw.add(ep)
        addrs.push(ep)
      }
      const httpCandidate = cleanHttpBase(ep, defaultScheme)
      if (httpCandidate && !seenHttp.has(httpCandidate)) {
        seenHttp.add(httpCandidate)
        httpAddrs.push(httpCandidate)
      }
    }
  }
  return { addrs, httpAddrs }
}

/**
 * Parse a `kore://pair?...` (or `kore://pair/<b64url>` or HTTP pairing link) into
 * structured connection/claim credentials.
 *
 * Supported forms:
 * - Real daemon v2.1 URI:
 *   `kore://pair?host=<host_id>&addrs=<url1,url2>&code=<one-time-code>&fp=<sha256:...>&name=<label>&transport=https&relay=<url>&exp=<epoch>`
 * - Legacy aliases: `addr`, `a` for `addrs`; `host_id`/`node_id` for `host`; `n`/`label` for `name`; `tls_fingerprint` for `fp`
 * - Direct token forms:
 *   `kore://pair?url=https://host:8198&token=SECRET&label=Workstation`
 *   `kore://pair?host=10.0.0.2&port=8198&tls=1&token=SECRET`
 * - Relay form:
 *   `kore://pair?relay=wss://relay.example.com&code=ABCD-1234&host=h1`
 * - Base64url JSON form:
 *   `kore://pair/<base64url-encoded-json>`
 */
export function parsePairingUri(rawInput: string): PairingParseResult {
  const trimmed = (rawInput || '').trim()
  if (!trimmed) {
    return { ok: false, error: 'Pairing URI is empty' }
  }
  if (/[\x00-\x1f\x7f]/.test(trimmed)) {
    return { ok: false, error: 'Pairing URI contains invalid control characters' }
  }

  // Convenience HTTP/HTTPS URL with ?token= or ?code=
  if (/^https?:\/\//i.test(trimmed)) {
    let u: URL
    try {
      u = new URL(trimmed)
    } catch {
      return { ok: false, error: 'Invalid HTTP(S) pairing URL' }
    }
    const token = (u.searchParams.get('token') || '').trim() || undefined
    const code = (u.searchParams.get('code') || u.searchParams.get('pair') || '').trim() || undefined
    const label = (u.searchParams.get('label') || u.searchParams.get('name') || '').trim() || undefined
    const hostId = (u.searchParams.get('host_id') || u.searchParams.get('host') || '').trim() || undefined
    const relayUrl = (u.searchParams.get('relay') || u.searchParams.get('relay_url') || '').trim() || undefined
    const fingerprint = (u.searchParams.get('fp') || u.searchParams.get('tls_fingerprint') || '').trim() || undefined
    const serverParam = (u.searchParams.get('server') || u.searchParams.get('url') || '').trim()
    const baseUrl = serverParam ? cleanHttpBase(serverParam) : `${u.protocol}//${u.host}`
    if (!baseUrl) return { ok: false, error: 'Missing valid server URL' }
    if (!token && !code) return { ok: false, error: 'Pairing URL must contain token or pairing code' }
    return {
      ok: true,
      baseUrl,
      addrs: [baseUrl],
      httpAddrs: [baseUrl],
      token,
      code,
      label,
      hostId,
      relayUrl,
      fingerprint,
    }
  }

  // Strict `kore://pair...` scheme
  if (!/^kore:\/\/pair(?:[/?#]|$)/i.test(trimmed)) {
    return { ok: false, error: 'Unsupported scheme (expected kore://pair?... or https://...)' }
  }

  let parsed: URL
  try {
    // Normalize custom scheme through standard URL parser
    parsed = new URL(trimmed.replace(/^kore:\/\//i, 'https://'))
  } catch {
    return { ok: false, error: 'Malformed kore://pair URI' }
  }

  const sp = parsed.searchParams
  const pathTail = parsed.pathname.replace(/^\/+/, '').trim()
  const jsonPayload = pathTail ? decodeBase64UrlJson(pathTail) : null

  const getField = (...keys: string[]): string => {
    for (const k of keys) {
      const fromQuery = sp.get(k)
      if (fromQuery && fromQuery.trim()) return fromQuery.trim()
      if (jsonPayload && typeof jsonPayload[k] === 'string' && (jsonPayload[k] as string).trim()) {
        return (jsonPayload[k] as string).trim()
      }
      if (jsonPayload && typeof jsonPayload[k] === 'number') {
        return String(jsonPayload[k])
      }
    }
    return ''
  }

  const getAllFields = (...keys: string[]): string[] => {
    const values: string[] = []
    for (const k of keys) {
      for (const v of sp.getAll(k)) {
        if (v && v.trim()) values.push(v.trim())
      }
      if (jsonPayload) {
        const jv = jsonPayload[k]
        if (typeof jv === 'string' && jv.trim()) values.push(jv.trim())
        else if (Array.isArray(jv)) {
          for (const entry of jv) {
            if (typeof entry === 'string' && entry.trim()) values.push(entry.trim())
          }
        }
      }
    }
    return values
  }

  const transport = getField('transport').toLowerCase() || undefined
  const tlsRaw = getField('tls', 'https').toLowerCase()
  const useTls = tlsRaw === '1' || tlsRaw === 'true' || tlsRaw === 'yes' || transport === 'https'
  const defaultScheme: 'http' | 'https' = useTls ? 'https' : 'http'

  const rawAddrParams = getAllFields('addrs', 'addr', 'a')
  const { addrs, httpAddrs } = parseAddrsList(rawAddrParams, defaultScheme)

  const explicitUrl = getField('url', 'server', 'endpoint', 'base_url')
  const hostParam = getField('host', 'ip')
  const port = getField('port')
  const relayUrl = getField('relay', 'relay_url') || undefined
  const token = getField('token') || undefined
  const code = getField('code', 'pair_code') || undefined
  const legacyT = getField('t') || undefined
  const label = getField('name', 'label', 'n', 'host_label') || undefined
  const explicitHostId = getField('host_id', 'node_id') || undefined
  const fingerprint = getField('fp', 'tls_fingerprint') || undefined
  const expRaw = getField('exp', 'expires_at')
  const expiresAt = expRaw && /^\d+$/.test(expRaw) ? Number(expRaw) : undefined

  // In real daemon URIs (`addrs=...` or `relay=...`), `host=` is the daemon's host_id.
  // In legacy `kore://pair?host=devbox.local&port=8198&tls=1`, `host=` is the hostname.
  const hostIsEndpoint = Boolean(hostParam && addrs.length === 0 && !explicitUrl && !relayUrl)
  const hostId = explicitHostId || (!hostIsEndpoint && hostParam ? hostParam : undefined)

  // Support legacy `t=` as code when `addrs` is present (daemon alias) or token otherwise.
  const resolvedCode = code || (addrs.length > 0 && !token ? legacyT : undefined)
  const resolvedToken = token || (!resolvedCode ? legacyT : undefined)

  let baseUrl: string | null = null
  const finalHttpAddrs = [...httpAddrs]
  const finalAddrs = [...addrs]

  if (finalHttpAddrs.length > 0) {
    baseUrl = finalHttpAddrs[0]
  } else if (explicitUrl) {
    baseUrl = cleanHttpBase(explicitUrl, defaultScheme)
    if (baseUrl && !finalHttpAddrs.includes(baseUrl)) {
      finalHttpAddrs.unshift(baseUrl)
      if (!finalAddrs.includes(baseUrl)) finalAddrs.unshift(baseUrl)
    }
  } else if (hostIsEndpoint) {
    const hostPort = port ? `${hostParam}:${port}` : hostParam
    baseUrl = cleanHttpBase(hostPort, defaultScheme)
    if (baseUrl && !finalHttpAddrs.includes(baseUrl)) {
      finalHttpAddrs.push(baseUrl)
      if (!finalAddrs.includes(baseUrl)) finalAddrs.push(baseUrl)
    }
  } else if (relayUrl) {
    baseUrl = cleanHttpBase(relayUrl, 'https')
  }

  if (!baseUrl) {
    if (finalAddrs.length > 0) {
      return { ok: false, error: 'Pairing URI has no HTTP(S) endpoint reachable from Web' }
    }
    return { ok: false, error: 'Pairing URI missing valid addrs, url, host, or relay' }
  }
  if (!resolvedToken && !resolvedCode) {
    return { ok: false, error: 'Pairing URI missing token or pairing code' }
  }

  return {
    ok: true,
    baseUrl,
    addrs: finalAddrs.length > 0 ? finalAddrs : [baseUrl],
    httpAddrs: finalHttpAddrs.length > 0 ? finalHttpAddrs : [baseUrl],
    token: resolvedToken,
    code: resolvedCode,
    label,
    relayUrl,
    hostId,
    fingerprint,
    transport,
    expiresAt,
  }
}

export function buildPairingUri(opts: {
  baseUrl: string
  addrs?: string[]
  token?: string
  code?: string
  label?: string
  hostId?: string
  fingerprint?: string
  transport?: string
  relayUrl?: string
  expiresAt?: number
}): string {
  const sp = new URLSearchParams()
  const cleanBase = opts.baseUrl.replace(/\/+$/, '')
  if (opts.hostId) sp.set('host', opts.hostId)
  if (opts.addrs && opts.addrs.length > 0) {
    sp.set('addrs', opts.addrs.map((a) => a.trim().replace(/\/+$/, '')).filter(Boolean).join(','))
  } else if (cleanBase) {
    sp.set('addrs', cleanBase)
  }
  if (opts.token) sp.set('token', opts.token)
  if (opts.code) sp.set('code', opts.code)
  if (opts.fingerprint) sp.set('fp', opts.fingerprint)
  if (opts.label) sp.set('name', opts.label)
  if (opts.transport) sp.set('transport', opts.transport)
  if (opts.relayUrl) sp.set('relay', opts.relayUrl)
  if (typeof opts.expiresAt === 'number' && Number.isFinite(opts.expiresAt)) {
    sp.set('exp', String(Math.floor(opts.expiresAt)))
  }
  return `kore://pair?${sp.toString()}`
}

/**
 * Exchange a single-use pairing code via `POST <baseUrl>/api/v2/pair/claim` for a
 * scoped `kore_c_*` bearer token. Tries candidate HTTP endpoints in order on network error.
 */
export async function claimPairingCode(
  parsed: ParsedPairingUri,
  opts?: {
    clientName?: string
    fetchFn?: typeof fetch
  },
): Promise<PairClaimResult> {
  if (!parsed.code) {
    return { ok: false, error: '配对 URI 缺少一次性配对码', code: 'unknown' }
  }
  if (typeof parsed.expiresAt === 'number' && parsed.expiresAt > 0 && Date.now() / 1000 > parsed.expiresAt) {
    return {
      ok: false,
      error: '配对码已过期，请在目标主机重新生成配对链接',
      code: 'expired',
    }
  }

  const fetchImpl = opts?.fetchFn ?? globalThis.fetch
  if (typeof fetchImpl !== 'function') {
    return { ok: false, error: '当前运行环境不支持 fetch', code: 'network' }
  }

  const clientName = opts?.clientName || 'Kore Web'
  const candidates: Array<{ claimUrl: string; connectBase: string }> = []

  // 1. Direct daemon HTTP(S) addresses first
  const relayHttpBase = parsed.relayUrl ? cleanHttpBase(parsed.relayUrl, 'https') : null
  for (const addr of parsed.httpAddrs) {
    if (relayHttpBase && addr === relayHttpBase && parsed.hostId) {
      candidates.push({
        claimUrl: `${relayHttpBase}/api/relay/${encodeURIComponent(parsed.hostId)}/api/v2/pair/claim`,
        connectBase: addr,
      })
    } else {
      candidates.push({
        claimUrl: `${addr.replace(/\/+$/, '')}/api/v2/pair/claim`,
        connectBase: addr,
      })
    }
  }
  if (candidates.length === 0) {
    candidates.push({
      claimUrl: `${parsed.baseUrl.replace(/\/+$/, '')}/api/v2/pair/claim`,
      connectBase: parsed.baseUrl,
    })
  }

  let lastNetworkError = '无法连接到目标主机，请检查网络或地址'

  for (const cand of candidates) {
    let res: Response
    try {
      res = await fetchImpl(cand.claimUrl, {
        method: 'POST',
        headers: {
          Accept: 'application/json',
          'Content-Type': 'application/json',
        },
        body: JSON.stringify({
          code: parsed.code,
          client_name: clientName,
          device_name: clientName,
          client_kind: 'web',
        }),
      })
    } catch (err) {
      lastNetworkError = err instanceof Error ? err.message : '网络请求失败'
      continue
    }

    const ct = res.headers.get('content-type') || ''
    const data = ct.includes('application/json')
      ? ((await res.json().catch(() => null)) as Record<string, unknown> | null)
      : null

    if (res.status === 401 || data?.code === 'invalid_pairing_code') {
      return {
        ok: false,
        code: 'invalid_pairing_code',
        error: '配对码无效、已过期或已被使用，请在目标主机重新生成',
      }
    }

    if (res.status === 429 || data?.code === 'rate_limited') {
      const retry = typeof data?.retry_after_secs === 'number' ? data.retry_after_secs : undefined
      return {
        ok: false,
        code: 'rate_limited',
        retryAfterSecs: retry,
        error: retry
          ? `配对尝试过于频繁，请 ${retry} 秒后重试`
          : '配对尝试过于频繁，请稍后重试',
      }
    }

    if (!res.ok || !data || data.ok === false) {
      const msg =
        (data && typeof data.error === 'string' && data.error) ||
        `配对兑换失败 (HTTP ${res.status})`
      return { ok: false, code: 'unknown', error: msg }
    }

    const token = typeof data.token === 'string' ? data.token.trim() : ''
    if (!token) {
      return { ok: false, code: 'unknown', error: '服务端未返回有效的客户端访问令牌' }
    }

    const endpoints = Array.isArray(data.endpoints)
      ? data.endpoints.filter((x): x is string => typeof x === 'string')
      : parsed.addrs
    const scope = Array.isArray(data.scope)
      ? data.scope.filter((x): x is string => typeof x === 'string')
      : []

    return {
      ok: true,
      token,
      tokenId: typeof data.token_id === 'string' ? data.token_id : '',
      baseUrl: cand.connectBase,
      hostId: typeof data.host_id === 'string' ? data.host_id : parsed.hostId,
      label: typeof data.label === 'string' ? data.label : parsed.label,
      endpoints,
      scope,
      tlsFingerprint:
        typeof data.tls_fingerprint === 'string' ? data.tls_fingerprint : parsed.fingerprint,
    }
  }

  return { ok: false, code: 'network', error: lastNetworkError }
}
