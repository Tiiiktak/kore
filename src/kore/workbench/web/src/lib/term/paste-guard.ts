// Safe terminal paste inspection and UTF-8-aware 64 KiB chunking (aligned with Rex/Ghostty).

export const DEFAULT_PASTE_CHUNK_BYTES = 64 * 1024

export interface PasteSafetyReport {
  unsafe: boolean
  lineCount: number
  hasNewline: boolean
  hasDangerousControl: boolean
  byteLength: number
  preview: string
}

const utf8Encoder = new TextEncoder()

/**
 * Inspect pasted text for multi-line execution risk or dangerous raw control characters
 * (ESC 0x1b, NUL 0x00, DEL 0x7f, or non-whitespace C0 controls).
 */
export function inspectPasteSafety(text: string): PasteSafetyReport {
  if (!text) {
    return {
      unsafe: false,
      lineCount: 0,
      hasNewline: false,
      hasDangerousControl: false,
      byteLength: 0,
      preview: '',
    }
  }

  let hasNewline = false
  let hasDangerousControl = false
  for (let i = 0; i < text.length; i++) {
    const code = text.charCodeAt(i)
    if (code === 0x0a || code === 0x0d) {
      hasNewline = true
    } else if (code === 0x00 || code === 0x1b || code === 0x7f || (code < 0x20 && code !== 0x09)) {
      hasDangerousControl = true
    }
  }

  const normalized = text.replace(/\r\n/g, '\n').replace(/\r/g, '\n')
  const lines = normalized.split('\n')
  const lineCount = normalized.endsWith('\n') ? Math.max(1, lines.length - 1) : lines.length
  const byteLength = utf8Encoder.encode(text).byteLength
  const preview =
    lines.slice(0, 5).join('\n').slice(0, 360) + (lines.length > 5 || text.length > 360 ? '\n…' : '')

  // Flag multi-line pastes (any newline that could auto-execute shell lines) or raw control escapes.
  const unsafe = hasNewline || hasDangerousControl
  return {
    unsafe,
    lineCount,
    hasNewline,
    hasDangerousControl,
    byteLength,
    preview,
  }
}

/**
 * Split a paste string into UTF-8 byte-bounded chunks (default 64 KiB) without ever
 * splitting a surrogate pair or multi-byte code point across chunk boundaries.
 */
export function chunkPastePayload(
  text: string,
  maxChunkBytes: number = DEFAULT_PASTE_CHUNK_BYTES,
): string[] {
  if (!text) return []
  const limit = Math.max(64, Math.floor(maxChunkBytes))
  if (utf8Encoder.encode(text).byteLength <= limit) {
    return [text]
  }

  const chunks: string[] = []
  let start = 0
  let curBytes = 0
  let i = 0
  while (i < text.length) {
    const cp = text.codePointAt(i)!
    const charLen = cp > 0xffff ? 2 : 1
    const byteLen = cp <= 0x7f ? 1 : cp <= 0x7ff ? 2 : cp <= 0xffff ? 3 : 4
    if (curBytes + byteLen > limit && i > start) {
      chunks.push(text.slice(start, i))
      start = i
      curBytes = 0
    }
    curBytes += byteLen
    i += charLen
  }
  if (start < text.length) {
    chunks.push(text.slice(start))
  }
  return chunks
}
