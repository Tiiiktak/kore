// Binary WebSocket wire codec (PROTOCOL_VERSION = 3) matching src/kore/protocols/binary_wire.py
// and docs/rex-wire-contract.md §3.3.
//
// 12-byte big-endian fixed header (!BBHQ):
//   [u8 version=1][u8 ftype][u16 sub_id BE][u64 seq BE][payload...]

export const WIRE_VERSION = 1
export const HEADER_SIZE = 12

export const FTYPE_TERM_DATA = 0x01
export const FTYPE_TERM_SNAPSHOT = 0x02
export const FTYPE_TERM_INPUT = 0x03
export const FTYPE_TERM_RESUME_REQ = 0x04
export const FTYPE_TERM_RESUME_ACK = 0x05
export const FTYPE_TERM_SEQ_GAP = 0x06
export const FTYPE_TERM_APC_EVENT = 0x07
export const FTYPE_AUDIO_PCM = 0x08

export const SNAPSHOT_FLAG_ZLIB = 0x01

export const SNAPSHOT_MODE_ALT_SCREEN = 1 << 0
export const SNAPSHOT_MODE_CURSOR_VISIBLE = 1 << 1
export const SNAPSHOT_MODE_MOUSE_ANY = 1 << 2
export const SNAPSHOT_MODE_MOUSE_SGR = 1 << 3
export const SNAPSHOT_MODE_BRACKETED_PASTE = 1 << 4
export const SNAPSHOT_MODE_CANONICAL_ECHO = 1 << 5

export const AUDIO_CODEC_PCM16K_MONO = 1
export const AUDIO_CODEC_PCM48K_STEREO = 2
export const AUDIO_DIR_MIC_UP = 0
export const AUDIO_DIR_SPK_DOWN = 1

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

export interface DecodedBinaryFrame {
  version: number
  ftype: number
  subId: number
  seq: number
  seqBigInt: bigint
  payload: Uint8Array
}

export interface DecodedSnapshot {
  cols: number
  rows: number
  cx: number
  cy: number
  modeBits: number
  viewport: Uint8Array
  scrollback: Uint8Array
  compressed: boolean
  format: 'kore' | 'ghostsnp'
}

export interface DecodedAudioPcm {
  codec: number
  dir: number
  samples: Int16Array
}

const textDecoder = new TextDecoder('utf-8', { fatal: false })
const textEncoder = new TextEncoder()

export function packFrame(
  ftype: number,
  subId: number,
  seq: number | bigint,
  payload?: Uint8Array,
): Uint8Array<ArrayBuffer> {
  const body = payload ?? new Uint8Array(0)
  const out = new Uint8Array(new ArrayBuffer(HEADER_SIZE + body.byteLength))
  const view = new DataView(out.buffer, out.byteOffset, out.byteLength)
  view.setUint8(0, WIRE_VERSION)
  view.setUint8(1, ftype & 0xff)
  view.setUint16(2, subId & 0xffff, false)
  const seqBig = typeof seq === 'bigint' ? seq : BigInt(Math.max(0, Math.floor(seq)))
  view.setBigUint64(4, seqBig & 0xffffffffffffffffn, false)
  if (body.byteLength > 0) {
    out.set(body, HEADER_SIZE)
  }
  return out
}

export function unpackFrame(raw: ArrayBuffer | Uint8Array): DecodedBinaryFrame | null {
  const bytes = raw instanceof Uint8Array ? raw : new Uint8Array(raw)
  if (bytes.byteLength < HEADER_SIZE) return null
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength)
  const version = view.getUint8(0)
  if (version !== WIRE_VERSION) return null
  const ftype = view.getUint8(1)
  const subId = view.getUint16(2, false)
  const seqBigInt = view.getBigUint64(4, false)
  const seq = Number(seqBigInt <= BigInt(Number.MAX_SAFE_INTEGER) ? seqBigInt : BigInt(Number.MAX_SAFE_INTEGER))
  const payload = bytes.subarray(HEADER_SIZE)
  return { version, ftype, subId, seq, seqBigInt, payload }
}

