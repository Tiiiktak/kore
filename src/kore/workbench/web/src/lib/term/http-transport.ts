// Pure, unit-testable helpers for the HTTP long-poll fallback transport (`/api/v2/transport/*`).
//
// The fallback replaces only the WebSocket transport; the multiplexed v2.1 session protocol
// (ControlHello first frame, JSON text frames, 12-byte `!BBHQ` binary frames) is identical.
// Keeping encoding/URL/batch logic here keeps `kws.ts` focused on session lifecycle.

export type HttpTransportEndpoint = 'open' | 'send' | 'poll' | 'close'

/** Outbound frame as accepted by `POST /api/v2/transport/send`. */
export interface HttpOutboundFrame {
  t: 'text' | 'bin'
  d: string
}

/** Inbound frames as returned by `GET /api/v2/transport/poll`. */
export interface HttpTextFrame {
  t: 'text'
  d: string
}

export interface HttpBinFrame {
  t: 'bin'
  d: string
}

export interface HttpCloseFrame {
  t: 'close'
  code: number
  reason?: string
}

export type HttpPollFrame = HttpTextFrame | HttpBinFrame | HttpCloseFrame

export interface HttpPollResponse {
  ok?: boolean
  frames?: HttpPollFrame[]
  closed?: boolean
  more?: boolean
  code?: string
  error?: string
}

export interface StorageLike {
  getItem(key: string): string | null
  setItem(key: string, value: string): void
}

export const HTTP_PREFER_STORAGE_KEY = 'kore.transport.preferHttp'
export const HTTP_POLL_WAIT_MS = 20_000
export const HTTP_POLL_MAX_FRAMES = 128
export const HTTP_POLL_MAX_BYTES = 2_097_152
export const HTTP_OPEN_TIMEOUT_MS = 15_000
export const HTTP_SEND_FLUSH_MS = 12
export const HTTP_SEND_IMMEDIATE_FRAMES = 64
export const HTTP_SEND_IMMEDIATE_BYTES = 256 * 1024
export const HTTP_SEND_MAX_FRAMES = 512
export const HTTP_SEND_MAX_BYTES = 4 * 1024 * 1024
export const HTTP_FALLBACK_BACKOFF_MS = 150

export function httpTransportUrl(
  base: string,
  endpoint: HttpTransportEndpoint,
  sid?: string,
): string {
  const root = `${base || ''}/api/v2/transport/${endpoint}`
  if (!sid) return root
  const q = new URLSearchParams()
  q.set('sid', sid)
  if (endpoint === 'poll') {
    q.set('wait_ms', String(HTTP_POLL_WAIT_MS))
    q.set('max_frames', String(HTTP_POLL_MAX_FRAMES))
    q.set('max_bytes', String(HTTP_POLL_MAX_BYTES))
  }
  return `${root}?${q.toString()}`
}

export function httpAuthHeaders(token: string, withJson = false): Record<string, string> {
  const headers: Record<string, string> = {}
  const tok = token.trim()
  if (tok) headers.Authorization = `Bearer ${tok}`
  if (withJson) headers['Content-Type'] = 'application/json'
  return headers
}

export function readPreferHttpFlag(storage?: StorageLike | null): boolean {
  try {
    return storage?.getItem(HTTP_PREFER_STORAGE_KEY) === '1'
  } catch {
    return false
  }
}

export function writePreferHttpFlag(storage?: StorageLike | null): void {
  try {
    storage?.setItem(HTTP_PREFER_STORAGE_KEY, '1')
  } catch {
    /* storage blocked */
  }
}

const B64_ALPHABET = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/'

const B64_LOOKUP = (() => {
  const table = new Int16Array(128).fill(-1)
  for (let i = 0; i < B64_ALPHABET.length; i++) table[B64_ALPHABET.charCodeAt(i)] = i
  return table
})()

// Multiple of 3 so independently btoa()-encoded chunks concatenate into valid base64.
const B64_CHUNK_BYTES = 32_766
const BINARY_STRING_CHUNK = 0x8000

function bytesToBinaryString(bytes: Uint8Array): string {
  let binary = ''
  for (let i = 0; i < bytes.length; i += BINARY_STRING_CHUNK) {
    const slice = bytes.subarray(i, Math.min(i + BINARY_STRING_CHUNK, bytes.length))
    binary += String.fromCharCode.apply(null, slice as unknown as number[])
  }
  return binary
}

function manualB64Encode(bytes: Uint8Array): string {
  let out = ''
  for (let i = 0; i < bytes.length; i += 3) {
    const b0 = bytes[i]
    const b1 = i + 1 < bytes.length ? bytes[i + 1] : 0
    const b2 = i + 2 < bytes.length ? bytes[i + 2] : 0
    const triple = (b0 << 16) | (b1 << 8) | b2
    out += B64_ALPHABET[(triple >> 18) & 63]
    out += B64_ALPHABET[(triple >> 12) & 63]
    out += i + 1 < bytes.length ? B64_ALPHABET[(triple >> 6) & 63] : '='
    out += i + 2 < bytes.length ? B64_ALPHABET[triple & 63] : '='
  }
  return out
}

