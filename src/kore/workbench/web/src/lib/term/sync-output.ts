// Agent-Era VT Protocol Primitives for Kore Web Terminals:
// 1. DEC Mode 2026 (BSU/ESU `\x1b[?2026h` .. `\x1b[?2026l`) Atomic Frame Coalescer
//    with 1000ms safety timeout & 512 KiB flush guard — eliminates mid-redraw tearing/flicker
//    across Claude Code / Codex / AGY / Ink / Ratatui streams.
// 2. `xterm#5801` Scroll-Yank Guard — snapshots `viewportY` across frames containing ED2
//    (`\x1b[2J`) when user is scrolled up reading scrollback (`viewportY < baseY`) and restores
//    scroll position atomically after `term.write()`.
// 3. CJK-Safe Kitty Keyboard Protocol (`CSI u`) Encoder — cleanly tracks `CSI > / < / = / ? u`
//    and encodes Shift+Enter, Ctrl+Enter, Alt+Enter, Ctrl+Backspace while strictly bypassing
//    ANY IME composing event (`ev.isComposing || ev.key === 'Process' || ev.keyCode === 229`)
//    so Chinese/CJK IME input is NEVER dropped (`xterm#6112` safe).
import type { IDisposable, Terminal } from '@xterm/xterm'

export const SYNC_OUTPUT_TIMEOUT_MS = 1_000
export const SYNC_OUTPUT_MAX_BYTES = 512 * 1024
const PARTIAL_CARRY_FLUSH_MS = 16

// ASCII byte patterns:
// BSU: ESC [ ? 2 0 2 6 h
// ESU: ESC [ ? 2 0 2 6 l
// ED2: ESC [ 2 J
const BSU_BYTES = new Uint8Array([0x1b, 0x5b, 0x3f, 0x32, 0x30, 0x32, 0x36, 0x68])
const ESU_BYTES = new Uint8Array([0x1b, 0x5b, 0x3f, 0x32, 0x30, 0x32, 0x36, 0x6c])
const ED2_BYTES = new Uint8Array([0x1b, 0x5b, 0x32, 0x4a])

const MAX_KITTY_STACK_DEPTH = 16

export interface SyncFrameMeta {
  synchronized: boolean
  hasEd2: boolean
  forcedFlush: boolean
}

export interface SyncOutputCoalescerOptions {
  timeoutMs?: number
  maxBytes?: number
}

function indexOfBytes(haystack: Uint8Array, needle: Uint8Array, fromIndex = 0): number {
  const nLen = needle.byteLength
  const limit = haystack.byteLength - nLen
  if (nLen === 0 || fromIndex > limit) return -1
  const first = needle[0]
  outer: for (let i = fromIndex; i <= limit; i++) {
    if (haystack[i] !== first) continue
    for (let j = 1; j < nLen; j++) {
      if (haystack[i + j] !== needle[j]) continue outer
    }
    return i
  }
  return -1
}

function trailingPrefixLength(data: Uint8Array, needle: Uint8Array, startIndex = 0): number {
  const avail = data.byteLength - startIndex
  const maxCheck = Math.min(avail, needle.byteLength - 1)
  for (let len = maxCheck; len >= 1; len--) {
    const offset = data.byteLength - len
    let match = true
    for (let j = 0; j < len; j++) {
      if (data[offset + j] !== needle[j]) {
        match = false
        break
      }
    }
    if (match) return len
  }
  return 0
}

function concatBytes(chunks: Uint8Array[]): Uint8Array {
  if (chunks.length === 0) return new Uint8Array(0)
  if (chunks.length === 1) return chunks[0]
  let total = 0
  for (const c of chunks) total += c.byteLength
  const out = new Uint8Array(total)
  let off = 0
  for (const c of chunks) {
    out.set(c, off)
    off += c.byteLength
  }
  return out
}

export function containsEd2Bytes(data: Uint8Array): boolean {
  return indexOfBytes(data, ED2_BYTES) >= 0
}

export function containsEd2String(data: string): boolean {
  return data.includes('\x1b[2J')
}

export class SyncOutputCoalescer {
  private readonly onFlush: (data: Uint8Array, meta: SyncFrameMeta) => void
  private readonly timeoutMs: number
  private readonly maxBytes: number
  private inSync = false
  private syncChunks: Uint8Array[] = []
  private syncBytes = 0
  private tailCarry: Uint8Array | null = null
  private syncTimer: ReturnType<typeof setTimeout> | null = null
  private carryTimer: ReturnType<typeof setTimeout> | null = null