// GHOSTSNP\x01\x00 magic prefix (10 bytes) for REX-compatible viewport-first TLV snapshots
// matching src/kore/protocols/binary_wire.py (lines 66-70, 198-214).
const GHOSTSNP_MAGIC = [0x47, 0x48, 0x4f, 0x53, 0x54, 0x53, 0x4e, 0x50, 0x01, 0x00]
export const GHOSTSNP_TAG_VIEWPORT = 1
export const GHOSTSNP_TAG_SCROLLBACK = 2
export const GHOSTSNP_TAG_MODES = 3
export const GHOSTSNP_TAG_FINISH = 6

function hasGhostsnpMagic(buf: Uint8Array): boolean {
  if (buf.byteLength < GHOSTSNP_MAGIC.length) return false
  for (let i = 0; i < GHOSTSNP_MAGIC.length; i++) {
    if (buf[i] !== GHOSTSNP_MAGIC[i]) return false
  }
  return true
}

interface RawGhostsnpParts {
  cols: number
  rows: number
  cx: number
  cy: number
  modeBits: number
  compressed: boolean
  viewportParts: Uint8Array[]
  scrollbackParts: Uint8Array[]
}

function scanGhostsnpTlv(buf: Uint8Array): RawGhostsnpParts | null {
  if (!hasGhostsnpMagic(buf)) return null
  let off = GHOSTSNP_MAGIC.length
  const view = new DataView(buf.buffer, buf.byteOffset, buf.byteLength)
  let cols = 80
  let rows = 24
  let cx = 0
  let cy = 0
  let modeBits = SNAPSHOT_MODE_CURSOR_VISIBLE
  let compressed = false
  const viewportParts: Uint8Array[] = []
  const scrollbackParts: Uint8Array[] = []

  // TLV records: [u8 tag][u32 len BE][val]
  while (off + 5 <= buf.byteLength) {
    const tag = view.getUint8(off)
    const len = view.getUint32(off + 1, false)
    off += 5
    if (off + len > buf.byteLength) break
    const val = buf.subarray(off, off + len)
    off += len
    if (tag === GHOSTSNP_TAG_MODES && len >= 10) {
      // Tag 3: 10-byte !HHHHBB (cols, rows, cx, cy, mode_bits, comp_flag)
      const v = new DataView(val.buffer, val.byteOffset, val.byteLength)
      cols = v.getUint16(0, false)
      rows = v.getUint16(2, false)
      cx = v.getUint16(4, false)
      cy = v.getUint16(6, false)
      modeBits = v.getUint8(8)
      compressed = v.getUint8(9) !== 0
    } else if (tag === GHOSTSNP_TAG_VIEWPORT) {
      viewportParts.push(val)
    } else if (tag === GHOSTSNP_TAG_SCROLLBACK) {
      scrollbackParts.push(val)
    } else if (tag === GHOSTSNP_TAG_FINISH) {
      // Tag 6: FINISH + CRC32
      break
    }
  }

  return {
    cols: Math.max(2, cols),
    rows: Math.max(2, rows),
    cx,
    cy,
    modeBits,
    compressed,
    viewportParts,
    scrollbackParts,
  }
}

function parseGhostsnpTlvSync(buf: Uint8Array): DecodedSnapshot | null {
  const parts = scanGhostsnpTlv(buf)
  if (!parts) return null
  // Compressed tag 1/2 payloads require async zlib inflation via decodeSnapshot()
  if (parts.compressed) return null
  return {
    cols: parts.cols,
    rows: parts.rows,
    cx: parts.cx,
    cy: parts.cy,
    modeBits: parts.modeBits,
    viewport: concatBytes(parts.viewportParts),
    scrollback: concatBytes(parts.scrollbackParts),
    compressed: false,
    format: 'ghostsnp',
  }
}

async function parseGhostsnpTlvAsync(buf: Uint8Array): Promise<DecodedSnapshot | null> {
  const parts = scanGhostsnpTlv(buf)
  if (!parts) return null
  let vpParts = parts.viewportParts
  let sbParts = parts.scrollbackParts
  if (parts.compressed) {
    const inflatedVp: Uint8Array[] = []
    for (const chunk of vpParts) {
      const dec = await inflateZlib(chunk)
      if (!dec) return null
      inflatedVp.push(dec)
    }
    const inflatedSb: Uint8Array[] = []
    for (const chunk of sbParts) {
      const dec = await inflateZlib(chunk)
      if (!dec) return null
      inflatedSb.push(dec)
    }
    vpParts = inflatedVp
    sbParts = inflatedSb
  }
  return {
    cols: parts.cols,
    rows: parts.rows,
    cx: parts.cx,
    cy: parts.cy,
    modeBits: parts.modeBits,
    viewport: concatBytes(vpParts),
    scrollback: concatBytes(sbParts),
    compressed: parts.compressed,
    format: 'ghostsnp',
  }
}

