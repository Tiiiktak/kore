// Native Kore v2 Binary WebSocket Wire Codec matching v2/PROTOCOL_V2.md §2.1–2.2.
//
// 12-byte big-endian fixed header (!BBHQ):
//   [u8 version=1][u8 ftype][u16 sub_id BE][u64 seq BE][payload...]

import { inflateZlibSync } from './zlib-inflate.ts'

export const WIRE_VERSION = 1
export const HEADER_SIZE = 12

// §2.1 Binary frame opcodes
export const FTYPE_TERM_DATA = 0x01
export const FTYPE_TERM_VIEWPORT = 0x02
export const FTYPE_TERM_INPUT = 0x03
export const FTYPE_TERM_RESIZE = 0x04
export const FTYPE_TERM_RESUME_ACK = 0x05
export const FTYPE_TERM_SCROLLBACK = 0x06
export const FTYPE_TERM_SCROLLBACK_REQ = 0x07
export const FTYPE_TERM_EVENT = 0x08
export const FTYPE_PING = 0x09
export const FTYPE_AUDIO_PCM = 0x0a

// KORESNP1 snapshot header constants
export const KORESNP1_MAGIC = [0x4b, 0x4f, 0x52, 0x45, 0x53, 0x4e, 0x50, 0x31] as const // "KORESNP1"
export const KORESNP1_HEADER_SIZE = 13 // 8B magic + 1B flags + 4B CRC32 BE
export const SNAPSHOT_FLAG_ZLIB = 0x01
export const MAX_DECOMPRESSED_BYTES = 32 * 1024 * 1024 // 32 MiB decompression bomb guard

// §2.2 Mode Bits (ViewportSnapshot.mode_bits — u32 bitmask)
export const MODE_ALT_SCREEN = 1 << 0
export const MODE_CURSOR_VISIBLE = 1 << 1
export const MODE_MOUSE_ANY = 1 << 2
export const MODE_BRACKETED_PASTE = 1 << 3
export const MODE_APP_CURSOR_KEYS = 1 << 4
export const MODE_FOCUS_EVENTS = 1 << 5
export const MODE_SYNC_OUTPUT = 1 << 6
export const MODE_CANONICAL_ECHO = 1 << 7
export const MODE_MOUSE_SGR = 1 << 8
export const MODE_AUTO_WRAP = 1 << 9
export const MODE_KITTY_KEYBOARD = 1 << 10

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

export interface PaneSize {
  cols: number
  rows: number
  pixel_w?: number
  pixel_h?: number
}

export interface CursorState {
  x: number
  y: number
  visible: boolean
  style?: number
}

export interface ViewportSnapshot {
  size: PaneSize
  cursor: CursorState
  mode_bits: number
  seq: number
  scrollback_lines: number
  scrollback_base_line?: number
  scrollback_epoch?: number
  title: string
  cwd: string
  viewport_ansi: string
  scrollback_ansi: string
  restore_ansi?: string
}

export interface ScrollbackChunk {
  start_line: number
  total_lines: number
  base_line?: number
  epoch?: number
  lines: string[]
}

export interface ScrollbackRequest {
  before_line: number | null
  count: number
  epoch?: number
}

export interface TermResumeAck {
  resumed?: boolean
  cols?: number
  rows?: number
  seq?: number
  delta_bytes?: number
  boot_id?: string
}

export interface TermResizeFrame {
  cols: number
  rows: number
  pixel_w?: number
  pixel_h?: number
  lease?: 'take' | 'request' | 'disown'
}

export type TermEventType =
  | 'child_exited'
  | 'session_dormant'
  | 'session_woken'
  | 'seq_gap'
  | 'title'
  | 'resize'
  | 'osc7501'
  | 'theme'

export interface TermEventFrame {
  type: TermEventType | string
  [key: string]: unknown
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
  // Avoid DataView.setBigUint64 so older in-app WebViews never throw on binary framing
  if (typeof seq === 'bigint') {
    const hi = Number((seq >> 32n) & 0xffffffffn)
    const lo = Number(seq & 0xffffffffn)
    view.setUint32(4, hi, false)
    view.setUint32(8, lo, false)
  } else {
    const clamped = Math.max(0, Math.floor(Number.isFinite(seq) ? seq : 0))
    const hi = Math.floor(clamped / 0x100000000) >>> 0
    const lo = clamped >>> 0
    view.setUint32(4, hi, false)
    view.setUint32(8, lo, false)
  }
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
  // Pure 32-bit reads avoid DataView.getBigUint64 incompatibilities in older WebViews
  const seqHi = view.getUint32(4, false)
  const seqLo = view.getUint32(8, false)
  const seqBigInt =
    typeof BigInt === 'function' ? (BigInt(seqHi) << 32n) | BigInt(seqLo) : (0 as unknown as bigint)
  const combined = seqHi * 0x100000000 + seqLo
  const seq = combined <= Number.MAX_SAFE_INTEGER ? combined : Number.MAX_SAFE_INTEGER
  const payload = bytes.subarray(HEADER_SIZE)
  return { version, ftype, subId, seq, seqBigInt, payload }
}