  constructor(
    onFlush: (data: Uint8Array, meta: SyncFrameMeta) => void,
    opts: SyncOutputCoalescerOptions = {},
  ) {
    this.onFlush = onFlush
    this.timeoutMs = opts.timeoutMs ?? SYNC_OUTPUT_TIMEOUT_MS
    this.maxBytes = opts.maxBytes ?? SYNC_OUTPUT_MAX_BYTES
  }

  private clearSyncTimer(): void {
    if (this.syncTimer !== null) {
      clearTimeout(this.syncTimer)
      this.syncTimer = null
    }
  }

  private clearCarryTimer(): void {
    if (this.carryTimer !== null) {
      clearTimeout(this.carryTimer)
      this.carryTimer = null
    }
  }

  private armSyncTimer(): void {
    this.clearSyncTimer()
    this.syncTimer = setTimeout(() => {
      this.syncTimer = null
      this.forceFlushSync()
    }, this.timeoutMs)
  }

  private armCarryTimer(): void {
    this.clearCarryTimer()
    this.carryTimer = setTimeout(() => {
      this.carryTimer = null
      if (!this.inSync && this.tailCarry && this.tailCarry.byteLength > 0) {
        const out = this.tailCarry
        this.tailCarry = null
        this.onFlush(out, {
          synchronized: false,
          hasEd2: containsEd2Bytes(out),
          forcedFlush: false,
        })
      }
    }, PARTIAL_CARRY_FLUSH_MS)
  }

  private forceFlushSync(): void {
    this.clearSyncTimer()
    this.clearCarryTimer()
    if (!this.inSync && this.syncChunks.length === 0) return
    // Emit raw accumulated body without `tailCarry` (keep any partial escape prefix
    // for the next chunk) and without `BSU` or synthetic `ESU` so mid-CSI chunks
    // never print escape fragments.
    const merged = concatBytes(this.syncChunks)
    this.syncChunks = []
    this.syncBytes = 0
    this.inSync = false
    if (this.tailCarry && this.tailCarry.byteLength > 0) {
      this.armCarryTimer()
    }
    if (merged.byteLength > 0) {
      this.onFlush(merged, {
        synchronized: true,
        hasEd2: containsEd2Bytes(merged),
        forcedFlush: true,
      })
    }
  }

  feed(chunk: Uint8Array): void {
    if (chunk.byteLength === 0) return
    this.clearCarryTimer()

    let buf: Uint8Array
    if (this.tailCarry && this.tailCarry.byteLength > 0) {
      buf = concatBytes([this.tailCarry, chunk])
      this.tailCarry = null
    } else {
      buf = chunk
    }

    let cursor = 0
    while (cursor < buf.byteLength) {
      if (!this.inSync) {
        const bsuIdx = indexOfBytes(buf, BSU_BYTES, cursor)
        if (bsuIdx >= 0) {
          if (bsuIdx > cursor) {
            const pre = buf.subarray(cursor, bsuIdx)
            this.onFlush(pre, {
              synchronized: false,
              hasEd2: containsEd2Bytes(pre),
              forcedFlush: false,
            })
          }
          this.inSync = true
          this.syncChunks = []
          this.syncBytes = 0
          this.armSyncTimer()
          cursor = bsuIdx + BSU_BYTES.byteLength
          continue
        }

        const carryLen = trailingPrefixLength(buf, BSU_BYTES, cursor)
        const emitEnd = buf.byteLength - carryLen
        if (emitEnd > cursor) {
          const out = buf.subarray(cursor, emitEnd)
          this.onFlush(out, {
            synchronized: false,
            hasEd2: containsEd2Bytes(out),
            forcedFlush: false,
          })
        }
        if (carryLen > 0) {
          this.tailCarry = buf.slice(emitEnd)
          this.armCarryTimer()
        }
        break
      }

      // Currently inside BSU..ESU synchronized block
      const esuIdx = indexOfBytes(buf, ESU_BYTES, cursor)
      if (esuIdx >= 0) {
        if (esuIdx > cursor) {
          const bodyTail = buf.slice(cursor, esuIdx)
          this.syncChunks.push(bodyTail)
          this.syncBytes += bodyTail.byteLength
        }
        this.clearSyncTimer()
        this.inSync = false
        const merged = concatBytes([BSU_BYTES, ...this.syncChunks, ESU_BYTES])
        this.syncChunks = []
        this.syncBytes = 0
        this.onFlush(merged, {
          synchronized: true,
          hasEd2: containsEd2Bytes(merged),
          forcedFlush: false,
        })
        cursor = esuIdx + ESU_BYTES.byteLength
        continue
      }

      const carryLen = trailingPrefixLength(buf, ESU_BYTES, cursor)
      const appendEnd = buf.byteLength - carryLen
      if (appendEnd > cursor) {
        const seg = buf.slice(cursor, appendEnd)
        this.syncChunks.push(seg)
        this.syncBytes += seg.byteLength
      }
      if (carryLen > 0) {
        this.tailCarry = buf.slice(appendEnd)
      }
      if (this.syncBytes >= this.maxBytes) {
        this.forceFlushSync()
      }
      break
    }
  }