function concatBytes(parts: Uint8Array[]): Uint8Array {
  if (parts.length === 0) return new Uint8Array(0)
  if (parts.length === 1) return parts[0]
  let total = 0
  for (const p of parts) total += p.byteLength
  const out = new Uint8Array(total)
  let pos = 0
  for (const p of parts) {
    out.set(p, pos)
    pos += p.byteLength
  }
  return out
}

function parseKoreSnapshotBody(body: Uint8Array, compressed: boolean): DecodedSnapshot | null {
  // Body layout after flags byte:
  // [u16 cols][u16 rows][u16 cx][u16 cy][u8 mode_bits][u32 viewport_len][viewport][u32 scrollback_len][scrollback]
  if (body.byteLength < 13) return null
  const view = new DataView(body.buffer, body.byteOffset, body.byteLength)
  const cols = view.getUint16(0, false)
  const rows = view.getUint16(2, false)
  const cx = view.getUint16(4, false)
  const cy = view.getUint16(6, false)
  const modeBits = view.getUint8(8)
  const vpLen = view.getUint32(9, false)
  let off = 13
  if (off + vpLen > body.byteLength) return null
  const viewport = body.subarray(off, off + vpLen)
  off += vpLen
  let scrollback: Uint8Array = new Uint8Array(0)
  if (off + 4 <= body.byteLength) {
    const sbLen = view.getUint32(off, false)
    off += 4
    if (off + sbLen <= body.byteLength) {
      scrollback = body.subarray(off, off + sbLen)
    }
  }
  return {
    cols: Math.max(2, cols),
    rows: Math.max(2, rows),
    cx,
    cy,
    modeBits,
    viewport,
    scrollback,
    compressed,
    format: 'kore',
  }
}

async function inflateZlib(data: Uint8Array): Promise<Uint8Array | null> {
  if (typeof DecompressionStream !== 'function') return null
  try {
    const ds = new DecompressionStream('deflate')
    const writer = ds.writable.getWriter()
    const copy = new Uint8Array(data.byteLength)
    copy.set(data)
    await writer.write(copy)
    await writer.close()
    const reader = ds.readable.getReader()
    const chunks: Uint8Array[] = []
    for (;;) {
      const { value, done } = await reader.read()
      if (done) break
      if (value) chunks.push(value)
    }
    return concatBytes(chunks)
  } catch {
    return null
  }
}

export function decodeSnapshotSync(payload: Uint8Array): DecodedSnapshot | null {
  if (payload.byteLength === 0) return null
  if (hasGhostsnpMagic(payload)) return parseGhostsnpTlvSync(payload)
  const flags = payload[0]
  if ((flags & SNAPSHOT_FLAG_ZLIB) !== 0) return null
  return parseKoreSnapshotBody(payload.subarray(1), false)
}

export async function decodeSnapshot(payload: Uint8Array): Promise<DecodedSnapshot | null> {
  if (payload.byteLength === 0) return null
  if (hasGhostsnpMagic(payload)) return parseGhostsnpTlvAsync(payload)
  const flags = payload[0]
  const body = payload.subarray(1)
  if ((flags & SNAPSHOT_FLAG_ZLIB) !== 0) {
    const inflated = await inflateZlib(body)
    if (!inflated) return null
    if (hasGhostsnpMagic(inflated)) return parseGhostsnpTlvAsync(inflated)
    return parseKoreSnapshotBody(inflated, true)
  }
  return parseKoreSnapshotBody(body, false)
}

// 64-bit unsigned BigInt nonce parsing & strict APC event verification (§3.1 & §3.3 & §7 #3).
const U64_MAX = 0xffffffffffffffffn

