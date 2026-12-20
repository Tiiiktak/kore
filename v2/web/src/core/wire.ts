// Kore v2 Binary WebSocket Wire Codec & KORESNP1 Viewport Snapshot Decoder.
// 12-byte big-endian header (!BBHQ):
//   [u8 version=1][u8 ftype][u16 sub_id BE][u64 seq BE][payload...]

export const WIRE_VERSION = 1
export const HEADER_SIZE = 12

export const FTYPE_TERM_DATA = 0x01
export const FTYPE_TERM_VIEWPORT = 0x02
export const FTYPE_TERM_INPUT = 0x03
export const FTYPE_TERM_RESIZE = 0x04
export const FTYPE_TERM_RESUME_ACK = 0x05
export const FTYPE_TERM_SCROLLBACK = 0x06
export const FTYPE_TERM_SCROLLBACK_REQ = 0x07
export const FTYPE_TERM_EVENT = 0x08
export const FTYPE_PING = 0x09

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

const KORESNP1_MAGIC = [0x4b, 0x4f, 0x52, 0x45, 0x53, 0x4e, 0x50, 0x31] as const
const KORESNP1_HEADER_SIZE = 13
const SNAPSHOT_FLAG_ZLIB = 0x01
const MAX_DECOMPRESSED_BYTES = 32 * 1024 * 1024

export interface DecodedFrame {
  version: number
  ftype: number
  subId: number
  seq: number
  payload: Uint8Array
}

export interface ViewportSnapshot {
  size: { cols: number; rows: number; pixel_w?: number; pixel_h?: number }
  cursor: { x: number; y: number; visible: boolean; style?: number }
  mode_bits: number
  seq: number
  scrollback_lines: number
  scrollback_base_line?: number
  scrollback_epoch?: number
  title?: string
  cwd?: string
  viewport_ansi: string
  scrollback_ansi?: string
  restore_ansi?: string
}

export interface ScrollbackChunk {
  start_line: number
  total_lines: number
  base_line?: number
  epoch?: number
  lines: string[]
}

const textDecoder = new TextDecoder('utf-8', { fatal: false })
const textEncoder = new TextEncoder()

export function packFrame(
  ftype: number,
  subId: number,
  seq: number,
  payload?: Uint8Array,
): Uint8Array<ArrayBuffer> {
  const body = payload ?? new Uint8Array(0)
  const out = new Uint8Array(new ArrayBuffer(HEADER_SIZE + body.byteLength))
  const view = new DataView(out.buffer, out.byteOffset, out.byteLength)
  view.setUint8(0, WIRE_VERSION)
  view.setUint8(1, ftype & 0xff)
  view.setUint16(2, subId & 0xffff, false)
  const safeSeq = Number.isFinite(seq) && seq > 0 ? Math.floor(seq) : 0
  view.setBigUint64(4, BigInt(safeSeq) & 0xffffffffffffffffn, false)
  if (body.byteLength > 0) out.set(body, HEADER_SIZE)
  return out
}

export function unpackFrame(raw: ArrayBuffer | Uint8Array): DecodedFrame | null {
  const bytes = raw instanceof Uint8Array ? raw : new Uint8Array(raw)
  if (bytes.byteLength < HEADER_SIZE) return null
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength)
  const version = view.getUint8(0)
  if (version !== WIRE_VERSION) return null
  const ftype = view.getUint8(1)
  const subId = view.getUint16(2, false)
  const seqBig = view.getBigUint64(4, false)
  const seq = Number(
    seqBig <= BigInt(Number.MAX_SAFE_INTEGER) ? seqBig : BigInt(Number.MAX_SAFE_INTEGER),
  )
  return {
    version,
    ftype,
    subId,
    seq,
    payload: bytes.subarray(HEADER_SIZE),
  }
}

// IEEE 802.3 CRC32 matching Rust crc32fast::hash()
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

