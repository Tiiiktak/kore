// Kore Pairing URI (`kore://pair`) Parser & Validator.
// Pure module (zero DOM dependencies) supporting direct LAN/TLS and relay pairing URIs.

export interface ParsedPairingUri {
  ok: true
  baseUrl: string
  token?: string
  code?: string
  label?: string
  relayUrl?: string
  hostId?: string
}

export interface PairingUriError {
  ok: false
  error: string
}

export type PairingParseResult = ParsedPairingUri | PairingUriError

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

function cleanHttpBase(raw: string, defaultScheme: 'http' | 'https' = 'http'): string | null {
  const s = raw.trim().replace(/\/+$/, '')
  if (!s) return null
  const withScheme = /^https?:\/\//i.test(s) ? s : `${defaultScheme}://${s}`
  try {
    const u = new URL(withScheme)
    if (u.protocol !== 'http:' && u.protocol !== 'https:') return null
    if (!u.hostname) return null
    const path = u.pathname === '/' ? '' : u.pathname.replace(/\/+$/, '')
    return `${u.protocol}//${u.host}${path}`
  } catch {
    return null
  }
}

/**
 * Parse a `kore://pair?...` (or `kore://pair/<b64url>` or HTTP pairing link) into
 * connection credentials for `appStore.connectProfile(...)`.
 *
 * Supported forms:
 * - `kore://pair?url=https://host:8198&token=SECRET&label=Workstation`
 * - `kore://pair?server=http://10.0.0.2:8198&token=SECRET&name=GPU`
 * - `kore://pair?host=10.0.0.2&port=8198&tls=1&token=SECRET`
 * - `kore://pair?relay=https://relay.example.com&code=ABCD-1234&host_id=h1`
 * - `kore://pair/<base64url-encoded-json>`
 * - `https://host:8198/?token=SECRET` or `https://host:8198/pair?code=ABCD`
 */
export function parsePairingUri(rawInput: string): PairingParseResult {
  const trimmed = (rawInput || '').trim()
  if (!trimmed) {
    return { ok: false, error: 'Pairing URI is empty' }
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
    const serverParam = (u.searchParams.get('server') || u.searchParams.get('url') || '').trim()
    const baseUrl = serverParam ? cleanHttpBase(serverParam) : `${u.protocol}//${u.host}`
    if (!baseUrl) return { ok: false, error: 'Missing valid server URL' }
    if (!token && !code) return { ok: false, error: 'Pairing URL must contain token or pairing code' }
    return { ok: true, baseUrl, token, code, label }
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

  const explicitUrl = getField('url', 'server', 'endpoint', 'base_url')
  const host = getField('host', 'ip')
  const port = getField('port')
  const tlsRaw = getField('tls', 'https').toLowerCase()
  const useTls = tlsRaw === '1' || tlsRaw === 'true' || tlsRaw === 'yes'
  const relayUrl = getField('relay', 'relay_url') || undefined
  const token = getField('token', 't') || undefined
  const code = getField('code', 'pair_code') || undefined
  const label = getField('label', 'name', 'host_label') || undefined
  const hostId = getField('host_id', 'node_id') || undefined

  let baseUrl: string | null = null
  if (explicitUrl) {
    baseUrl = cleanHttpBase(explicitUrl, useTls ? 'https' : 'http')
  } else if (host) {
    const scheme: 'http' | 'https' = useTls ? 'https' : 'http'
    const hostPort = port ? `${host}:${port}` : host
    baseUrl = cleanHttpBase(hostPort, scheme)
  } else if (relayUrl) {
    baseUrl = cleanHttpBase(relayUrl.replace(/^wss:/i, 'https:').replace(/^ws:/i, 'http:'), 'https')
  }

  if (!baseUrl) {
    return { ok: false, error: 'Pairing URI missing valid server url, host, or relay' }
  }
  if (!token && !code) {
    return { ok: false, error: 'Pairing URI missing token or pairing code' }
  }

  return {
    ok: true,
    baseUrl,
    token,
    code,
    label,
    relayUrl,
    hostId,
  }
}

export function buildPairingUri(opts: {
  baseUrl: string
  token?: string
  code?: string
  label?: string
  hostId?: string
}): string {
  const sp = new URLSearchParams()
  sp.set('url', opts.baseUrl.replace(/\/+$/, ''))
  if (opts.token) sp.set('token', opts.token)
  if (opts.code) sp.set('code', opts.code)
  if (opts.label) sp.set('label', opts.label)
  if (opts.hostId) sp.set('host_id', opts.hostId)
  return `kore://pair?${sp.toString()}`
}