export function parseNonceBigInt(raw: unknown): bigint | null {
  if (typeof raw === 'bigint') {
    return raw >= 0n && raw <= U64_MAX ? raw : null
  }
  if (typeof raw === 'number') {
    if (!Number.isSafeInteger(raw) || raw < 0) return null
    return BigInt(raw)
  }
  if (typeof raw === 'string') {
    const s = raw.trim()
    if (!/^\d{1,20}$/.test(s)) return null
    try {
      const n = BigInt(s)
      return n >= 0n && n <= U64_MAX ? n : null
    } catch {
      return null
    }
  }
  return null
}

// Verifies an incoming TERM_APC_EVENT (0x07) payload against the session's 64-bit BigInt nonce.
// Supports both formats defined in §3.3:
//   1. Text APC: `ESC _ kore1;<u64_nonce_dec>;<json> ESC \` (or `rex1;...`)
//   2. Binary direct: `[u64_be nonce][utf8 json]`
export function decodeApcEvent(
  payload: Uint8Array,
  expectedNonce: bigint | null,
): Record<string, unknown> | null {
  if (expectedNonce === null || payload.byteLength < 10) return null

  // Format 1: ESC _ (0x1b 0x5f)
  if (payload[0] === 0x1b && payload[1] === 0x5f) {
    const raw = textDecoder.decode(payload)
    const body = raw.endsWith('\x1b\\') ? raw.slice(2, -2) : raw.slice(2)
    const semi1 = body.indexOf(';')
    if (semi1 <= 0) return null
    const prefix = body.slice(0, semi1)
    if (prefix !== 'kore1' && prefix !== 'rex1') return null
    const semi2 = body.indexOf(';', semi1 + 1)
    if (semi2 <= semi1 + 1) return null
    const nonceStr = body.slice(semi1 + 1, semi2)
    const parsedNonce = parseNonceBigInt(nonceStr)
    if (parsedNonce === null || parsedNonce !== expectedNonce) return null
    const jsonText = body.slice(semi2 + 1)
    try {
      const parsed = JSON.parse(jsonText)
      return parsed && typeof parsed === 'object' && !Array.isArray(parsed)
        ? (parsed as Record<string, unknown>)
        : null
    } catch {
      return null
    }
  }

  // Format 2: [u64_be nonce][utf8 json]
  if (payload.byteLength > 8) {
    const view = new DataView(payload.buffer, payload.byteOffset, payload.byteLength)
    const nonce = view.getBigUint64(0, false)
    if (nonce !== expectedNonce) return null
    const jsonText = textDecoder.decode(payload.subarray(8))
    try {
      const parsed = JSON.parse(jsonText)
      return parsed && typeof parsed === 'object' && !Array.isArray(parsed)
        ? (parsed as Record<string, unknown>)
        : null
    } catch {
      return null
    }
  }

  return null
}

export function encodeApcEvent(nonce: bigint, event: Record<string, unknown>): Uint8Array {
  return textEncoder.encode(`\x1b_kore1;${nonce.toString(10)};${JSON.stringify(event)}\x1b\\`)
}

export function decodeUtf8Json<T = Record<string, unknown>>(payload: Uint8Array): T | null {
  if (payload.byteLength === 0) return null
  try {
    return JSON.parse(textDecoder.decode(payload)) as T
  } catch {
    return null
  }
}

export function encodeUtf8(text: string): Uint8Array {
  return textEncoder.encode(text)
}

export function packAudioPcm(codec: number, dir: number, samples: Int16Array): Uint8Array {
  const out = new Uint8Array(2 + samples.byteLength)
  out[0] = codec & 0xff
  out[1] = dir & 0xff
  const view = new DataView(out.buffer, out.byteOffset, out.byteLength)
  for (let i = 0; i < samples.length; i++) {
    view.setInt16(2 + i * 2, samples[i], true)
  }
  return out
}

export function unpackAudioPcm(payload: Uint8Array): DecodedAudioPcm | null {
  if (payload.byteLength < 2) return null
  const codec = payload[0]
  const dir = payload[1]
  const sampleCount = Math.floor((payload.byteLength - 2) / 2)
  const samples = new Int16Array(sampleCount)
  const view = new DataView(payload.buffer, payload.byteOffset, payload.byteLength)
  for (let i = 0; i < sampleCount; i++) {
    samples[i] = view.getInt16(2 + i * 2, true)
  }
  return { codec, dir, samples }
}