  flush(): void {
    this.clearCarryTimer()
    if (this.inSync) {
      this.forceFlushSync()
      return
    }
    if (this.tailCarry && this.tailCarry.byteLength > 0) {
      const out = this.tailCarry
      this.tailCarry = null
      this.onFlush(out, {
        synchronized: false,
        hasEd2: containsEd2Bytes(out),
        forcedFlush: true,
      })
    }
  }

  reset(): void {
    this.clearSyncTimer()
    this.clearCarryTimer()
    this.inSync = false
    this.syncChunks = []
    this.syncBytes = 0
    this.tailCarry = null
  }

  dispose(): void {
    this.reset()
  }
}

// `xterm#5801` Scroll-Yank Guard:
// When the user is scrolled up reading scrollback (`viewportY < baseY` in normal buffer),
// ED2 (`\x1b[2J`) inside a DEC Mode 2026 frame (or bare ED2 redraw) resets `viewportY` to bottom.
// Snapshot `viewportY` before `term.write()` and restore it in the write completion callback.
export function writeWithScrollGuard(
  term: Terminal,
  data: Uint8Array | string,
  guardScrollYank: boolean,
  onComplete?: () => void,
): void {
  const buf = term.buffer.active
  const shouldRestore = guardScrollYank && buf.type === 'normal' && buf.viewportY < buf.baseY
  const savedViewportY = shouldRestore ? buf.viewportY : -1

  if (!shouldRestore && !onComplete) {
    term.write(data)
    return
  }

  term.write(data, () => {
    if (shouldRestore) {
      const after = term.buffer.active
      if (after.type === 'normal' && after.viewportY !== savedViewportY) {
        const targetY = Math.max(0, Math.min(savedViewportY, after.baseY))
        if (after.viewportY !== targetY) {
          term.scrollToLine(targetY)
        }
      }
    }
    onComplete?.()
  })
}

// CJK IME safety gate (`xterm#6112` safe):
// NEVER intercept any keyboard event while an IME composition is active or committing.
export function isImeComposingEvent(ev: KeyboardEvent): boolean {
  return Boolean(ev.isComposing || ev.key === 'Process' || ev.keyCode === 229)
}

export function encodeKittyKeyEvent(ev: KeyboardEvent, kittyFlags: number): string | null {
  // Strictly bypass ANY CJK/IME event so single-character commits are NEVER dropped!
  if (isImeComposingEvent(ev)) return null
  // Never steal OS/browser Meta (Cmd) chords
  if (ev.metaKey) return null

  const kittyActive = kittyFlags > 0
  const key = ev.key
  const code = ev.code

  // Enter enhanced chords for Agent CLIs (Claude Code / Codex / AGY / Ink / Ratatui)
  if (key === 'Enter' || code === 'Enter') {
    if (ev.shiftKey && !ev.ctrlKey && !ev.altKey) {
      return kittyActive ? '\x1b[13;2u' : '\x1b\r'
    }
    if (ev.ctrlKey && !ev.shiftKey && !ev.altKey) {
      return '\x1b[13;5u'
    }
    if (ev.altKey && !ev.ctrlKey && !ev.shiftKey) {
      return kittyActive ? '\x1b[13;3u' : '\x1b\r'
    }
    if (kittyActive && ev.ctrlKey && ev.shiftKey && !ev.altKey) {
      return '\x1b[13;6u'
    }
    if (kittyActive && ev.altKey && ev.shiftKey && !ev.ctrlKey) {
      return '\x1b[13;4u'
    }
    return null
  }

  // Ctrl+Backspace word delete
  if (key === 'Backspace' || code === 'Backspace') {
    if (ev.ctrlKey && !ev.shiftKey && !ev.altKey) {
      return kittyActive ? '\x1b[127;5u' : '\x17'
    }
    if (kittyActive && ev.ctrlKey && ev.shiftKey && !ev.altKey) {
      return '\x1b[127;6u'
    }
    return null
  }

  // Ctrl+Tab / Ctrl+Shift+Tab only when Kitty protocol is actively negotiated
  if (kittyActive && (key === 'Tab' || code === 'Tab')) {
    if (ev.ctrlKey && !ev.shiftKey && !ev.altKey) return '\x1b[9;5u'
    if (ev.ctrlKey && ev.shiftKey && !ev.altKey) return '\x1b[9;6u'
  }

  return null
}