function manualB64Decode(clean: string): Uint8Array {
  if (clean.length === 0) return new Uint8Array(0)
  let pad = 0
  if (clean[clean.length - 1] === '=') pad++
  if (clean.length > 1 && clean[clean.length - 2] === '=') pad++
  const outLen = Math.max(0, Math.floor((clean.length * 3) / 4) - pad)
  const out = new Uint8Array(outLen)
  let o = 0
  for (let i = 0; i < clean.length; i += 4) {
    const c0 = clean.charCodeAt(i)
    const c1 = clean.charCodeAt(i + 1)
    const c2 = clean.charCodeAt(i + 2)
    const c3 = clean.charCodeAt(i + 3)
    const v0 = c0 < 128 && B64_LOOKUP[c0] >= 0 ? B64_LOOKUP[c0] : 0
    const v1 = c1 < 128 && B64_LOOKUP[c1] >= 0 ? B64_LOOKUP[c1] : 0
    const v2 = c2 < 128 && B64_LOOKUP[c2] >= 0 ? B64_LOOKUP[c2] : 0
    const v3 = c3 < 128 && B64_LOOKUP[c3] >= 0 ? B64_LOOKUP[c3] : 0
    const triple = (v0 << 18) | (v1 << 12) | (v2 << 6) | v3
    if (o < outLen) out[o++] = (triple >> 16) & 0xff
    if (o < outLen) out[o++] = (triple >> 8) & 0xff
    if (o < outLen) out[o++] = triple & 0xff
  }
  return out
}

/** Standard base64 encode of raw bytes (chunked to avoid huge apply/arg lists). */
export function b64Encode(data: Uint8Array): string {
  if (data.length === 0) return ''
  if (typeof btoa === 'function') {
    if (data.length <= B64_CHUNK_BYTES) return btoa(bytesToBinaryString(data))
    let out = ''
    for (let i = 0; i < data.length; i += B64_CHUNK_BYTES) {
      out += btoa(bytesToBinaryString(data.subarray(i, Math.min(i + B64_CHUNK_BYTES, data.length))))
    }
    return out
  }
  return manualB64Encode(data)
}

/** Standard base64 decode into raw bytes (ignores embedded whitespace). */
export function b64Decode(text: string): Uint8Array {
  const clean = text.replace(/\s+/g, '')
  if (clean.length === 0) return new Uint8Array(0)
  if (typeof atob === 'function') {
    const binary = atob(clean)
    const out = new Uint8Array(binary.length)
    for (let i = 0; i < binary.length; i++) out[i] = binary.charCodeAt(i)
    return out
  }
  return manualB64Decode(clean)
}

/** Decode base64 into a standalone ArrayBuffer (for `dispatchBinaryFrame`). */
export function b64DecodeToArrayBuffer(text: string): ArrayBuffer {
  const bytes = b64Decode(text)
  const buf = new ArrayBuffer(bytes.byteLength)
  new Uint8Array(buf).set(bytes)
  return buf
}

export function encodeHttpTextFrame(raw: string): HttpOutboundFrame {
  return { t: 'text', d: raw }
}

export function encodeHttpBinaryFrame(frame: Uint8Array): HttpOutboundFrame {
  return { t: 'bin', d: b64Encode(frame) }
}

/** Approximate wire size (chars) of one outbound frame for batching/backpressure. */
export function httpFrameByteSize(frame: HttpOutboundFrame): number {
  return frame.d.length
}

/**
 * Remove and return the next outbound batch from the head of `queue`, bounded by frame count
 * and approximate bytes (always returns at least one frame when the queue is non-empty).
 */
export function takeHttpOutboundBatch(
  queue: HttpOutboundFrame[],
  maxFrames: number = HTTP_SEND_MAX_FRAMES,
  maxBytes: number = HTTP_SEND_MAX_BYTES,
): HttpOutboundFrame[] {
  const batch: HttpOutboundFrame[] = []
  let bytes = 0
  while (queue.length > 0 && batch.length < maxFrames) {
    const head = queue[0]
    const size = httpFrameByteSize(head)
    if (batch.length > 0 && bytes + size > maxBytes) break
    queue.shift()
    batch.push(head)
    bytes += size
  }
  return batch
}

/** Map an inbound HTTP `close` frame to the same user-facing reason as WS `onclose`. */
export function httpCloseReason(code: number, reason: string): string | undefined {
  if (code === 4008) return 'Stream fell behind — resyncing…'
  const trimmed = reason.trim()
  if (code === 1000 && (!trimmed || trimmed === 'session closed')) return undefined
  if (trimmed) return trimmed
  return code !== 1000 ? `Disconnected (${code})` : undefined
}