// Standard IEEE 802.3 CRC32 table matching Rust crc32fast::hash()
const CRC32_TABLE = (() => {
  const table = new Uint32Array(256)
  for (let i = 0; i < 256; i++) {
    let c = i
    for (let j = 0; j < 8; j++) {
      c = (c & 1) !== 0 ? 0xedb88320 ^ (c >>> 1) : c >>> 1
    }
    table[i] = c >>> 0
  }
  return table
})()

export function crc32(data: Uint8Array): number {
  let crc = 0xffffffff
  for (let i = 0; i < data.byteLength; i++) {
    crc = CRC32_TABLE[(crc ^ data[i]) & 0xff] ^ (crc >>> 8)
  }
  return (crc ^ 0xffffffff) >>> 0
}

function hasKoresnp1Magic(buf: Uint8Array): boolean {
  if (buf.byteLength < KORESNP1_HEADER_SIZE) return false
  for (let i = 0; i < KORESNP1_MAGIC.length; i++) {
    if (buf[i] !== KORESNP1_MAGIC[i]) return false
  }
  return true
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

export async function inflateZlib(
  data: Uint8Array,
  maxBytes: number = MAX_DECOMPRESSED_BYTES,
): Promise<Uint8Array | null> {
  // Primary: pure-JS RFC 1950/1951 synchronous inflater (zero DecompressionStream dependency,
  // immune to iOS WKWebView / Android WebView / 如流 missing or deadlocking TransformStream).
  const pure = inflateZlibSync(data, maxBytes)
  if (pure) return pure
  if (typeof DecompressionStream !== 'function') return null
  const limit = Math.max(0, maxBytes)
  const ds = new DecompressionStream('deflate')
  const writer = ds.writable.getWriter()
  const reader = ds.readable.getReader()
  const copy = new Uint8Array(data.byteLength)
  copy.set(data)

  const writePromise = writer
    .write(copy)
    .then(() => writer.close())
    .catch(() => {
      /* handled via reader error or abort */
    })

  const chunks: Uint8Array[] = []
  let total = 0
  try {
    for (;;) {
      const { value, done } = await reader.read()
      if (done) break
      if (value) {
        total += value.byteLength
        if (total > limit) {
          await reader.cancel('decompressed size limit exceeded').catch(() => {})
          await writer.abort('decompressed size limit exceeded').catch(() => {})
          throw new RangeError(`inflateZlib output exceeded limit (${limit} bytes)`)
        }
        chunks.push(value)
      }
    }
    await writePromise
    return concatBytes(chunks)
  } finally {
    try {
      reader.releaseLock()
    } catch {
      /* ignore */
    }
    try {
      writer.releaseLock()
    } catch {
      /* ignore */
    }
  }
}

function parseViewportSnapshotJson(jsonBytes: Uint8Array): ViewportSnapshot | null {
  try {
    const raw = JSON.parse(textDecoder.decode(jsonBytes)) as Record<string, unknown>
    if (!raw || typeof raw !== 'object') return null
    const sizeRaw = (raw.size && typeof raw.size === 'object' ? raw.size : {}) as Record<string, unknown>
    const cursorRaw = (raw.cursor && typeof raw.cursor === 'object' ? raw.cursor : {}) as Record<string, unknown>
    const cols = Math.max(2, Number(sizeRaw.cols ?? 80) | 0)
    const rows = Math.max(2, Number(sizeRaw.rows ?? 24) | 0)
    return {
      size: {
        cols,
        rows,
        pixel_w: typeof sizeRaw.pixel_w === 'number' ? sizeRaw.pixel_w : undefined,
        pixel_h: typeof sizeRaw.pixel_h === 'number' ? sizeRaw.pixel_h : undefined,
      },
      cursor: {
        x: Math.max(0, Math.min(cols - 1, Number(cursorRaw.x ?? 0) | 0)),
        y: Math.max(0, Math.min(rows - 1, Number(cursorRaw.y ?? 0) | 0)),
        visible: cursorRaw.visible !== false,
        style: typeof cursorRaw.style === 'number' ? cursorRaw.style : 0,
      },
      mode_bits: typeof raw.mode_bits === 'number' ? raw.mode_bits >>> 0 : MODE_CURSOR_VISIBLE,
      seq: typeof raw.seq === 'number' && Number.isFinite(raw.seq) ? raw.seq : 0,
      scrollback_lines: Math.max(0, Number(raw.scrollback_lines ?? 0) | 0),
      scrollback_base_line:
        typeof raw.scrollback_base_line === 'number' && Number.isFinite(raw.scrollback_base_line)
          ? Math.max(0, Math.floor(raw.scrollback_base_line))
          : undefined,
      scrollback_epoch:
        typeof raw.scrollback_epoch === 'number' && Number.isFinite(raw.scrollback_epoch)
          ? Math.max(0, Math.floor(raw.scrollback_epoch))
          : undefined,
      title: typeof raw.title === 'string' ? raw.title : '',
      cwd: typeof raw.cwd === 'string' ? raw.cwd : '',
      viewport_ansi: typeof raw.viewport_ansi === 'string' ? raw.viewport_ansi : '',
      scrollback_ansi: typeof raw.scrollback_ansi === 'string' ? raw.scrollback_ansi : '',
      restore_ansi: typeof raw.restore_ansi === 'string' ? raw.restore_ansi : undefined,
    }
  } catch {
    return null
  }
}

interface VerifiedKoresnp1 {
  compressed: boolean
  body: Uint8Array
}

function verifyKoresnp1Header(payload: Uint8Array): VerifiedKoresnp1 | null {
  if (!hasKoresnp1Magic(payload)) return null
  const flags = payload[8]
  const view = new DataView(payload.buffer, payload.byteOffset, payload.byteLength)
  const expectedCrc = view.getUint32(9, false)
  const body = payload.subarray(KORESNP1_HEADER_SIZE)
  const actualCrc = crc32(body)
  if (actualCrc !== expectedCrc) return null
  return {
    compressed: (flags & SNAPSHOT_FLAG_ZLIB) !== 0,
    body,
  }
}

/** Synchronous fast-path KORESNP1 decoder (supports both raw & zlib-compressed snapshots in <1ms). */
export function decodeViewportSnapshotSync(payload: Uint8Array): ViewportSnapshot | null {
  const verified = verifyKoresnp1Header(payload)
  if (!verified) return null
  if (verified.compressed) {
    try {
      const inflated = inflateZlibSync(verified.body, MAX_DECOMPRESSED_BYTES)
      if (!inflated) return null
      return parseViewportSnapshotJson(inflated)
    } catch {
      return null
    }
  }
  if (verified.body.byteLength > MAX_DECOMPRESSED_BYTES) return null
  return parseViewportSnapshotJson(verified.body)
}

/** Full KORESNP1 decoder with CRC32 verification and optional RFC 1950 zlib inflation. */
export async function decodeViewportSnapshot(payload: Uint8Array): Promise<ViewportSnapshot | null> {
  const verified = verifyKoresnp1Header(payload)
  if (!verified) return null
  if (verified.compressed) {
    try {
      const inflated = await inflateZlib(verified.body, MAX_DECOMPRESSED_BYTES)
      if (!inflated) return null
      return parseViewportSnapshotJson(inflated)
    } catch {
      return null
    }
  }
  if (verified.body.byteLength > MAX_DECOMPRESSED_BYTES) return null
  return parseViewportSnapshotJson(verified.body)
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

export function encodeJsonPayload(obj: unknown): Uint8Array {
  return textEncoder.encode(JSON.stringify(obj))
}

export function packScrollbackReq(
  subId: number,
  beforeLine: number | null,
  count = 250,
  epoch?: number,
): Uint8Array<ArrayBuffer> {
  const req: ScrollbackRequest = {
    before_line: beforeLine,
    count: Math.max(1, Math.min(2000, Math.floor(count))),
    ...(typeof epoch === 'number' && epoch > 0 ? { epoch } : {}),
  }
  return packFrame(FTYPE_TERM_SCROLLBACK_REQ, subId, 0, encodeJsonPayload(req))
}

export function packTermResize(
  subId: number,
  payload: TermResizeFrame,
): Uint8Array<ArrayBuffer> {
  return packFrame(FTYPE_TERM_RESIZE, subId, 0, encodeJsonPayload(payload))
}

export function packBinaryPing(ts = Date.now()): Uint8Array<ArrayBuffer> {
  const body = new Uint8Array(8)
  const view = new DataView(body.buffer)
  view.setBigUint64(0, BigInt(Math.max(0, Math.floor(ts))), false)
  return packFrame(FTYPE_PING, 0, 0, body)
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