async function inflateZlib(data: Uint8Array): Promise<Uint8Array | null> {
  if (typeof DecompressionStream !== 'function') return null
  const ds = new DecompressionStream('deflate')
  const writer = ds.writable.getWriter()
  const reader = ds.readable.getReader()
  const copy = new Uint8Array(data.byteLength)
  copy.set(data)

  const writePromise = writer
    .write(copy)
    .then(() => writer.close())
    .catch(() => undefined)

  const chunks: Uint8Array[] = []
  let total = 0
  try {
    for (;;) {
      const { value, done } = await reader.read()
      if (done) break
      if (value) {
        total += value.byteLength
        if (total > MAX_DECOMPRESSED_BYTES) {
          await reader.cancel('decompressed snapshot too large').catch(() => undefined)
          await writer.abort('decompressed snapshot too large').catch(() => undefined)
          return null
        }
        chunks.push(value)
      }
    }
    await writePromise
    return concatBytes(chunks)
  } catch {
    return null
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

function parseViewportJson(jsonBytes: Uint8Array): ViewportSnapshot | null {
  try {
    const raw = JSON.parse(textDecoder.decode(jsonBytes)) as Record<string, unknown>
    if (!raw || typeof raw !== 'object') return null
    const sz = (raw.size && typeof raw.size === 'object' ? raw.size : {}) as Record<string, unknown>
    const cur = (raw.cursor && typeof raw.cursor === 'object' ? raw.cursor : {}) as Record<
      string,
      unknown
    >
    const cols = Math.max(2, Number(sz.cols ?? 80) | 0)
    const rows = Math.max(2, Number(sz.rows ?? 24) | 0)
    return {
      size: {
        cols,
        rows,
        pixel_w: typeof sz.pixel_w === 'number' ? sz.pixel_w : undefined,
        pixel_h: typeof sz.pixel_h === 'number' ? sz.pixel_h : undefined,
      },
      cursor: {
        x: Math.max(0, Math.min(cols - 1, Number(cur.x ?? 0) | 0)),
        y: Math.max(0, Math.min(rows - 1, Number(cur.y ?? 0) | 0)),
        visible: cur.visible !== false,
        style: typeof cur.style === 'number' ? cur.style : undefined,
      },
      mode_bits: typeof raw.mode_bits === 'number' ? raw.mode_bits >>> 0 : MODE_CURSOR_VISIBLE,
      seq: typeof raw.seq === 'number' && Number.isFinite(raw.seq) ? raw.seq : 0,
      scrollback_lines: Math.max(0, Number(raw.scrollback_lines ?? 0) | 0),
      scrollback_base_line:
        typeof raw.scrollback_base_line === 'number' && Number.isFinite(raw.scrollback_base_line)
          ? raw.scrollback_base_line
          : undefined,
      scrollback_epoch:
        typeof raw.scrollback_epoch === 'number' && Number.isFinite(raw.scrollback_epoch)
          ? raw.scrollback_epoch
          : undefined,
      title: typeof raw.title === 'string' ? raw.title : undefined,
      cwd: typeof raw.cwd === 'string' ? raw.cwd : undefined,
      viewport_ansi: typeof raw.viewport_ansi === 'string' ? raw.viewport_ansi : '',
      scrollback_ansi: typeof raw.scrollback_ansi === 'string' ? raw.scrollback_ansi : undefined,
      restore_ansi: typeof raw.restore_ansi === 'string' ? raw.restore_ansi : undefined,
    }
  } catch {
    return null
  }
}

export async function decodeViewportSnapshot(bytes: Uint8Array): Promise<ViewportSnapshot | null> {
  if (bytes.byteLength < KORESNP1_HEADER_SIZE) return null
  for (let i = 0; i < KORESNP1_MAGIC.length; i++) {
    if (bytes[i] !== KORESNP1_MAGIC[i]) return null
  }
  const flags = bytes[8]
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength)
  const expectedCrc = view.getUint32(9, false)
  const body = bytes.subarray(KORESNP1_HEADER_SIZE)
  if (crc32(body) !== expectedCrc) return null

  if ((flags & SNAPSHOT_FLAG_ZLIB) !== 0) {
    const inflated = await inflateZlib(body)
    if (!inflated) return null
    return parseViewportJson(inflated)
  }
  if (body.byteLength > MAX_DECOMPRESSED_BYTES) return null
  return parseViewportJson(body)
}

const ANSI_STRIP_RE = /\x1b\[[0-9;?]*[a-zA-Z]/g

function isBlankAnsiLine(line: string): boolean {
  if (!line) return true
  return line.replace(ANSI_STRIP_RE, '').trim().length === 0
}

/**
 * Build an idempotent ANSI restore sequence for xterm.js from a ViewportSnapshot.
 * Strips all trailing blank rows so fresh terminals NEVER emit spurious blank lines.
 */
export function buildViewportRestoreAnsi(vp: {
  cursor: { x: number; y: number; visible: boolean; style?: number }
  mode_bits: number
  viewport_ansi: string
  restore_ansi?: string
}): string {
  const bits = vp.mode_bits >>> 0
  const alt = (bits & MODE_ALT_SCREEN) !== 0
  const cx = Math.max(0, Math.floor(vp.cursor.x || 0))
  const cy = Math.max(0, Math.floor(vp.cursor.y || 0))
  const style = typeof vp.cursor.style === 'number' ? Math.floor(vp.cursor.style) : 0

  const rawLines = (vp.viewport_ansi || '').split(/\r?\n/)
  while (rawLines.length > 0 && isBlankAnsiLine(rawLines[rawLines.length - 1])) {
    rawLines.pop()
  }
  const body = rawLines.join('\r\n')

  const parts: string[] = [
    '\x1b[?25l',
    alt ? '\x1b[?1049h' : '\x1b[?1049l',
    '\x1b[0m\x1b[2J\x1b[H',
  ]
  if (body.length > 0) {
    parts.push(body, '\x1b[0m')
  }

  if (vp.restore_ansi && vp.restore_ansi.length > 0) {
    // Reset baseline DEC modes and scroll margins before replaying the
    // libghostty-generated state-restore trailer.
    parts.push(
      '\x1b[?1l\x1b[?6l\x1b[?7h\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1004l\x1b[?2004l\x1b[r',
      vp.restore_ansi,
    )
  } else {
    parts.push(
      (bits & MODE_APP_CURSOR_KEYS) !== 0 ? '\x1b[?1h' : '\x1b[?1l',
      (bits & MODE_AUTO_WRAP) !== 0 ? '\x1b[?7h' : '\x1b[?7l',
      (bits & MODE_MOUSE_ANY) !== 0 ? '\x1b[?1003h' : '\x1b[?1003l',
      (bits & MODE_MOUSE_SGR) !== 0 ? '\x1b[?1006h' : '\x1b[?1006l',
      (bits & MODE_FOCUS_EVENTS) !== 0 ? '\x1b[?1004h' : '\x1b[?1004l',
      (bits & MODE_BRACKETED_PASTE) !== 0 ? '\x1b[?2004h' : '\x1b[?2004l',
      `\x1b[${cy + 1};${cx + 1}H`,
    )
  }
  if (style >= 1 && style <= 6) {
    parts.push(`\x1b[${style} q`)
  }
  parts.push(vp.cursor.visible ? '\x1b[?25h' : '\x1b[?25l')
  return parts.join('')
}

export function encodeJsonPayload(obj: unknown): Uint8Array {
  return textEncoder.encode(JSON.stringify(obj))
}

export function decodeUtf8Json<T = Record<string, unknown>>(payload: Uint8Array): T | null {
  if (payload.byteLength === 0) return null
  try {
    return JSON.parse(textDecoder.decode(payload)) as T
  } catch {
    return null
  }
}