function firstParam(params: (number | number[])[], index: number, fallback: number): number {
  const raw = params[index]
  if (raw === undefined) return fallback
  const val = Array.isArray(raw) ? raw[0] : raw
  return typeof val === 'number' && Number.isFinite(val) ? val : fallback
}

export class KittyKeyboardController {
  private primaryStack: number[] = []
  private altStack: number[] = []

  private stackFor(isAlt: boolean): number[] {
    return isAlt ? this.altStack : this.primaryStack
  }

  getFlags(isAlt = false): number {
    const stack = this.stackFor(isAlt)
    return stack.length > 0 ? stack[stack.length - 1] : 0
  }

  push(flags: number, isAlt = false): void {
    const stack = this.stackFor(isAlt)
    const clean = Math.max(0, flags | 0) & 0x1f
    stack.push(clean)
    if (stack.length > MAX_KITTY_STACK_DEPTH) {
      stack.shift()
    }
  }

  pop(count = 1, isAlt = false): void {
    const stack = this.stackFor(isAlt)
    const n = Math.max(1, count | 0)
    for (let i = 0; i < n && stack.length > 0; i++) {
      stack.pop()
    }
  }

  set(flags: number, mode = 1, isAlt = false): void {
    const stack = this.stackFor(isAlt)
    const clean = Math.max(0, flags | 0) & 0x1f
    const cur = stack.length > 0 ? stack[stack.length - 1] : 0
    let next = cur
    if (mode === 1) {
      next = clean
    } else if (mode === 2) {
      next = cur | clean
    } else if (mode === 3) {
      next = cur & ~clean
    }
    if (stack.length === 0) {
      stack.push(next)
    } else {
      stack[stack.length - 1] = next
    }
  }

  queryResponse(isAlt = false): string {
    return `\x1b[?${this.getFlags(isAlt)}u`
  }

  reset(): void {
    this.primaryStack = []
    this.altStack = []
  }

  encodeKeyEvent(ev: KeyboardEvent, isAlt = false): string | null {
    return encodeKittyKeyEvent(ev, this.getFlags(isAlt))
  }

  registerParserHandlers(term: Terminal, sendReply: (reply: string) => void): () => void {
    const isAlt = () => term.buffer.active.type === 'alternate'
    const disps: IDisposable[] = []

    // CSI > flags u — push flags
    disps.push(
      term.parser.registerCsiHandler({ prefix: '>', final: 'u' }, (params) => {
        const flags = firstParam(params, 0, 0)
        this.push(flags, isAlt())
        return true
      }),
    )

    // CSI < count u — pop count entries
    disps.push(
      term.parser.registerCsiHandler({ prefix: '<', final: 'u' }, (params) => {
        const count = firstParam(params, 0, 1)
        this.pop(count, isAlt())
        return true
      }),
    )

    // CSI = flags ; mode u — set/or/clear top of stack
    disps.push(
      term.parser.registerCsiHandler({ prefix: '=', final: 'u' }, (params) => {
        const flags = firstParam(params, 0, 0)
        const mode = firstParam(params, 1, 1)
        this.set(flags, mode, isAlt())
        return true
      }),
    )

    // CSI ? u — query current flags
    disps.push(
      term.parser.registerCsiHandler({ prefix: '?', final: 'u' }, () => {
        sendReply(this.queryResponse(isAlt()))
        return true
      }),
    )

    return () => {
      for (const d of disps) {
        try {
          d.dispose()
        } catch {
          /* ignore */
        }
      }
    }
  }
}
